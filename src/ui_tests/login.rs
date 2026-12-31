//! Questions on the way to a server.

use russh::keys::{Algorithm, PrivateKey, known_hosts};

use super::*;

/// A server that is saved without a password, and its passwords as they arrive.
fn stranger() -> (Home, Host, Server) {
    let home = Home::with(Setup { asks_about_keys: true, ..Setup::default() });
    let server = server(false);
    let host = home.save("web", start(server.clone()));
    (home, host, server)
}

fn received(server: &Server) -> Vec<String> {
    server.passwords.lock().unwrap().clone()
}

/// Up to the question for the password.
fn asked_for_password<'a>(home: &Home, host: &Host, cx: &'a mut TestAppContext) -> App<'a> {
    let mut app = home.open(cx);
    app.open_terminal(host);
    app.until("asks about the key", |app| app.sees("Trust and connect"));
    app.click("Trust and connect");
    app.until("asks for the password", |app| app.sees("Log in"));
    app
}

#[gpui::test]
fn an_unknown_key_is_trusted_only_by_its_button(cx: &mut TestAppContext) {
    let (home, host, _) = stranger();
    let mut app = home.open(cx);
    app.open_terminal(&host);
    app.until("asks about the key", |app| app.sees("Trust and connect"));
    app.press("enter");
    assert!(app.sees("Trust and connect") && !home.folder.file("known_hosts").exists());

    app.click("Trust and connect");
    app.until("asks for the password", |app| app.sees("Log in"));
    assert!(home.folder.file("known_hosts").exists());
}

#[gpui::test]
fn a_changed_key_is_replaced_only_by_typing_it(cx: &mut TestAppContext) {
    let (home, host, server) = stranger();
    let known = home.folder.file("known_hosts");
    let other = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
    let port = host.port.unwrap();
    known_hosts::learn_known_hosts_path("127.0.0.1", port, other.public_key(), &known).unwrap();
    let before = std::fs::read(&known).unwrap();

    let mut app = home.open(cx);
    app.open_terminal(&host);
    app.until("asks about the key", |app| app.sees("Replace key"));
    for refused in ["", "yes"] {
        app.write(refused);
        app.press("enter");
        app.click("Replace key");
        assert!(app.sees("Replace key"), "{refused:?} was taken for a yes");
    }
    assert_eq!(std::fs::read(&known).unwrap(), before);
    assert!(received(&server).is_empty());

    app.press("backspace backspace backspace");
    app.write("replace");
    app.press("enter");
    app.until("asks for the password", |app| app.sees("Log in"));
    assert_ne!(std::fs::read(&known).unwrap(), before);
}

#[gpui::test]
fn a_password_is_not_saved_unless_the_box_is_checked(cx: &mut TestAppContext) {
    let (home, host, _) = stranger();
    let mut app = asked_for_password(&home, &host, cx);
    app.write(PASSWORD);
    app.press("enter");
    let terminal = app.connected();
    // Answered by the server, so all that follows a login has happened.
    app.write("ping");
    app.until("echoed", |app| app.text(&terminal).contains("ping"));
    assert_eq!(home.password(&host.id), None);
}

#[gpui::test]
fn only_the_password_that_worked_is_saved(cx: &mut TestAppContext) {
    let (home, host, server) = stranger();
    let mut app = asked_for_password(&home, &host, cx);
    app.click("save");
    app.write("wrong");
    app.press("enter");
    app.until("asks again", |app| received(&server).len() == 1 && app.asks());
    assert_eq!(home.password(&host.id), None);
    app.write(PASSWORD);
    app.press("enter");
    app.connected();
    app.until("saved it", |_| home.password(&host.id).is_some());
    assert_eq!(home.password(&host.id).as_deref(), Some(PASSWORD));
}

#[gpui::test]
fn cancelling_a_question_closes_the_terminal(cx: &mut TestAppContext) {
    let (home, host, server) = stranger();
    let mut app = asked_for_password(&home, &host, cx);
    app.click("Cancel");
    assert_eq!((app.open(), app.shown()), (vec![], "Start".into()));
    assert!(received(&server).is_empty() && home.password(&host.id).is_none());

    app.open_terminal(&host);
    app.until("asks for the password", |app| app.sees("Log in"));
    app.press("escape");
    assert_eq!(app.shown(), "Start");
}

#[gpui::test]
fn a_failure_is_shown_and_enter_tries_again(cx: &mut TestAppContext) {
    let home = Home::new();
    let line = Line::to(start(server(false)));
    line.cut();
    let host = home.save("web", line.port);
    home.services.vault.set_password(&host.id, PASSWORD).unwrap();
    let mut app = home.open(cx);
    app.open_terminal(&host);
    app.until("failed", |app| app.sees("Try again ↵"));
    line.mend();
    app.press("enter");
    app.connected();
}

#[gpui::test]
fn a_question_takes_the_keys_only_from_its_own_terminal(cx: &mut TestAppContext) {
    let (home, host, server) = stranger();
    let mut app = home.open(cx);
    app.open_terminal(&host);
    let terminal = app.terminal();
    app.act(Action::NewServer);
    app.until("asks about the key", |app| terminal.read_with(app.cx, |t, cx| t.needs_you(cx)));
    app.write("typed.example");
    app.press("enter");
    let addresses: Vec<_> = home.data().hosts.into_iter().flat_map(|h| h.addresses).collect();
    assert_eq!(addresses, ["127.0.0.1", "typed.example"]);
    assert!(received(&server).is_empty());
}
