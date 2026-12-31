//! Ports of servers. The invented server lists what a test puts into its output.

use super::*;
use crate::core::hosts::Forward;

/// Something that listens "on the server", which is this computer, and says hi.
fn greeter() -> u16 {
    use tokio::io::AsyncWriteExt as _;
    let listener = runtime().block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let port = listener.local_addr().unwrap().port();
    runtime().spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let _ = stream.write_all(b"hi").await;
        }
    });
    port
}

/// What is said at this port of this computer, if anything answers.
fn hear(port: u16) -> Option<String> {
    use tokio::io::AsyncReadExt as _;
    runtime().block_on(async {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.ok()?;
        let mut text = String::new();
        stream.read_to_string(&mut text).await.ok()?;
        Some(text)
    })
}

/// A saved server on which something listens at this port.
fn listening(home: &Home, name: &str, port: u16) -> Host {
    let server = server(false);
    *server.output.lock().unwrap() =
        format!("LISTEN 0 511 127.0.0.1:{port} 0.0.0.0:* users:((\"node\",pid=9,fd=1))\n");
    let host = home.save(name, start(server));
    home.services.vault.set_password(&host.id, PASSWORD).unwrap();
    host
}

fn switch(host: &Host, port: u16) -> String {
    format!("switch-{}-localhost-{port}", host.id)
}

impl App<'_> {
    fn open_ports(&mut self, host: &Host) {
        self.perform(Do::Page(ServerPage::Ports, host.id.clone()));
    }

    fn count(&self) -> usize {
        self.read(|w, cx| w.ports.read(cx).count(None))
    }

    /// Where the only port that is on can be reached, from its Copy button.
    #[track_caller]
    fn local_port(&mut self) -> u16 {
        self.until("opened the port", |app| app.sees("Copy"));
        self.click("Copy");
        let address = self.cx.read_from_clipboard().and_then(|item| item.text()).unwrap();
        address.strip_prefix("localhost:").unwrap().parse().unwrap()
    }
}

#[gpui::test]
fn a_port_works_while_it_is_on(cx: &mut TestAppContext) {
    let (home, port) = (Home::new(), greeter());
    let host = listening(&home, "web", port);
    let mut app = home.open(cx);
    app.open_ports(&host);
    app.until("found the port", |app| app.sees(&switch(&host, port)));
    assert_eq!(app.count(), 0);

    app.click(&switch(&host, port));
    let local = app.local_port();
    // The same one is taken by the server itself here.
    assert_ne!(local, port);
    assert_eq!(hear(local).as_deref(), Some("hi"));

    app.click(&switch(&host, port));
    app.until("closed the port", |_| hear(local).is_none());
    assert_eq!(app.count(), 0);
}

#[gpui::test]
fn closing_the_page_switches_its_ports_off(cx: &mut TestAppContext) {
    let (home, port) = (Home::new(), greeter());
    let host = listening(&home, "web", port);
    let mut app = home.open(cx);
    app.open_ports(&host);
    app.until("found the port", |app| app.sees(&switch(&host, port)));
    app.click(&switch(&host, port));
    let local = app.local_port();
    // Looking at something else changes nothing.
    app.act(Action::NewServer);
    assert_eq!(hear(local).as_deref(), Some("hi"));

    app.press("escape");
    app.command("w");
    assert_eq!((app.open(), app.count()), (vec![], 0));
    app.until("closed the port", |_| hear(local).is_none());
}

#[gpui::test]
fn a_port_used_before_needs_no_page_of_its_server(cx: &mut TestAppContext) {
    let (home, port) = (Home::new(), greeter());
    let host = listening(&home, "web", port);
    let used = Forward::parse(&port.to_string()).unwrap();
    home.services.store.remember_forward(&host.id, &used).unwrap();
    let mut app = home.open(cx);
    app.act(Action::Tool(Tool::Ports));
    // Nothing is opened by itself.
    assert_eq!(app.count(), 0);
    app.click(&switch(&host, port));
    let local = app.local_port();
    app.press("escape");
    assert_eq!(app.shown(), "Start");
    assert_eq!(hear(local).as_deref(), Some("hi"));

    app.act(Action::Tool(Tool::Ports));
    app.click(&switch(&host, port));
    app.until("closed the port", |_| hear(local).is_none());
    app.click("Forget");
    assert!(!app.sees(&switch(&host, port)));
    assert!(home.data().visible_hosts()[0].forwards.is_empty());
}

#[gpui::test]
fn a_port_that_is_not_listed_can_be_typed(cx: &mut TestAppContext) {
    let (home, port) = (Home::new(), greeter());
    let host = home.server("web");
    let mut app = home.open(cx);
    app.open_ports(&host);
    app.until("connected", |app| app.page_status() == Status::Connected);
    app.write("nonsense");
    app.press("enter");
    assert_eq!(app.count(), 0);
    app.press("home shift-end backspace");
    app.write(&format!("127.0.0.1:{port}"));
    app.press("enter");
    let local = app.local_port();
    assert_eq!(hear(local).as_deref(), Some("hi"));
    // To be offered again the next time.
    assert_eq!(home.data().hosts[0].forwards.len(), 1);
}

#[gpui::test]
fn a_port_comes_back_with_the_connection(cx: &mut TestAppContext) {
    let (home, port) = (Home::new(), greeter());
    let host = listening(&home, "web", port);
    let line = Line::to(host.port.unwrap());
    let host = home.services.store.save_host(Host { port: Some(line.port), ..host }).unwrap();
    let mut app = home.open(cx);
    app.open_ports(&host);
    app.until("found the port", |app| app.sees(&switch(&host, port)));
    app.click(&switch(&host, port));
    let local = app.local_port();

    line.cut();
    app.until("noticed", |app| app.sees("Try now"));
    line.mend();
    app.until("came back", |app| {
        if app.sees("Try now") {
            app.click("Try now");
        }
        hear(local).as_deref() == Some("hi")
    });
    assert_eq!(app.count(), 1);
}

#[gpui::test]
fn cancelling_the_login_closes_the_page(cx: &mut TestAppContext) {
    let home = Home::new();
    let host = home.save("web", start(server(false)));
    let mut app = home.open(cx);
    app.open_ports(&host);
    app.until("asks for the password", |app| app.sees("Log in"));
    app.click("Cancel");
    assert_eq!((app.open(), app.shown()), (vec![], "Start".into()));
}

#[gpui::test]
fn a_port_of_a_container_is_found_by_the_search_at_once(cx: &mut TestAppContext) {
    let (home, port) = (Home::new(), greeter());
    let server = server(false);
    *server.output.lock().unwrap() =
        format!("container|/orders|postgres:18||||127.0.0.1,|{port}/tcp,\n");
    let host = home.save("web", start(server));
    home.services.vault.set_password(&host.id, PASSWORD).unwrap();
    let mut app = home.open(cx);
    app.open_ports(&host);
    let switch = format!("switch-{}-docker:orders-{port}", host.id);
    app.until("found the container", |app| app.sees(&switch));
    app.click(&switch);
    assert_eq!(hear(app.local_port()).as_deref(), Some("hi"));
    app.command("w");
    assert_eq!((app.open(), app.count()), (vec![], 0));

    app.command("k");
    app.write("orders");
    app.press("enter");
    assert_eq!((app.shown(), app.count()), ("web Ports".into(), 1));
    assert_eq!(hear(app.local_port()).as_deref(), Some("hi"));
}

#[gpui::test]
fn pages_of_an_unsaved_server_are_opened_once(cx: &mut TestAppContext) {
    let home = Home::new();
    let mut app = home.open(cx);
    app.connect_to(start(server(false)));
    for page in ServerPage::ALL {
        for _ in 0..2 {
            app.act(Action::PageHere(page));
            assert!(app.shown().ends_with(page.name()));
        }
    }
    assert_eq!(app.open().len(), 1 + ServerPage::ALL.len());
}

/// A port of this computer that is free now.
fn free() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

fn row(host: &Host, port: u16) -> String {
    format!("row-{}-localhost-{port}", host.id)
}

#[gpui::test]
fn the_port_here_is_chosen_and_remembered(cx: &mut TestAppContext) {
    let (home, port) = (Home::new(), greeter());
    let (host, other) = (listening(&home, "web", port), listening(&home, "other", port));
    let (first, second) = (free(), free());
    let forwards = |host: &Host| {
        let data = home.data();
        data.hosts.iter().find(|h| h.id == host.id).unwrap().forwards.clone()
    };
    let mut app = home.open(cx);
    app.open_ports(&host);
    app.until("found the port", |app| app.sees(&switch(&host, port)));

    // Before it is on.
    app.hover(&row(&host, port));
    app.click("Change");
    app.write("nonsense");
    app.press("enter");
    assert!(app.sees("error") && forwards(&host).is_empty());
    app.press("home shift-end backspace");
    app.write(&first.to_string());
    app.press("enter");
    assert_eq!((app.count(), forwards(&host)[0].local_port), (0, first));
    app.click(&switch(&host, port));
    assert_eq!(app.local_port(), first);
    assert_eq!(hear(first).as_deref(), Some("hi"));

    // While it is on, it moves.
    app.click("Change");
    app.write("1");
    app.press("escape");
    assert_eq!((app.local_port(), app.shown()), (first, "web Ports".into()));
    app.click("Change");
    app.write(&second.to_string());
    app.click("Save");
    assert_eq!(app.local_port(), second);
    assert_eq!(hear(second).as_deref(), Some("hi"));
    app.until("closed the old one", |_| hear(first).is_none());

    // Opened again it is the same, also if it is typed without a port for this computer.
    app.command("w");
    app.open_ports(&host);
    app.until("found the port", |app| app.sees(&switch(&host, port)));
    app.write(&port.to_string());
    app.press("enter");
    assert_eq!(app.local_port(), second);

    // Another server has its own.
    app.open_ports(&other);
    app.until("found the port", |app| app.sees(&switch(&other, port)));
    assert!(forwards(&other).is_empty());
    app.click(&switch(&other, port));
    assert_ne!(app.local_port(), second);
    assert_eq!(forwards(&host)[0].local_port, second);
}

#[gpui::test]
fn an_empty_field_goes_back_to_the_same_port(cx: &mut TestAppContext) {
    let (home, port) = (Home::new(), greeter());
    let host = listening(&home, "web", port);
    let chosen = Forward::parse(&format!("{}:{port}", free())).unwrap();
    home.services.store.remember_forward(&host.id, &chosen).unwrap();
    let mut app = home.open(cx);
    // Works on the page of all, too.
    app.act(Action::Tool(Tool::Ports));
    app.hover(&row(&host, port));
    app.click("Change");
    app.press("backspace enter");
    assert_eq!(home.data().hosts[0].forwards[0].local_port, port);
}

#[gpui::test]
fn a_port_that_was_taken_can_be_tried_again(cx: &mut TestAppContext) {
    let (home, port) = (Home::new(), greeter());
    let host = listening(&home, "web", port);
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let wanted = taken.local_addr().unwrap().port();
    let mut app = home.open(cx);
    app.open_ports(&host);
    app.until("found the port", |app| app.sees(&switch(&host, port)));
    app.write(&format!("{wanted}:{port}"));
    app.press("enter");
    assert_ne!(app.local_port(), wanted);
    drop(taken);
    app.click("Change");
    app.press("enter");
    assert_eq!(app.local_port(), wanted);

    // The same port as there can be asked for by typing it, too.
    app.click("Search");
    app.write(&format!("{port}:{port}"));
    app.press("enter");
    app.until("moved", |_| home.data().hosts[0].forwards[0].local_port == port);

    // Searching ends the change of a port, so Escape empties the search.
    app.until("opened the port", |app| app.sees("Change"));
    app.click("Change");
    assert!(app.sees("Cancel"));
    app.click("Search");
    app.write("nothing");
    app.press("escape");
    assert!(app.sees(&switch(&host, port)) && !app.sees("Cancel"));
}
