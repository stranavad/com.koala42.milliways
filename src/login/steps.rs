//! The steps of connecting to a server, and how far they are.

use std::cmp::Ordering;

use gpui::SharedString;

use crate::core::ssh::{Plan, Step};
use crate::servers;

/// In the order in which they happen.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) enum Kind {
    ExitNode,
    Through,
    Reach,
    Key,
    LogIn,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Progress {
    Later,
    Now,
    Done,
    Failed,
}

pub(super) struct Line {
    pub(super) kind: Kind,
    /// Of the exit node or server.
    pub(super) name: String,
    pub(super) about: SharedString,
}

impl Line {
    fn new(kind: Kind, name: String) -> Self {
        Self { kind, name, about: "".into() }
    }

    pub(super) fn title(&self, progress: Progress) -> String {
        let Self { kind, name, .. } = self;
        match (kind, progress) {
            (Kind::ExitNode, Progress::Done) => format!("Exit node {name} is on"),
            (Kind::ExitNode, Progress::Now) => format!("Switching to exit node {name}"),
            (Kind::ExitNode, _) => format!("Exit node {name}"),
            (Kind::Through, Progress::Done) => format!("Connected to {name}"),
            (Kind::Through, _) => format!("Connect to {name} first"),
            (Kind::Reach, Progress::Done) => format!("{name} answered"),
            (Kind::Reach, _) => format!("Reach {name}"),
            (Kind::Key, Progress::Done) => "The server’s key is known".into(),
            (Kind::Key, _) => "Check the server’s key".into(),
            (Kind::LogIn, Progress::Done) => "Logged in".into(),
            (Kind::LogIn, _) => "Log in".into(),
        }
    }
}

pub(super) struct Steps {
    lines: Vec<Line>,
    /// `None` before the first step.
    current: Option<Kind>,
    /// The server now being connected to, if it is only on the way.
    through: Option<String>,
}

impl Steps {
    /// Those that the plan foresees.
    pub(super) fn new(plan: &Plan) -> Self {
        let exit = servers::exit_node(plan).map(|node| Line::new(Kind::ExitNode, short(node)));
        let through = plan.jump.as_ref().map(|jump| Line::new(Kind::Through, jump.name()));
        let address = plan.addresses.first();
        let address = address.map_or(String::new(), |target| target.address.name().to_string());
        let own =
            [(Kind::Reach, address), (Kind::Key, String::new()), (Kind::LogIn, String::new())];
        let own = own.map(|(kind, name)| Line::new(kind, name));
        let lines = exit.into_iter().chain(through).chain(own).collect();
        Self { lines, current: None, through: None }
    }

    /// Goes on to a step, on a server that is only passed if there is `through`.
    pub(super) fn go_to(&mut self, step: Step, through: Option<String>) {
        let (kind, name, about) = match (&through, step) {
            (_, Step::ExitNode(_)) => (Kind::ExitNode, None, "".into()),
            (Some(server), step) => {
                let about = match step {
                    Step::Reach(place) => format!("Reaching {place}"),
                    Step::Key(_) => "Checking its key".into(),
                    Step::LogIn(login) => format!("Logging in as {login}"),
                    Step::ExitNode(_) => String::new(),
                };
                (Kind::Through, Some(server.clone()), about.into())
            }
            (None, Step::Reach(place)) => {
                let (host, port) = split_place(&place);
                (Kind::Reach, Some(host), port)
            }
            (None, Step::Key(place)) => {
                let (host, port) = split_place(&place);
                if let Some(line) = self.lines.iter_mut().find(|line| line.kind == Kind::Reach) {
                    (line.name, line.about) = (host, port);
                }
                (Kind::Key, None, "".into())
            }
            (None, Step::LogIn(login)) => (Kind::LogIn, None, format!("As {login}").into()),
        };
        // Servers to go through may also come from ~/.ssh/config.
        let place = match self.lines.iter().position(|line| line.kind == kind) {
            Some(place) => place,
            None => {
                let place = self.lines.partition_point(|line| line.kind < kind);
                self.lines.insert(place, Line::new(kind, String::new()));
                place
            }
        };
        let line = &mut self.lines[place];
        if let Some(name) = name {
            line.name = name;
        }
        line.about = about;
        (self.current, self.through) = (Some(kind), through);
    }

    pub(super) fn through(&self) -> Option<&String> {
        self.through.as_ref()
    }

    /// `failed` if the current step did.
    pub(super) fn all(&self, failed: bool) -> impl Iterator<Item = (&Line, Progress)> {
        // Before the first step the first line is the current one.
        let current = self.current.or(self.lines.first().map(|line| line.kind));
        self.lines.iter().map(move |line| {
            let progress = match Some(line.kind).cmp(&current) {
                Ordering::Less => Progress::Done,
                Ordering::Greater => Progress::Later,
                Ordering::Equal if failed => Progress::Failed,
                Ordering::Equal => Progress::Now,
            };
            (line, progress)
        })
    }
}

/// Splits the port off `host:port`.
fn split_place(place: &str) -> (String, SharedString) {
    match place.rsplit_once(':') {
        Some((host, port)) if port.parse::<u16>().is_ok() => {
            (host.into(), format!("Port {port}").into())
        }
        _ => (place.into(), "".into()),
    }
}

/// The first part of a device's name in the tailnet.
fn short(node: &str) -> String {
    let is_address = node.parse::<std::net::IpAddr>().is_ok();
    if is_address { node.into() } else { node.split('.').next().unwrap_or(node).into() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ssh::Target;

    fn plan(address: &str) -> Plan {
        Target::parse(address).unwrap().into()
    }

    /// Titles with what stands below them.
    fn texts(steps: &Steps, failed: bool) -> Vec<String> {
        let text =
            |(line, progress): (&Line, _)| format!("{} {}", line.title(progress), line.about);
        steps.all(failed).map(|line| text(line).trim_end().to_string()).collect()
    }

    fn progress(steps: &Steps, failed: bool) -> Vec<Progress> {
        steps.all(failed).map(|(_, progress)| progress).collect()
    }

    #[test]
    fn follows_the_steps_of_a_server() {
        use Progress::*;
        let mut steps = Steps::new(&plan("10.0.4.11"));
        assert_eq!(texts(&steps, false), ["Reach 10.0.4.11", "Check the server’s key", "Log in"]);
        assert_eq!(progress(&steps, false), [Now, Later, Later]);
        steps.go_to(Step::Key("web.example.com:2222".into()), None);
        let shown = ["web.example.com answered Port 2222", "Check the server’s key", "Log in"];
        assert_eq!(texts(&steps, false), shown);
        steps.go_to(Step::LogIn("deploy".into()), None);
        assert_eq!(progress(&steps, false), [Done, Done, Now]);
        assert_eq!(progress(&steps, true), [Done, Done, Failed]);
        assert_eq!(texts(&steps, false)[2], "Log in As deploy");
    }

    #[test]
    fn shows_the_way_to_a_server() {
        let mut jump = plan("gate.example.com");
        jump.exit_node = Some("office-pi.example.ts.net".into());
        let mut steps = Steps::new(&Plan { jump: Some(Box::new(jump)), ..plan("db-1") });
        assert_eq!(
            texts(&steps, false)[..2],
            ["Switching to exit node office-pi", "Connect to gate.example.com first"]
        );
        steps.go_to(Step::Reach("10.0.0.1:22".into()), Some("gate".into()));
        assert_eq!(
            texts(&steps, false)[..2],
            ["Exit node office-pi is on", "Connect to gate first Reaching 10.0.0.1:22"]
        );
        assert_eq!(steps.through().map(String::as_str), Some("gate"));
        steps.go_to(Step::Reach("db-1:22".into()), None);
        assert_eq!(
            texts(&steps, false)[1..3],
            ["Connected to gate Reaching 10.0.0.1:22", "Reach db-1 Port 22"]
        );
        assert_eq!(steps.through(), None);
    }

    #[test]
    fn adds_a_server_on_the_way_that_was_not_planned() {
        let mut steps = Steps::new(&plan("db-1"));
        steps.go_to(Step::Reach("10.0.0.1:22".into()), Some("gate".into()));
        assert_eq!(progress(&steps, false).len(), 4);
        assert_eq!(texts(&steps, false)[0], "Connect to gate first Reaching 10.0.0.1:22");
    }

    #[test]
    fn shortens_names_of_devices() {
        assert_eq!(short("nas.example.ts.net"), "nas");
        assert_eq!(short("100.64.0.5"), "100.64.0.5");
    }
}
