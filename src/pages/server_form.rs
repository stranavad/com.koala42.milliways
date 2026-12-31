//! Page for adding and editing a server.

use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use gpui::{
    App, Context, Div, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent, ScrollHandle,
    SharedString, Stateful, Window, div, prelude::*, px,
};

use crate::app::Services;
use crate::core::hosts::{Data, Host};
use crate::core::ssh::{Plan, Target, expand_home, runtime};
use crate::core::tailscale::Peer;
use crate::tasks;
use crate::ui::combo::Combo;
use crate::ui::icons::Icon;
use crate::ui::menu::{Chosen, Item, Menu, MenuEvent, Select, hanging};
use crate::ui::text_field::{Changed, Submitted, TextField};
use crate::ui::theme;
use crate::ui::widgets::{
    Mark, button, centered_box, confirm_delete, detail, error_text, icon_button, labeled,
    main_button, page_body, page_header, popover, quiet, quiet_text, section,
};
use crate::ui::words;

pub enum FormEvent {
    /// The list has changed.
    Saved,
    /// Nothing of it is wanted any more.
    Cancelled,
    /// It may be continued later.
    Left,
    Failed(SharedString),
}

/// What is wrong, and at which field.
#[derive(Debug, PartialEq)]
enum Problem {
    Address(usize, String),
    Port(String),
    Key(String),
    Other(String),
}

pub struct ServerForm {
    /// Keeps keys working after a click beside the fields.
    focus: FocusHandle,
    dialog_focus: FocusHandle,
    /// Something was typed or chosen that is not saved.
    pub is_changed: bool,
    services: Arc<Services>,
    /// The server being edited, or an empty new one. Holds what has no text field.
    host: Host,
    others: Vec<Host>,
    addresses: Vec<Entity<TextField>>,
    name: Entity<TextField>,
    group: Entity<Combo>,
    user: Entity<TextField>,
    port: Entity<TextField>,
    key: Entity<TextField>,
    password: Entity<TextField>,
    /// Remove the saved password when saving.
    forget: bool,
    jump: Entity<Select>,
    exit_node: Entity<Select>,
    /// Devices in the tailnet, or why there are none. `None` until they are known.
    peers: Option<Result<Vec<Peer>, SharedString>>,
    devices: Option<Entity<Menu>>,
    deleting: bool,
    problem: Option<Problem>,
    scroll: ScrollHandle,
}

impl EventEmitter<FormEvent> for ServerForm {}

impl Focusable for ServerForm {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.devices {
            Some(menu) => menu.focus_handle(cx),
            None if self.deleting => self.dialog_focus.clone(),
            None => self.addresses.first().map_or(self.focus.clone(), |a| a.focus_handle(cx)),
        }
    }
}

const NO_SERVER: &str = "No other server";
const NO_NODE: &str = "No exit node";

impl ServerForm {
    /// An empty host adds a new one.
    pub fn new(
        services: Arc<Services>,
        host: Host,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let text = |value: &Option<String>| value.clone().unwrap_or_default();
        let mut field = |placeholder: &'static str, text: String, part: usize| {
            Self::field(TextField::with_text, placeholder, text, part, window, cx)
        };
        let name = field("The same as the address", host.name.clone(), 1);
        let user = field("From ~/.ssh/config, or your own", text(&host.user), 2);
        let port = field("22", host.port.map_or(String::new(), |p| p.to_string()), 2);
        let key = host.identity.as_ref().map_or(String::new(), |k| k.display().to_string());
        let key = field("~/.ssh/id_ed25519", key, 2);
        let saved = host.password_updated_at.is_some();
        let hint = if saved { "Saved, type to replace it" } else { "Not saved" };
        let secret = |hint, text: String, cx: &mut Context<TextField>| {
            TextField::with_text(hint, text, cx).secret()
        };
        let password = Self::field(secret, hint, String::new(), 2, window, cx);
        let group = cx.new(|cx| Combo::new("Without a group", "New group", text(&host.group), cx));
        Self::watch(&group, 1, window, cx);
        let jump = cx.new(|cx| Select::new("There is no other server yet.", cx));
        cx.subscribe(&jump, |this, _, Chosen(item), cx| {
            this.is_changed = true;
            this.host.jump = item.checked_sub(1).map(|i| this.others[i].id.clone());
            this.problem = None;
            this.fill_selects(cx);
        })
        .detach();
        let exit_node = cx.new(|cx| Select::new("No device offers this.", cx));
        cx.subscribe(&exit_node, |this, _, Chosen(item), cx| {
            let node = item.checked_sub(1).and_then(|i| this.exit_nodes().get(i).map(name_of));
            this.is_changed = true;
            this.host.exit_node = node;
            this.fill_selects(cx);
        })
        .detach();
        let (others, problem) = match services.store.load() {
            Ok(data) => (data.visible_hosts(), None),
            Err(e) => (vec![], Some(Problem::Other(words::error(&e).into()))),
        };
        let mut groups: Vec<_> = others.iter().filter_map(|host| host.group.clone()).collect();
        groups.dedup();
        group.update(cx, |group, cx| group.offer(groups, cx));
        let others = others.into_iter().filter(|h| h.id != host.id).collect();
        let mut this = Self {
            focus: cx.focus_handle(),
            dialog_focus: cx.focus_handle(),
            is_changed: false,
            services,
            others,
            addresses: vec![],
            name,
            group,
            user,
            port,
            key,
            password,
            forget: false,
            jump,
            exit_node,
            peers: None,
            devices: None,
            deleting: false,
            problem: None,
            scroll: ScrollHandle::new(),
            host,
        };
        let mut addresses = this.host.addresses.clone();
        if addresses.is_empty() {
            addresses.push(String::new());
        }
        for address in addresses {
            this.add_address(address, window, cx);
        }
        this.problem = problem;
        this.fill_selects(cx);
        this.load_peers(cx);
        this
    }

    /// `part` of the page comes into sight when the field gets the focus.
    fn field(
        new: impl FnOnce(&'static str, String, &mut Context<TextField>) -> TextField,
        placeholder: &'static str,
        text: String,
        part: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TextField> {
        let field = cx.new(|cx| new(placeholder, text, cx));
        Self::watch(&field, part, window, cx);
        field
    }

    fn watch<F>(field: &Entity<F>, part: usize, window: &mut Window, cx: &mut Context<Self>)
    where
        F: EventEmitter<Submitted> + EventEmitter<Changed> + Focusable,
    {
        cx.subscribe(field, |this, _, _: &Submitted, cx| this.save(cx)).detach();
        cx.subscribe(field, |this, _, _: &Changed, cx| {
            this.is_changed = true;
            this.problem = None;
            cx.notify();
        })
        .detach();
        cx.on_focus(&field.focus_handle(cx), window, move |this, _, _| {
            this.scroll.scroll_to_item(part)
        })
        .detach();
    }

    fn add_address(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let hint = if self.addresses.is_empty() { "192.168.0.10 or my-server" } else { "" };
        let field = Self::field(TextField::with_text, hint, text, 0, window, cx);
        self.addresses.push(field);
        self.problem = None;
        cx.notify();
    }

    fn exit_nodes(&self) -> Vec<Peer> {
        let peers = self.peers.as_ref().and_then(|peers| peers.as_ref().ok());
        peers.into_iter().flatten().filter(|p| p.is_exit_node_option).cloned().collect()
    }

    fn fill_selects(&mut self, cx: &mut Context<Self>) {
        let servers = self
            .others
            .iter()
            .map(|host| Item::new(host.name.clone()).mark(Mark::Tile(host.name.clone().into())));
        let items = [Item::new(NO_SERVER)].into_iter().chain(servers).collect();
        // The first item stands for none.
        let (chosen, value) = match &self.host.jump {
            None => (Some(0), NO_SERVER.to_string()),
            Some(id) => match self.others.iter().position(|h| h.id == *id) {
                Some(i) => (Some(i + 1), self.others[i].name.clone()),
                None => (None, "A deleted server".into()),
            },
        };
        let nothing = self.host.jump.is_none();
        self.jump.update(cx, |select, cx| select.set(items, chosen, value, nothing, cx));

        let nodes = self.exit_nodes();
        let node = self.host.exit_node.clone();
        let (chosen, value) = match &node {
            None => (Some(0), NO_NODE.to_string()),
            Some(node) => match nodes.iter().position(|peer| name_of(peer) == *node) {
                Some(i) => (Some(i + 1), nodes[i].name.clone()),
                None => (None, node.clone()),
            },
        };
        let items = [Item::new(NO_NODE)].into_iter().chain(nodes.iter().map(device)).collect();
        let nothing = node.is_none();
        self.exit_node.update(cx, |select, cx| select.set(items, chosen, value, nothing, cx));
        cx.notify();
    }

    fn load_peers(&self, cx: &mut Context<Self>) {
        let loading = runtime().spawn(self.services.tailscale.clone().devices());
        tasks::when_done(loading, cx, |this, peers, cx| {
            this.peers = Some(peers.map_err(|e| format!("{}.", words::error(&e)).into()));
            if let Some(menu) = &this.devices {
                let (items, empty) = (this.device_items(), this.no_devices());
                menu.update(cx, |menu, cx| {
                    menu.set_items(items, cx);
                    menu.set_empty(empty, cx);
                });
            }
            this.fill_selects(cx);
        })
        .detach();
    }

    fn devices(&self) -> Vec<Peer> {
        let peers = self.peers.as_ref().and_then(|peers| peers.as_ref().ok());
        peers.into_iter().flatten().filter(|p| !p.is_self).cloned().collect()
    }

    fn device_items(&self) -> Vec<Item> {
        self.devices().iter().map(device).collect()
    }

    fn no_devices(&self) -> SharedString {
        match &self.peers {
            None => "Loading devices ...".into(),
            Some(Err(e)) => e.clone(),
            Some(Ok(peers)) if peers.len() > 1 => "No match.".into(),
            Some(Ok(_)) => "No other device in your tailnet.".into(),
        }
    }

    fn offer_devices(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (items, empty) = (self.device_items(), self.no_devices());
        let menu = cx.new(|cx| {
            Menu::new(items, window, cx).searchable("Search a device", window, cx).empty(empty)
        });
        cx.subscribe_in(&menu, window, |this, _, event, window, cx| {
            let peer = match event {
                MenuEvent::Picked(item) => this.devices().get(*item).cloned(),
                MenuEvent::Dismissed => None,
            };
            this.devices = None;
            if let Some(peer) = peer {
                let address = name_of(&peer);
                let is_empty = |field: &&Entity<TextField>| field.read(cx).text().is_empty();
                match this.addresses.iter().find(is_empty).cloned() {
                    Some(field) => field.update(cx, |field, cx| field.set_text(address, cx)),
                    None => this.add_address(address, window, cx),
                }
                this.is_changed = true;
            }
            this.focus.focus(window, cx);
            cx.notify();
        })
        .detach();
        menu.focus_handle(cx).focus(window, cx);
        self.devices = Some(menu);
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        cx.emit(FormEvent::Cancelled);
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        match self.try_save(cx) {
            Ok(()) => cx.emit(FormEvent::Saved),
            Err(problem) => self.problem = Some(problem),
        }
        cx.notify();
    }

    fn try_save(&self, cx: &mut Context<Self>) -> Result<(), Problem> {
        let read = |field: &Entity<TextField>| field.read(cx).text().trim().to_string();
        let addresses: Vec<String> = self.addresses.iter().map(read).collect();
        let typed = Typed {
            addresses: &addresses,
            name: read(&self.name),
            group: self.group.read(cx).text(cx).trim().to_string(),
            user: read(&self.user),
            port: read(&self.port),
            key: read(&self.key),
        };
        let host = typed.complete(&self.host)?;
        let other = |e: anyhow::Error| Problem::Other(words::error(&e).into());
        let mut data = self.services.store.load().map_err(other)?;
        check_route(&mut data, &host).map_err(other)?;
        let host = self.services.store.save_host(host).map_err(other)?;
        let password = self.password.read(cx).text().to_string();
        if !password.is_empty() {
            self.change_password(host.id, Some(password), cx);
        } else if self.forget {
            self.change_password(host.id, None, cx);
        }
        Ok(())
    }

    /// Saves or removes a password. The keychain may show a dialog, so not on this thread.
    fn change_password(&self, id: String, password: Option<String>, cx: &mut Context<Self>) {
        let vault = self.services.vault.clone();
        let work = runtime().spawn_blocking(move || match password {
            Some(password) => vault.set_password(&id, &password),
            None => vault.delete_password(&id),
        });
        // The page is closed by then, but its owner still listens.
        let this = cx.entity();
        cx.spawn(async move |_, cx| {
            if let Ok(Err(e)) = work.await {
                let e = e.context("The password was not changed");
                this.update(cx, |_, cx| cx.emit(FormEvent::Failed(words::error(&e))));
            }
        })
        .detach();
    }

    fn delete(&mut self, cx: &mut Context<Self>) {
        if let Err(e) = self.services.store.delete_host(&self.host.id) {
            self.deleting = false;
            self.problem = Some(Problem::Other(words::error(&e).into()));
            return cx.notify();
        }
        if self.host.password_updated_at.is_some() {
            self.change_password(self.host.id.clone(), None, cx);
        }
        cx.emit(FormEvent::Saved);
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
            if std::mem::take(&mut self.deleting) {
                self.focus.focus(window, cx);
                cx.notify();
            } else {
                cx.emit(FormEvent::Left);
            }
            cx.stop_propagation();
        }
    }

    fn address(&self, i: usize, cx: &mut Context<Self>) -> Div {
        let field = &self.addresses[i];
        let kind = kind_of(field.read(cx).text());
        let error = match &self.problem {
            Some(Problem::Address(at, text)) if *at == i => Some(text.clone()),
            _ => None,
        };
        let several = self.addresses.len() > 1;
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(quiet_text((i + 1).to_string()).flex_none().w(px(14.)))
                    .child(div().flex_1().min_w_0().child(field.clone()))
                    .child(detail(kind).flex_none().w(px(76.)))
                    .child(
                        icon_button(("remove", i), Icon::Close, "Remove this address")
                            .enabled(several)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.addresses.remove(i);
                                this.is_changed = true;
                                this.problem = None;
                                this.focus.focus(window, cx);
                                cx.notify();
                            })),
                    ),
            )
            .children(error.map(|e| detail(e).pl(px(24.)).text_color(theme::danger())))
    }

    fn part(title: &'static str, about: &'static str) -> Div {
        div()
            .flex()
            .flex_none()
            .gap(px(40.))
            .py(px(24.))
            .border_t_1()
            .border_color(theme::control())
            .child(div().flex_none().w(px(220.)).child(section(title)).child(detail(about).mt_1()))
    }

    fn body(&self, window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let column = || div().flex().flex_1().flex_col().min_w_0().gap_4();
        let pair = || div().flex().gap_4();
        let half = |child: Div| child.flex_1().min_w_0();
        let addresses: Vec<_> = (0..self.addresses.len()).map(|i| self.address(i, cx)).collect();
        let menu = self.devices.as_ref().map(|menu| {
            hanging(popover().w(px(320.)).child(menu.clone()), 38., false, menu, window)
        });
        let (mut port, mut key, mut other) = (None, None, None);
        match &self.problem {
            Some(Problem::Port(text)) => port = Some(text.clone().into()),
            Some(Problem::Key(text)) => key = Some(text.clone().into()),
            Some(Problem::Other(text)) => other = Some(text.clone()),
            _ => {}
        }
        let has_password = self.host.password_updated_at.is_some() && !self.forget;
        let saved: SharedString =
            if self.forget { "Removed when you save." } else { "Kept in the system keychain." }
                .into();
        let forget = has_password.then(|| {
            div().flex().child(quiet("forget", Icon::Close, "Forget the saved password").on_click(
                cx.listener(|this, _, _, cx| {
                    this.forget = true;
                    this.is_changed = true;
                    this.password.update(cx, |field, cx| field.set_placeholder("Not saved", cx));
                    cx.notify();
                }),
            ))
        });
        page_body("form")
            // As high as its contents, and it scrolls once the window is too low for them.
            .flex_initial()
            .track_scroll(&self.scroll)
            .flex()
            .flex_col()
            .child(
                Self::part(
                    "Addresses",
                    "Tried from the top. The first one that answers is used, so put the local \
                     one first.",
                )
                .child(
                    column().children(addresses).child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .pl(px(24.))
                            .child(button("add", "Add address").icon(Icon::Plus).on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.add_address(String::new(), window, cx);
                                    if let Some(last) = this.addresses.last() {
                                        last.focus_handle(cx).focus(window, cx);
                                    }
                                }),
                            ))
                            .child(
                                div()
                                    .relative()
                                    .child(
                                        button("devices", "Choose from Tailscale")
                                            .icon_after(Icon::Down)
                                            .open(menu.is_some())
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.offer_devices(window, cx)
                                            })),
                                    )
                                    .children(menu),
                            ),
                    ),
                ),
            )
            .child(
                Self::part("Name", "How it appears in the list on the left.").child(
                    column().child(
                        pair()
                            .child(half(labeled("Name", &self.name, None, None)))
                            .child(half(labeled("Group", &self.group, None, None))),
                    ),
                ),
            )
            .child(
                Self::part("Login", "Left empty, Milliways uses ~/.ssh/config and your ssh-agent.")
                    .child(
                        column()
                            .child(
                                pair().child(half(labeled("User", &self.user, None, None))).child(
                                    labeled("Port", &self.port, None, port).flex_none().w(px(110.)),
                                ),
                            )
                            .child(
                                pair()
                                    .child(half(labeled("Key file", &self.key, None, key)))
                                    .child(half(
                                        labeled("Password", &self.password, Some(saved), None)
                                            .children(forget),
                                    )),
                            ),
                    ),
            )
            .child(
                Self::part("Route", "For servers you cannot reach directly.").child(
                    column()
                        .child(
                            pair()
                                .child(half(labeled("Connect through", &self.jump, None, None)))
                                .child(half(labeled(
                                    "Tailscale exit node",
                                    &self.exit_node,
                                    Some("On for this whole computer while connected.".into()),
                                    None,
                                ))),
                        )
                        .children(other.map(error_text)),
                ),
            )
    }

    fn question(&self, cx: &mut Context<Self>) -> Div {
        let title = format!("Delete {} from the list?", self.host.name);
        let more = if self.host.password_updated_at.is_some() {
            "Its settings and its saved password are removed, also from computers you sync with. \
             The server itself is not touched."
        } else {
            "Its settings are removed, also from computers you sync with. The server itself is \
             not touched."
        };
        confirm_delete(
            &self.dialog_focus,
            title,
            more,
            "Delete server",
            cx.listener(|this, _, _, cx| this.delete(cx)),
            cx.listener(|this, _, window, cx| {
                this.deleting = false;
                this.focus.focus(window, cx);
                cx.notify();
            }),
        )
    }
}

impl Render for ServerForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_new = self.host.id.is_empty();
        for (i, field) in self.addresses.iter().enumerate() {
            let invalid = matches!(&self.problem, Some(Problem::Address(at, _)) if *at == i);
            field.update(cx, |field, _| field.invalid = invalid);
        }
        let invalid = matches!(self.problem, Some(Problem::Port(_)));
        self.port.update(cx, |field, _| field.invalid = invalid);
        let invalid = matches!(self.problem, Some(Problem::Key(_)));
        self.key.update(cx, |field, _| field.invalid = invalid);
        let title = if is_new { "New server".into() } else { format!("Edit {}", self.host.name) };
        let delete = (!is_new).then(|| {
            quiet("delete", Icon::Trash, "Delete server")
                .danger()
                .on_click(cx.listener(|this, _, window, cx| {
                    this.deleting = true;
                    this.dialog_focus.focus(window, cx);
                    cx.notify();
                }))
                .into_any_element()
        });
        let cancel = button("cancel", "Cancel")
            .on_click(cx.listener(|this, _, _, cx| this.close(cx)))
            .into_any_element();
        let save = main_button("save", "Save")
            .on_click(cx.listener(|this, _, _, cx| this.save(cx)))
            .into_any_element();
        let actions = delete.into_iter().chain([cancel, save]);
        let question = self.deleting.then(|| self.question(cx));
        div()
            .size_full()
            .relative()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .child(centered_box(
                "form-box",
                page_header(title, "Only an address is required.", actions),
                self.body(window, cx),
            ))
            .children(question)
    }
}

/// The text fields as typed.
struct Typed<'a> {
    addresses: &'a [String],
    name: String,
    group: String,
    user: String,
    port: String,
    key: String,
}

impl Typed<'_> {
    /// `host` gives what is not typed.
    fn complete(&self, host: &Host) -> Result<Host, Problem> {
        let some = |text: &str| Some(text.to_string()).filter(|text| !text.is_empty());
        let mut user = some(&self.user);
        let mut port = match some(&self.port) {
            None => None,
            Some(port) => match port.parse::<u16>() {
                Ok(port) if port > 0 => Some(port),
                _ => return Err(Problem::Port("Type a number from 1 to 65535.".into())),
            },
        };
        let mut addresses: Vec<String> = Vec::new();
        for (i, address) in self.addresses.iter().enumerate().filter(|(_, a)| !a.is_empty()) {
            if address.contains(char::is_whitespace) || address.contains(',') {
                return Err(Problem::Address(i, "Give each address a line of its own.".into()));
            }
            let wrong = |e: anyhow::Error| Problem::Address(i, format!("{}.", words::error(&e)));
            let mut target = Target::parse(address).map_err(wrong)?;
            // "user@host:port" typed out of habit fills the other fields.
            if addresses.is_empty() && user.is_none() {
                user = target.user.take();
            }
            if addresses.is_empty() && port.is_none() {
                port = target.port.take();
            }
            target.user = target.user.filter(|u| Some(u) != user.as_ref());
            target.port = target.port.filter(|p| Some(*p) != port);
            let address = target.to_string();
            if !addresses.contains(&address) {
                addresses.push(address);
            }
        }
        if addresses.is_empty() {
            return Err(Problem::Address(0, "Type an address of the server.".into()));
        }
        let identity = some(&self.key).map(PathBuf::from);
        if let Some(key) = &identity
            && !expand_home(&key.to_string_lossy()).is_file()
        {
            return Err(Problem::Key("There is no such file on this computer.".into()));
        }
        Ok(Host {
            name: some(&self.name).unwrap_or_else(|| crate::servers::address_name(&addresses[0])),
            addresses,
            user,
            port,
            group: some(&self.group),
            identity,
            ..host.clone()
        })
    }
}

/// Catches servers that connect through each other before they are saved.
fn check_route(data: &mut Data, host: &Host) -> Result<()> {
    let id = if host.id.is_empty() { "new".into() } else { host.id.clone() };
    data.hosts.retain(|h| h.id != id);
    data.hosts.push(Host { id: id.clone(), ..host.clone() });
    Plan::for_host(data, &id).map(drop)
}

fn device(peer: &Peer) -> Item {
    let item = Item::new(peer.name.clone()).mark(Mark::Icon(Icon::Laptop));
    if peer.online { item } else { item.about("offline") }
}

/// Stable name of a device, also without MagicDNS.
fn name_of(peer: &Peer) -> String {
    if peer.dns_name.is_empty() {
        peer.ips.first().cloned().unwrap_or_default()
    } else {
        peer.dns_name.trim_end_matches('.').to_string()
    }
}

/// Where an address leads, if that is certain.
fn kind_of(address: &str) -> &'static str {
    let Ok(target) = Target::parse(address) else { return "" };
    if let Some((service, _)) = target.address.provider() {
        return service;
    }
    let host = target.address.name().trim_end_matches('.');
    if host.ends_with(".ts.net") {
        return "Tailscale";
    }
    match host.parse() {
        Ok(IpAddr::V4(ip)) => match ip.octets() {
            [100, 64..=127, ..] => "Tailscale",
            _ if ip.is_private() || ip.is_loopback() || ip.is_link_local() => "Local",
            _ => "Internet",
        },
        Ok(IpAddr::V6(ip)) => match ip.segments() {
            [0xfd7a, 0x115c, 0xa1e0, ..] => "Tailscale",
            [0xfc00..=0xfdff | 0xfe80..=0xfebf, ..] => "Local",
            _ => "Internet",
        },
        Err(_) if host.ends_with(".local") || host.ends_with(".lan") => "Local",
        Err(_) => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(addresses: &[String]) -> Typed<'_> {
        Typed {
            addresses,
            name: String::new(),
            group: String::new(),
            user: String::new(),
            port: String::new(),
            key: String::new(),
        }
    }

    #[test]
    fn completes_a_server_from_what_is_typed() {
        let list = |all: &[&str]| all.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        let addresses = list(&["deploy@10.0.4.11:2222", "", "web.ts.net:2222", "web.ts.net"]);
        let host = typed(&addresses).complete(&Host::default()).unwrap();
        assert_eq!(host.addresses, ["10.0.4.11", "web.ts.net"]);
        assert_eq!((host.user.as_deref(), host.port), (Some("deploy"), Some(2222)));
        assert_eq!((host.name.as_str(), host.group), ("10.0.4.11", None));

        let problem = |addresses: &[&str], port: &str| {
            let addresses = list(addresses);
            let typed = Typed { port: port.into(), ..typed(&addresses) };
            typed.complete(&Host::default()).unwrap_err()
        };
        assert!(matches!(problem(&["", ""], ""), Problem::Address(0, _)));
        assert!(matches!(problem(&["a", "b, c"], ""), Problem::Address(1, _)));
        assert!(matches!(problem(&["a", "b:x"], ""), Problem::Address(1, _)));
        assert!(matches!(problem(&["a"], "0"), Problem::Port(_)));
        let missing = Typed { key: "/no/such/key".into(), ..typed(&addresses) };
        assert!(matches!(missing.complete(&Host::default()), Err(Problem::Key(_))));
    }

    #[test]
    fn tells_where_addresses_lead() {
        for (address, kind) in [
            ("me@10.0.4.11:22", "Local"),
            ("100.64.0.2", "Tailscale"),
            ("web-1.example.ts.net", "Tailscale"),
            ("8.8.8.8", "Internet"),
            ("nas.local", "Local"),
            ("example.com", ""),
            ("iap://shop/zone/web", "Google Cloud"),
            ("", ""),
        ] {
            assert_eq!(kind_of(address), kind, "{address}");
        }
    }
}
