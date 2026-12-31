//! The list of servers.

use super::*;
use crate::core::hosts::Forward;
use crate::workspace::sidebar::WIDTH;

fn row(host: &Host) -> String {
    format!("server-{}", host.id)
}

impl App<'_> {
    /// Whether the dot of a server in the list has the color of this status.
    fn list_shows(&mut self, status: Status) -> bool {
        self.cx.run_until_parked();
        self.cx.update(|window, _| {
            let edge = px(WIDTH).scale(window.scale_factor());
            let color = gpui::Background::from(status.color());
            window.painted_quads().iter().any(|q| q.background == color && q.bounds.right() < edge)
        })
    }
}

#[gpui::test]
fn a_folded_group_still_shows_what_is_open(cx: &mut TestAppContext) {
    let home = Home::new();
    let group = |host: &mut Host| host.group = Some("Shop".into());
    let (web, db) = (home.server_with("web", group), home.server_with("db", group));
    let mut app = home.open(cx);
    app.connect(&web);
    app.click("group-0");
    assert!(app.sees(&row(&web)) && !app.sees(&row(&db)));
    // It is remembered.
    let file = std::fs::read_to_string(home.folder.file("settings.json")).unwrap();
    assert!(file.contains("Shop"), "{file}");
    app.command("w");
    assert!(!app.sees(&row(&web)));
    app.click("group-0");
    assert!(app.sees(&row(&web)) && app.sees(&row(&db)));
}

#[gpui::test]
fn a_narrow_window_shows_the_list_on_demand(cx: &mut TestAppContext) {
    let home = Home::new();
    let web = home.server("web");
    let mut app = home.open(cx);
    app.resize(1000., 700.);
    assert!(app.sees(&row(&web)), "without anything open it is what the window is for");
    app.connect(&web);
    assert!(!app.sees(&row(&web)));

    app.command("b");
    assert!(app.sees(&row(&web)));
    app.press("escape");
    assert!(!app.sees(&row(&web)));

    // The pointer at the edge brings it, and away from it the list goes again.
    app.cx.simulate_mouse_move(point(px(2.), px(300.)), None, Modifiers::none());
    assert!(app.sees(&row(&web)));
    app.cx.simulate_mouse_move(point(px(600.), px(300.)), None, Modifiers::none());
    assert!(!app.sees(&row(&web)));

    app.resize(1100., 700.);
    assert!(app.sees(&row(&web)));
    app.command("b");
    assert!(!app.sees(&row(&web)), "the user may hide it also with room for it");
}

/// GPUI draws the list from a cache unless it is told that something changed.
#[gpui::test]
fn the_list_follows_the_state_of_a_terminal(cx: &mut TestAppContext) {
    let home = Home::new();
    let line = Line::to(start(server(false)));
    let host = home.save("web", line.port);
    home.services.vault.set_password(&host.id, PASSWORD).unwrap();
    let mut app = home.open(cx);
    assert!(!app.list_shows(Status::Connected));
    app.connect(&host);
    assert!(app.list_shows(Status::Connected));
    // Also while something else is shown.
    app.act(Action::NewServer);
    line.cut();
    app.until("showed that it waits", |app| app.list_shows(Status::Waiting));
    assert!(!app.list_shows(Status::Connected));
    line.mend();
    app.until("showed that it is back", |app| app.list_shows(Status::Connected));
}

#[gpui::test]
fn the_list_counts_open_ports(cx: &mut TestAppContext) {
    let home = Home::new();
    let host = home.server_with("web", |host| {
        host.forwards = [5432, 6379].map(|port| Forward::parse(&port.to_string()).unwrap()).into();
    });
    let mut app = home.open(cx);
    app.act(Action::Tool(Tool::Ports));
    for (port, shown) in [(5432, "1 ports"), (6379, "2 ports")] {
        assert!(!app.sees(shown));
        app.click(&format!("switch-{}-localhost-{port}", host.id));
        assert!(app.sees(shown));
    }
}

#[gpui::test]
fn servers_added_elsewhere_appear_once_the_window_is_used(cx: &mut TestAppContext) {
    let home = Home::new();
    let mut app = home.open(cx);
    app.cx.deactivate_window();
    let web = home.server("web");
    assert!(!app.sees(&row(&web)));
    app.cx.update(|window, _| window.activate_window());
    app.until("showed it", |app| app.sees(&row(&web)));
    app.click(&row(&web));
    app.connected();
}

#[gpui::test]
fn the_row_of_a_server_leads_to_all_its_pages(cx: &mut TestAppContext) {
    let home = Home::new();
    let web = home.server("web");
    let mut app = home.open(cx);
    app.hover(&row(&web));
    app.click(&format!("Edit-{}", web.id));
    assert_eq!(app.shown(), "Form");
    app.press("escape");
    app.hover(&row(&web));
    for page in ServerPage::ALL {
        assert!(app.sees(&format!("{}-{}", page.name(), web.id)), "{page:?}");
    }
}

#[gpui::test]
fn the_list_ends_with_the_maker(cx: &mut TestAppContext) {
    let home = Home::new();
    let mut app = home.open(cx);
    let (maker, settings) =
        (app.bounds_of("koala42").unwrap(), app.bounds_of(Tool::Settings.name()).unwrap());
    assert!(maker.top() >= settings.bottom() && maker.bottom() <= px(800.));
}
