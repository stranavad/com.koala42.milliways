//! A port of a server, and the list of all of one server.

use crate::core::hosts::{Destination, Forward};
use crate::core::tunnel::Listening;

/// Usual ports of programs that a browser cannot talk to.
const OTHERS: [u16; 11] = [22, 25, 53, 587, 1433, 3306, 5432, 6379, 11211, 27017, 33060];

#[derive(Debug, PartialEq)]
pub(super) struct Port {
    pub(super) forward: Forward,
    pub(super) program: Option<String>,
    /// More about a container.
    pub(super) detail: Option<String>,
    /// Something listens there now, as far as is known.
    pub(super) found: bool,
    pub(super) on: bool,
    /// Where it can be reached on this computer, or why it cannot.
    pub(super) local: Option<Result<u16, String>>,
}

/// Whether a port has another number here only because low ones need root.
fn is_raised(wanted: u16, local: u16) -> bool {
    wanted < 1024 && local == wanted + 8000
}

impl Port {
    fn new(forward: Forward) -> Self {
        Self { forward, program: None, detail: None, found: false, on: false, local: None }
    }

    /// The server's own ports by number, then those of containers by name.
    fn place(&self) -> (bool, &str, u16) {
        let Forward { remote_port, label, .. } = &self.forward;
        let container = self.forward.container();
        let name = container.map_or("", |name| label.as_deref().unwrap_or(name));
        (container.is_some(), name, *remote_port)
    }

    pub(super) fn name(&self) -> String {
        let Forward { remote_host, remote_port, label, .. } = &self.forward;
        let container = label.as_deref().or(self.forward.container());
        match self.program.as_deref().or(container) {
            Some(name) => name.into(),
            None if *remote_host != Destination::Localhost => remote_host.to_string(),
            None => format!("Port {remote_port}"),
        }
    }

    /// What else there is to say, such as why it got another port here.
    pub(super) fn about(&self, listed: bool) -> String {
        let Forward { remote_host, local_port, .. } = &self.forward;
        let mut parts = Vec::new();
        if self.on
            && let Some(Ok(local)) = self.local
            && local != *local_port
        {
            parts.push(if is_raised(*local_port, local) {
                "ports below 1024 get 8000 added here".to_string()
            } else {
                format!("{local_port} was taken here")
            });
        }
        if self.forward.container().is_some() {
            parts.extend(self.detail.clone().filter(|_| self.found));
        } else if *remote_host != Destination::Localhost && self.program.is_some() {
            parts.push(format!("on {remote_host}"));
        }
        if listed
            && !self.found
            && (*remote_host == Destination::Localhost || self.forward.container().is_some())
        {
            parts.push("not running now".into());
        }
        parts.join(", ")
    }

    /// It is not where it should be on this computer, because that was taken or failed.
    pub(super) fn is_misplaced(&self) -> bool {
        let wanted = self.forward.local_port;
        match self.local {
            Some(Ok(local)) => local != wanted && !is_raised(wanted, local),
            Some(Err(_)) => true,
            None => false,
        }
    }

    /// Whether a browser could show it.
    pub(super) fn is_page(&self) -> bool {
        let name = self.name().to_lowercase() + self.detail.as_deref().unwrap_or_default();
        let others = ["postgres", "mysql", "mariadb", "redis", "mongo", "sshd", "valkey"];
        !OTHERS.contains(&self.forward.remote_port) && !others.iter().any(|o| name.contains(o))
    }

    pub(super) fn matches(&self, query: &str) -> bool {
        let Forward { remote_host, remote_port, label, .. } = &self.forward;
        let texts = [label.as_ref(), self.program.as_ref(), self.detail.as_ref()];
        remote_port.to_string().starts_with(query)
            || remote_host.to_string().contains(query)
            || texts.into_iter().flatten().any(|text| text.to_lowercase().contains(query))
    }
}

/// In the order in which they are shown, one for each destination.
#[derive(Default)]
pub(super) struct PortList(Vec<Port>);

impl PortList {
    pub(super) fn iter(&self) -> impl Iterator<Item = &Port> {
        self.0.iter()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Number of ports that are on.
    pub(super) fn count(&self) -> usize {
        self.0.iter().filter(|port| port.on).count()
    }

    fn position(&self, forward: &Forward) -> Option<usize> {
        self.0.iter().position(|p| p.forward.destination() == forward.destination())
    }

    pub(super) fn get_mut(&mut self, forward: &Forward) -> Option<&mut Port> {
        self.position(forward).map(|at| &mut self.0[at])
    }

    /// The port that is known already stays as it is.
    pub(super) fn add(&mut self, forward: Forward) -> &mut Port {
        let at = self.position(&forward).unwrap_or_else(|| {
            let port = Port::new(forward);
            let at = self.0.partition_point(|p| p.place() <= port.place());
            self.0.insert(at, port);
            at
        });
        &mut self.0[at]
    }

    /// Takes over what listens on the server now. Ports that do not are kept if they are on or
    /// `saved`.
    pub(super) fn found(&mut self, found: Vec<Listening>, saved: &[Forward]) {
        for port in &mut self.0 {
            (port.found, port.program, port.detail) = (false, None, None);
        }
        for Listening { port, host, program, detail } in found {
            let mut forward =
                Forward { local_port: port, remote_host: host, remote_port: port, label: None };
            if forward.container().is_some() {
                forward.label = program.clone();
            }
            let port = self.add(forward);
            (port.found, port.program, port.detail) = (true, program, detail);
        }
        let is_saved = |p: &Port| saved.iter().any(|f| f.destination() == p.forward.destination());
        self.0.retain(|p| p.found || p.on || is_saved(p));
    }

    /// It stays if it is of use anyway, but without a port chosen for it here.
    pub(super) fn forget(&mut self, forward: &Forward) {
        if let Some(port) = self.get_mut(forward).filter(|port| !port.on) {
            port.forward.local_port = port.forward.remote_port;
        }
        self.0.retain(|p| p.on || p.found || p.forward.destination() != forward.destination());
    }

    pub(super) fn switch_off(&mut self) {
        for port in &mut self.0 {
            (port.on, port.local) = (false, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn forward(text: &str) -> Forward {
        Forward::parse(text).unwrap()
    }

    fn listening(port: u16, host: &str, program: Option<&str>) -> Listening {
        Listening {
            port,
            host: host.to_string().into(),
            program: program.map(Into::into),
            detail: None,
        }
    }

    fn container(name: &str) -> String {
        format!("docker:{name}")
    }

    fn names(ports: &PortList) -> Vec<String> {
        ports.iter().map(Port::name).collect()
    }

    #[test]
    fn lists_own_ports_by_number_then_containers_by_name() {
        let mut ports = PortList::default();
        let found = vec![
            listening(80, &container("z"), Some("web")),
            listening(8080, "localhost", None),
            listening(5432, &container("y"), Some("db")),
            listening(22, "localhost", Some("sshd")),
        ];
        ports.found(found, &[]);
        assert_eq!(names(&ports), ["sshd", "Port 8080", "db", "web"]);
        // Again it is the same port.
        ports.add(forward("9000:localhost:8080")).on = true;
        assert_eq!((ports.iter().count(), ports.count()), (4, 1));
        assert_eq!(ports.get_mut(&forward("8080")).unwrap().forward.local_port, 8080);
    }

    #[test]
    fn keeps_ports_that_are_on_or_saved() {
        let mut ports = PortList::default();
        ports.add(forward("3000")).on = true;
        ports.add(forward("4000"));
        ports.found(vec![listening(5000, "localhost", Some("api"))], &[forward("4000")]);
        assert_eq!(names(&ports), ["Port 3000", "Port 4000", "api"]);
        ports.found(vec![], &[]);
        assert_eq!(names(&ports), ["Port 3000"]);
        ports.forget(&forward("3000"));
        assert!(!ports.is_empty(), "it is on");
        ports.switch_off();
        ports.forget(&forward("3000"));
        assert!(ports.is_empty());
    }

    #[test]
    fn forgets_the_port_chosen_here() {
        let mut ports = PortList::default();
        ports.add(forward("9000:3000"));
        ports.found(vec![listening(3000, "localhost", None)], &[]);
        assert_eq!(ports.iter().next().unwrap().forward, forward("9000:3000"));
        ports.forget(&forward("9000:3000"));
        assert_eq!(ports.iter().next().unwrap().forward, forward("3000"));
    }

    #[test]
    fn says_what_is_special_about_a_port() {
        let port = |text: &str| Port { found: true, ..Port::new(forward(text)) };
        let open = |text: &str, local| Port { on: true, local: Some(Ok(local)), ..port(text) };
        assert_eq!(port("3000").about(true), "");
        assert_eq!(open("80", 8080).about(true), "ports below 1024 get 8000 added here");
        assert_eq!(open("5432", 15432).about(true), "5432 was taken here");
        assert_eq!(open("5432", 5432).about(true), "");
        assert!(open("5432", 15432).is_misplaced());
        assert!(!open("5432", 5432).is_misplaced() && !open("80", 8080).is_misplaced());
        let gone = Port::new(forward("3000"));
        assert_eq!((&*gone.about(true), &*gone.about(false)), ("not running now", ""));
        assert_eq!(Port::new(forward("10.0.0.5:80")).name(), "10.0.0.5");
    }

    #[test]
    fn offers_only_pages_to_a_browser() {
        let named =
            |program: &str| Port { program: Some(program.into()), ..Port::new(forward("3000")) };
        assert!(named("node").is_page() && !named("Postgres").is_page());
        assert!(!Port::new(forward("6379")).is_page());
    }

    #[test]
    fn is_found_by_number_and_words() {
        let port = Port { program: Some("Grafana".into()), ..Port::new(forward("3000")) };
        for query in ["30", "graf", "localhost", ""] {
            assert!(port.matches(query), "{query}");
        }
        assert!(!port.matches("000"));
    }
}
