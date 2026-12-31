//! Actions, whichever way they are chosen, and keys.

use gpui::{App, Axis, Context, KeyDownEvent, Keystroke, SharedString, Window, prelude::*};

use crate::actions::{Action, Do, Offer};
use crate::core::hosts::{Forward, Host};
use crate::core::ssh::{Address, Plan, Target};
use crate::module::{ServerPage, Tool};
use crate::pages::server_form::{FormEvent, ServerForm};
use crate::settings;
use crate::terminal::panes::Direction;
use crate::workspace::search::{Findable, Search, SearchEvent};
use crate::workspace::{OpenServer, Page, Place, Workspace};

impl Workspace {
    /// The saved server's name and the way to it.
    fn find(&mut self, id: &str, cx: &mut Context<Self>) -> Option<(String, Plan)> {
        let data = self.services.store.load();
        let found = data.and_then(|data| {
            let plan = Plan::for_host(&data, id)?;
            Ok((plan.name(), plan))
        });
        found.map_err(|e| self.fail(&e, cx)).ok()
    }

    pub(super) fn perform(
        &mut self,
        what: &Do,
        beside: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_search(window, cx);
        match what {
            Do::Terminal(id) => {
                let Some((name, plan)) = self.find(id, cx) else { return };
                if beside {
                    return self.open_beside(name, plan, window, cx);
                }
                // To the one that is open already.
                let is_it = |place: &Place| {
                    let terminal = place.terminal.as_ref();
                    terminal.is_some_and(|t| t.read(cx).plan().host_id.as_ref() == Some(id))
                };
                match self.places(cx).into_iter().find(is_it) {
                    Some(place) => self.go_to(&place, window, cx),
                    None => self.open_terminal(name, plan, window, cx),
                }
            }
            Do::Page(page, id) => match self.find_page(*page, id) {
                Some(content) => self.activate(Some(content), window, cx),
                None => {
                    if let Some((name, plan)) = self.find(id, cx) {
                        self.open_page(*page, name, plan, window, cx)
                    }
                }
            },
            Do::Container(key, forward) => {
                let known = self.open_servers(cx).into_iter().find(|server| server.key == *key);
                let way = match known {
                    Some(server) => Some((server.name.into(), server.plan)),
                    None => self.find(key, cx),
                };
                if let Some((name, plan)) = way {
                    self.open_page(ServerPage::Ports, name, plan, window, cx);
                    self.ports.update(cx, |ports, cx| ports.open(key, forward, window, cx));
                }
            }
            Do::Snippet(command) => match self.panes() {
                Some(panes) => {
                    let terminal = panes.read(cx).current().clone();
                    terminal.update(cx, |terminal, cx| terminal.insert(command, cx));
                }
                None => self.act(&Action::Tool(Tool::Snippets), window, cx),
            },
            Do::Action(action) => self.act(action, window, cx),
            Do::Connect(target) => self.connect(target, beside, window, cx),
        }
    }

    fn connect(
        &mut self,
        target: &Target,
        beside: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let address = Address::Direct(target.address.name().into());
        let name = Target { address, ..target.clone() }.to_string();
        let plan = target.clone().into();
        if beside {
            self.open_beside(name, plan, window, cx)
        } else {
            self.open_terminal(name, plan, window, cx)
        }
    }

    fn edit(&mut self, host: Host, window: &mut Window, cx: &mut Context<Self>) {
        // What was typed is kept until it is saved or cancelled.
        self.forms.retain(|(_, form)| form.read(cx).is_changed);
        // New ones have no id yet, but may start with an address.
        let is_it = |before: &Host| match before.id.as_str() {
            "" => host.id.is_empty() && before.addresses == host.addresses,
            id => host.id == id,
        };
        let known = self.forms.iter().find(|(before, _)| is_it(before));
        if let Some((_, form)) = known {
            return self.go(Page::Edit(form.clone()), window, cx);
        }
        let services = self.services.clone();
        let form = cx.new(|cx| ServerForm::new(services, host.clone(), window, cx));
        self.forms.push((host, form.clone()));
        cx.subscribe_in(&form, window, |this, form, event, window, cx| match event {
            FormEvent::Saved | FormEvent::Cancelled => {
                this.forms.retain(|(_, other)| other != form);
                this.reload(cx);
                this.leave_page(window, cx);
            }
            FormEvent::Left => this.leave_page(window, cx),
            FormEvent::Failed(error) => {
                this.error = Some(error.clone());
                cx.notify();
            }
        })
        .detach();
        self.go(Page::Edit(form), window, cx);
    }

    /// Offers to save a server that was opened by its address.
    pub(super) fn add_to_list(&mut self, plan: &Plan, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = plan.addresses.first() else { return };
        let host = Host {
            name: target.address.name().into(),
            addresses: vec![target.address.to_string()],
            user: target.user.clone(),
            port: target.port,
            identity: target.identity.clone(),
            ..Host::default()
        };
        self.edit(host, window, cx);
    }

    pub(super) fn act(&mut self, action: &Action, window: &mut Window, cx: &mut Context<Self>) {
        if *action == Action::Search {
            return self.toggle_search(window, cx);
        }
        self.dismiss_search(window, cx);
        match action {
            Action::Search => {}
            Action::SplitRight | Action::SplitDown => {
                let axis = match action {
                    Action::SplitRight => Axis::Horizontal,
                    _ => Axis::Vertical,
                };
                if let Some(panes) = self.panes().cloned() {
                    panes.update(cx, |panes, cx| panes.offer_split(axis, window, cx));
                }
            }
            Action::AnotherTerminal => match self.current(cx) {
                Some(OpenServer { name, plan, .. }) => {
                    self.open_terminal(name.into(), plan, window, cx)
                }
                None => self.toggle_search(window, cx),
            },
            Action::PageHere(page) => {
                if let Some(OpenServer { name, plan, .. }) = self.current(cx) {
                    self.open_page(*page, name.into(), plan, window, cx);
                }
            }
            Action::SnippetsHere => {
                if let Some(panes) = self.panes().cloned() {
                    panes.update(cx, |panes, cx| match panes.shows_snippets() {
                        true => panes.dismiss(window, cx),
                        false => panes.offer_snippets(window, cx),
                    });
                }
            }
            Action::Close => self.close_current(window, cx),
            Action::Edit(id) => {
                // Such as a password that was saved since.
                self.reload(cx);
                if let Some(host) = self.hosts.iter().find(|host| host.id == *id).cloned() {
                    self.edit(host, window, cx);
                }
            }
            Action::NewServer => self.edit(Host::default(), window, cx),
            Action::Import => {
                self.go(Page::Start, window, cx);
                self.start.update(cx, |start, cx| start.import(cx));
            }
            Action::Tool(tool) => self.show_tool(*tool, window, cx),
            Action::ShowList => self.toggle_list(window, cx),
            Action::LargerText | Action::SmallerText => {
                let by = if *action == Action::LargerText { 1. } else { -1. };
                if let Err(e) = settings::change(cx, |settings| settings.text_size += by) {
                    self.fail(&e, cx);
                }
            }
        }
    }

    pub(super) fn toggle_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.is_some() {
            return self.dismiss_search(window, cx);
        }
        // Another window may have changed what there is to find.
        self.reload(cx);
        let findable = self.findable(cx);
        let search = cx.new(|cx| Search::new(findable, cx));
        cx.subscribe_in(&search, window, |this, _, event, window, cx| match event {
            SearchEvent::Chosen { what, beside } => this.perform(what, *beside, window, cx),
            SearchEvent::Dismissed => this.dismiss_search(window, cx),
        })
        .detach();
        self.peek = false;
        self.search = Some(search);
        self.refocus(window, cx);
        cx.notify();
    }

    pub(super) fn dismiss_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.take().is_some() {
            self.refocus(window, cx);
            cx.notify();
        }
    }

    fn findable(&self, cx: &App) -> Findable {
        let ports = self.ports.read(cx);
        let mut containers = ports.containers();
        // Also those of other servers that were used before.
        for host in &self.hosts {
            for forward in host.forwards.iter().filter(|f| f.container().is_some()) {
                let is_it = |(key, _, _, known): &(String, SharedString, String, _)| {
                    let known: &Forward = known;
                    *key == host.id && known.destination() == forward.destination()
                };
                if !containers.iter().any(is_it) {
                    let name = forward.label.as_deref().or(forward.container());
                    containers.push((
                        host.id.clone(),
                        host.name.clone().into(),
                        name.unwrap_or_default().into(),
                        forward.clone(),
                    ));
                }
            }
        }
        let count = |host: &Host| (host.id.clone(), ports.count(Some(&host.id)));
        let snippets = self.data.visible_snippets().into_iter().map(|s| (s.name, s.command));
        let open = self.places(cx).into_iter().filter_map(|place| place.terminal);
        Findable {
            open: open.filter_map(|t| t.read(cx).plan().host_id.clone()).collect(),
            ports: self.hosts.iter().map(count).collect(),
            hosts: self.hosts.clone(),
            containers,
            snippets: snippets.collect(),
            actions: self.offers(cx),
            has_terminal: self.panes().is_some(),
        }
    }

    /// All that can be done now.
    fn offers(&self, cx: &App) -> Vec<Offer> {
        let mut actions = Vec::new();
        let current = self.current(cx);
        if current.is_some() {
            if self.panes().is_some() {
                actions.extend([Action::SplitRight, Action::SplitDown, Action::SnippetsHere]);
            }
            actions.push(Action::AnotherTerminal);
            actions.extend(ServerPage::ALL.map(Action::PageHere));
            actions.push(Action::Close);
        }
        actions.push(Action::NewServer);
        actions.extend(Tool::ALL.map(Action::Tool));
        actions.extend([Action::Import, Action::ShowList, Action::LargerText, Action::SmallerText]);
        let name = current.map_or(SharedString::default(), |server| server.name);
        actions.into_iter().map(|action| Offer::new(action, &name)).collect()
    }

    pub(super) fn key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        let m = &ks.modifiers;
        let key = ks.key.as_str();
        let mac = cfg!(target_os = "macos");
        let command = if mac { m.platform && !m.control } else { m.control && m.shift && !m.alt };
        let arrow = match key {
            "left" => Some(Direction::Left),
            "right" => Some(Direction::Right),
            "up" => Some(Direction::Up),
            "down" => Some(Direction::Down),
            _ => None,
        };
        // A question over everything comes first.
        if self.closing.is_some() {
            if key == "escape" {
                self.closing = None;
                self.refocus(window, cx);
                cx.notify();
            }
            return cx.stop_propagation();
        }
        match key {
            "tab" if m.control => {
                let places = self.places(cx);
                if !places.is_empty() {
                    let current = places.iter().position(|place| self.is_shown(place, cx));
                    let step = if m.shift { places.len() - 1 } else { 1 };
                    let next = current.map_or(0, |current| (current + step) % places.len());
                    self.go_to(&places[next], window, cx);
                }
            }
            // Reaches this only where Tab has no other meaning.
            "tab" if m.shift && !command => window.focus_prev(cx),
            "tab" if !m.modified() => window.focus_next(cx),
            "escape" if self.peek => {
                self.peek = false;
                self.refocus(window, cx);
                cx.notify();
            }
            "escape" if self.active.is_none() && !matches!(self.page, Page::Start) => {
                self.leave_page(window, cx)
            }
            // Shells use Ctrl+K, so there it takes Shift as well.
            "k" if !mac && m.control && !m.alt => self.toggle_search(window, cx),
            _ if !command => return,
            _ if arrow.is_some() && (m.alt || !mac) => {
                if let (Some(direction), Some(panes)) = (arrow, self.panes().cloned()) {
                    panes.update(cx, |panes, cx| panes.move_focus(direction, window, cx));
                }
            }
            "q" if !m.alt => {
                if self.may_quit(window, cx) {
                    cx.quit()
                }
            }
            _ => {
                if let Some(action) = Action::of_keys(ks) {
                    self.act(&action, window, cx)
                } else if let Some(place) = self.numbered(ks, cx) {
                    self.go_to(&place, window, cx)
                } else {
                    return;
                }
            }
        }
        cx.stop_propagation();
    }

    /// The open one that a digit stands for.
    fn numbered(&self, pressed: &Keystroke, cx: &App) -> Option<Place> {
        if !cfg!(target_os = "macos") || pressed.modifiers.alt {
            return None;
        }
        let number: usize = pressed.key.parse().ok()?;
        self.places(cx).get(number.checked_sub(1)?).cloned()
    }
}
