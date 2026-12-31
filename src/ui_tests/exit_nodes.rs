//! Servers that need different exit nodes. This computer can use only one at a time.

use super::*;
use crate::core::tailscale::tests::Fake;

const ONE: &str = "100.64.0.1";
const TWO: &str = "100.64.0.2";

fn home(tailscale: &Fake) -> Home {
    Home::with(Setup { tailscale: Some(Cli(tailscale.cli())), ..Setup::default() })
}

/// Saves a server that needs this exit node.
fn behind(home: &Home, name: &str, node: &str) -> Host {
    home.server_with(name, |host| host.exit_node = Some(node.into()))
}

#[gpui::test]
fn another_exit_node_is_taken_over_only_after_asking(cx: &mut TestAppContext) {
    let tailscale = Fake::new("take-over", "", true);
    let home = home(&tailscale);
    let (first, second) = (behind(&home, "first", "one"), behind(&home, "second", "two"));
    let free = home.server("free");
    let mut app = home.open(cx);
    app.connect(&free);
    app.connect(&first);
    assert_eq!(tailscale.read("node"), ONE);

    app.open_terminal(&second);
    app.until("says what is in the way", |app| app.sees("Close first and connect"));
    assert_eq!(
        (app.open(), tailscale.read("node")),
        (vec_of(["free", "first", "second"]), ONE.into())
    );

    app.click("Close first and connect");
    app.connected();
    // The one that needs no exit node stays.
    assert_eq!((app.open(), app.shown()), (vec_of(["free", "second"]), "second".into()));
    assert_eq!(tailscale.read("node"), TWO);
}

#[gpui::test]
fn whoever_has_the_exit_node_can_keep_it(cx: &mut TestAppContext) {
    let tailscale = Fake::new("keep", "", true);
    let home = home(&tailscale);
    let (first, second) = (behind(&home, "first", "one"), behind(&home, "second", "two"));
    let mut app = home.open(cx);
    let kept = app.connect(&first);
    app.open_terminal(&second);
    app.until("says what is in the way", |app| app.sees("Close first and connect"));
    app.click("Cancel");
    assert!(app.open() == ["first"] && app.status(&kept) == Status::Connected);
    assert_eq!(tailscale.read("node"), ONE);

    // Nothing is in the way any more once it is closed by hand.
    drop(kept);
    app.command("w");
    app.until("gave the exit node back", |_| tailscale.read("node").is_empty());
    app.connect(&second);
    assert_eq!(tailscale.read("node"), TWO);
}

#[gpui::test]
fn ports_without_a_page_also_give_way(cx: &mut TestAppContext) {
    let tailscale = Fake::new("ports", "", true);
    let home = home(&tailscale);
    let first = home.server_with("first", |host| {
        host.exit_node = Some("one".into());
        host.forwards = vec![crate::core::hosts::Forward::parse("5432").unwrap()];
    });
    let second = behind(&home, "second", "two");
    let mut app = home.open(cx);
    app.act(Action::Tool(Tool::Ports));
    app.click(&format!("switch-{}-localhost-5432", first.id));
    app.until("switched the exit node", |_| tailscale.read("node") == ONE);
    app.press("escape");
    app.open_terminal(&second);
    app.until("says what is in the way", |app| app.sees("Close first and connect"));
    app.click("Close first and connect");
    app.connected();
    assert_eq!(app.read(|w, cx| w.ports.read(cx).count(None)), 0);
    assert_eq!(tailscale.read("node"), TWO);
}

#[gpui::test]
async fn an_exit_node_left_on_by_a_crash_can_be_switched_off(cx: &mut TestAppContext) {
    let tailscale = Fake::new("crash", "", true);
    let home = home(&tailscale);
    let before = home.services.store.dir().join("exit-node.json");
    let guard = runtime().block_on(home.services.exit_nodes.acquire("one")).unwrap();
    let state = std::fs::read(&before).unwrap();
    drop(guard);
    // As if it had never been given back.
    std::fs::write(&before, state).unwrap();
    std::fs::write(tailscale.cli().with_file_name("node"), ONE).unwrap();

    let mut app = home.open(cx);
    app.until("offers to switch it off", |app| app.sees("Turn it off"));
    assert_eq!(tailscale.read("node"), ONE);
    app.click("Turn it off");
    app.until("switched it off", |_| tailscale.read("node").is_empty());
    assert!(!app.sees("Turn it off"));
}
