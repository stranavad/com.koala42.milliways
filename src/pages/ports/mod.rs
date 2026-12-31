//! Ports of servers, switched on and off while the app runs.

mod page;
mod port;

use std::sync::Arc;

use gpui::{App, Context, Entity, EventEmitter, SharedString, Window, prelude::*};
use tokio::sync::mpsc;

use crate::app::Services;
use crate::connection::{Link, Status};
use crate::core::hosts::{Forward, Host};
use crate::core::ssh::Plan;
use crate::core::tunnel::{self, Command, Event};
use crate::login::{Login, LoginEvent, SavePassword};
use crate::ui::words;
use crate::{servers, tasks};

pub use page::{PortsView, PortsViewEvent};
use port::PortList;

struct Server {
    /// See `servers::key`.
    key: String,
    name: SharedString,
    plan: Plan,
    tunnel: Option<mpsc::UnboundedSender<Command>>,
    /// Tells apart events of an earlier tunnel.
    run: u64,
    link: Link,
    login: Entity<Login>,
    /// A page about it is open, so the connection stays even without a port that is on.
    watched: bool,
    /// The server was asked for its ports and has not answered yet.
    finding: bool,
    /// It has answered before, so what is listed is more than what was used before.
    listed: bool,
    ports: PortList,
}

impl Server {
    fn send(&self, command: Command) {
        if let Some(tunnel) = &self.tunnel {
            let _ = tunnel.send(command);
        }
    }

    /// Connects now if the connection is lost.
    fn retry(&mut self, cx: &mut Context<Ports>) {
        if self.link.has_given_up() {
            self.link = Link::Connecting;
            self.login.update(cx, |login, cx| login.start(cx));
            self.send(Command::Retry);
        } else if self.link.is_retrying() {
            self.send(Command::Retry);
        }
    }
}

pub enum PortsEvent {
    Save(SavePassword),
    /// The user does not want to connect to this server.
    Cancelled(String),
    /// The ports remembered for a server were changed in the store.
    Changed,
}

/// All servers with open ports. Lives as long as the window.
pub struct Ports {
    services: Arc<Services>,
    servers: Vec<Server>,
    runs: u64,
    /// The page of all is shown.
    listing: bool,
    error: Option<SharedString>,
}

impl EventEmitter<PortsEvent> for Ports {}

impl Ports {
    pub fn new(services: Arc<Services>) -> Self {
        Self { services, servers: vec![], runs: 0, listing: false, error: None }
    }

    /// Number of ports that are on, of all servers or of one.
    pub fn count(&self, key: Option<&str>) -> usize {
        let servers = self.servers.iter().filter(|s| key.is_none_or(|key| s.key == key));
        servers.map(|server| server.ports.count()).sum()
    }

    fn status(&self, key: &str) -> Status {
        self.server(key).map_or(Status::Closed, |server| server.link.status())
    }

    fn needs_you(&self, key: &str, cx: &App) -> bool {
        self.server(key).is_some_and(|server| server.login.read(cx).has_question())
    }

    /// What is known to run in containers: server key and name, container and its port.
    pub fn containers(&self) -> Vec<(String, SharedString, String, Forward)> {
        let mut all = Vec::new();
        for server in &self.servers {
            for port in server.ports.iter().filter(|p| p.forward.container().is_some()) {
                let forward = port.forward.clone();
                all.push((server.key.clone(), server.name.clone(), port.name(), forward));
            }
        }
        all
    }

    fn server(&self, key: &str) -> Option<&Server> {
        self.servers.iter().find(|s| s.key == key)
    }

    fn server_mut(&mut self, key: &str) -> Option<&mut Server> {
        self.servers.iter_mut().find(|s| s.key == key)
    }

    /// Servers from the store. If it cannot be read, the pages say so.
    fn hosts(&mut self) -> Vec<Host> {
        match self.services.store.load() {
            Ok(data) => data.visible_hosts(),
            Err(e) => {
                self.error = Some(words::error(&e));
                vec![]
            }
        }
    }

    /// Ports that were used before.
    fn saved(&mut self, key: &str) -> Vec<Forward> {
        self.hosts().into_iter().find(|h| h.id == key).map_or(vec![], |h| h.forwards)
    }

    fn login(
        &self,
        key: &str,
        name: &str,
        plan: &Plan,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<Login> {
        let login = cx.new(|cx| Login::new(name.to_string(), plan.clone(), cx));
        cx.observe(&login, |_, _, cx| cx.notify()).detach();
        let key = key.to_string();
        cx.subscribe_in(&login, window, move |this, _, event, window, cx| match event {
            LoginEvent::Retry => this.find(&key, window, cx),
            LoginEvent::Cancel => {
                // With its ports in sight the page stays; the attempt has ended already.
                if !this.server(&key).is_some_and(|server| server.listed) {
                    cx.emit(PortsEvent::Cancelled(key.clone()))
                }
            }
        })
        .detach();
        login
    }

    fn add_server(
        &mut self,
        key: &str,
        name: &str,
        plan: Plan,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> &mut Server {
        let saved = self.saved(key);
        let at = match self.servers.iter().position(|s| s.key == key) {
            Some(at) => {
                // It may have been edited since.
                if self.servers[at].tunnel.is_none() {
                    let login = self.login(key, name, &plan, window, cx);
                    let server = &mut self.servers[at];
                    server.name = name.to_string().into();
                    (server.plan, server.login) = (plan, login);
                }
                at
            }
            None => {
                self.servers.push(Server {
                    key: key.into(),
                    name: name.to_string().into(),
                    login: self.login(key, name, &plan, window, cx),
                    plan,
                    tunnel: None,
                    run: 0,
                    link: Link::Idle,
                    watched: false,
                    finding: false,
                    listed: false,
                    ports: PortList::default(),
                });
                self.servers.len() - 1
            }
        };
        let server = &mut self.servers[at];
        for forward in saved {
            let port = server.ports.add(forward.clone());
            // Another port may have been chosen here meanwhile, on another computer.
            if !port.on {
                port.forward = forward;
            }
        }
        server
    }

    /// Adds the servers whose ports were used before.
    fn list_used(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.listing = true;
        let data = match self.services.store.load() {
            Ok(data) => data,
            Err(e) => return self.error = Some(words::error(&e)),
        };
        for host in data.visible_hosts() {
            if !host.forwards.is_empty()
                && let Ok(plan) = Plan::for_host(&data, &host.id)
            {
                self.add_server(&host.id, &host.name, plan, window, cx);
            }
        }
    }

    /// Connects and lists the server's ports.
    pub fn show(&mut self, name: &str, plan: &Plan, window: &mut Window, cx: &mut Context<Self>) {
        let key = servers::key(plan);
        self.add_server(&key, name, plan.clone(), window, cx).watched = true;
        self.find(&key, window, cx);
    }

    /// The page about a server was closed: switches its ports off.
    pub fn close(&mut self, key: &str, cx: &mut Context<Self>) {
        if let Some(server) = self.server_mut(key) {
            server.watched = false;
            server.ports.switch_off();
        }
        self.settle(cx);
    }

    fn find(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.connect(key, window, cx);
        if let Some(server) = self.server_mut(key) {
            server.finding = true;
            server.send(Command::Find);
            server.retry(cx);
        }
        cx.notify();
    }

    fn connect(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.runs += 1;
        let (run, services) = (self.runs, self.services.clone());
        let Some(server) = self.server_mut(key).filter(|s| s.tunnel.is_none()) else { return };
        let tunnel::Tunnel { commands, events } = tunnel::start(server.plan.clone(), services);
        server.tunnel = Some(commands);
        server.run = run;
        server.link = Link::Connecting;
        server.login.update(cx, |login, cx| login.start(cx));
        let key = key.to_string();
        tasks::for_each(events, window, cx, move |this, event, window, cx| {
            this.handle(&key, run, event, window, cx)
        })
        .detach();
    }

    fn handle(
        &mut self,
        key: &str,
        run: u64,
        event: Event,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saved = if let Event::Found(_) = event { self.saved(key) } else { vec![] };
        let server = self.server_mut(key).filter(|s| s.run == run && s.tunnel.is_some());
        let Some(server) = server else { return };
        match event {
            Event::Login(event) => {
                let save = server.login.update(cx, |login, cx| login.handle(event, window, cx));
                if let Some(save) = save {
                    cx.emit(PortsEvent::Save(save));
                }
            }
            Event::Connected => {
                server.link = Link::Connected;
                server.login.update(cx, |login, cx| login.done(cx));
            }
            Event::Lost { reason, retrying } => {
                server.finding &= retrying;
                server.link = Link::lost(&reason, retrying);
                let (link, listed) = (&server.link, server.listed);
                server.login.update(cx, |login, cx| login.ended(link, listed, cx));
            }
            Event::Found(found) => {
                (server.finding, server.listed) = (false, true);
                server.ports.found(found, &saved);
            }
            Event::Opened(forward, local) => match server.ports.get_mut(&forward) {
                // It may be open at another port by now.
                Some(port) if port.on && port.forward == forward => {
                    // Otherwise it would keep the connection open for nothing.
                    port.on = local.is_ok();
                    port.local = Some(local);
                }
                // Switched off before it was open.
                _ if local.is_ok() => server.send(Command::Close(forward)),
                _ => {}
            },
        }
    }

    fn toggle(
        &mut self,
        key: &str,
        forward: &Forward,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.connect(key, window, cx);
        let Some(server) = self.server_mut(key) else { return };
        let Some(port) = server.ports.get_mut(forward) else { return };
        port.on = !port.on;
        port.local = None;
        let on = port.on;
        let forward = port.forward.clone();
        if on {
            server.send(Command::Open(forward.clone()));
            server.retry(cx);
            let remembered = self.services.store.remember_forward(key, &forward);
            self.changed(remembered, cx);
        } else {
            server.send(Command::Close(forward));
        }
        cx.notify();
    }

    /// Chooses where a port is on this computer, for now and later. One that is on moves there.
    fn set_local(&mut self, key: &str, forward: &Forward, local: u16, cx: &mut Context<Self>) {
        let Some(server) = self.server_mut(key) else { return };
        let Some(port) = server.ports.get_mut(forward) else { return };
        let old = port.forward.clone();
        // Choosing the same again tries once more if it was taken.
        if old.local_port == local && !port.is_misplaced() {
            return;
        }
        port.forward.local_port = local;
        port.local = None;
        let (on, new) = (port.on, port.forward.clone());
        if on {
            server.send(Command::Close(old));
            server.send(Command::Open(new.clone()));
        }
        let remembered = self.services.store.remember_forward(key, &new);
        self.changed(remembered, cx);
        cx.notify();
    }

    /// Opens a port if it is not open yet.
    pub fn open(
        &mut self,
        key: &str,
        forward: &Forward,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let port = self.server_mut(key).and_then(|s| s.ports.get_mut(forward));
        if port.is_some_and(|port| !port.on) {
            self.toggle(key, forward, window, cx);
        }
    }

    fn forget(&mut self, key: &str, forward: &Forward, cx: &mut Context<Self>) {
        let forgotten = self.services.store.forget_forward(key, forward);
        self.changed(forgotten, cx);
        if let Some(server) = self.server_mut(key) {
            server.ports.forget(forward);
        }
        cx.notify();
    }

    /// After the store was written.
    fn changed(&mut self, saved: anyhow::Result<()>, cx: &mut Context<Self>) {
        match saved {
            Ok(()) => cx.emit(PortsEvent::Changed),
            Err(e) => self.error = Some(words::error(&e)),
        }
    }

    /// Call when the page of all is not shown any more.
    fn leave(&mut self, cx: &mut Context<Self>) {
        self.listing = false;
        self.settle(cx);
    }

    /// Key and name of servers connected through an exit node, with that node.
    pub fn exit_nodes(&self) -> Vec<(String, SharedString, String)> {
        let connected =
            self.servers.iter().filter(|s| s.tunnel.is_some() && !s.link.has_given_up());
        let node = |s: &Server| {
            Some((s.key.clone(), s.name.clone(), servers::exit_node(&s.plan)?.clone()))
        };
        connected.filter_map(node).collect()
    }

    /// Disconnects from servers without a port that is on. Call when nobody looks any more.
    fn settle(&mut self, cx: &mut Context<Self>) {
        let listing = self.listing;
        self.servers.retain_mut(|server| {
            let used = server.watched || server.ports.count() > 0;
            if !used {
                // Ends the connection. The page of all still lists its ports.
                (server.tunnel, server.link) = (None, Link::Idle);
                (server.finding, server.listed) = (false, false);
                server.login.update(cx, |login, cx| login.done(cx));
            }
            used || listing
        });
        self.error = None;
        cx.notify();
    }
}
