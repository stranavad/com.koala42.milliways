//! Opening, moving and closing what is open on servers.

use super::*;

/// The row in the list of something open on a server, counted from 0.
fn row(host: &Host, i: usize) -> String {
    format!("session-{}-{i}", host.id)
}

/// A place in the left or right part of the terminal that fills the window.
const LEFT: (f32, f32) = (420., 420.);
const RIGHT: (f32, f32) = (1100., 420.);

fn at((x, y): (f32, f32)) -> Point<Pixels> {
    point(px(x), px(y))
}

impl App<'_> {
    /// Splits what is shown and opens this server in the new half.
    fn split_with(&mut self, host: &Host) -> Entity<TerminalView> {
        let what = Do::Terminal(host.id.clone());
        self.with(|workspace, window, cx| workspace.perform(&what, true, window, cx));
        self.connected()
    }
}

#[gpui::test]
fn a_server_that_is_open_is_not_opened_again(cx: &mut TestAppContext) {
    let home = Home::new();
    let (web, db) = (home.server("web"), home.server("db"));
    let mut app = home.open(cx);
    let first = app.connect(&web);
    app.connect(&db);
    app.click(&format!("server-{}", web.id));
    assert!(app.terminal() == first);
    assert_eq!(app.open(), ["web", "db"]);

    // Unless it is asked for.
    app.command("t");
    assert!(app.terminal() != first);
    assert_eq!(app.open(), ["web", "db", "web"]);
}

#[gpui::test]
fn closing_shows_the_next_one_in_the_list(cx: &mut TestAppContext) {
    let home = Home::new();
    let hosts = ["a", "b", "c"].map(|name| home.server(name));
    let mut app = home.open(cx);
    // Opened in another order than they are listed.
    for i in [2, 0, 1] {
        app.connect(&hosts[i]);
    }
    app.command("w");
    assert_eq!(app.shown(), "c");
    app.command("w");
    assert_eq!(app.shown(), "a");
    app.command("w");
    assert_eq!((app.open(), app.shown()), (vec![], "Start".into()));
}

#[gpui::test]
fn closing_something_else_does_not_change_what_is_shown(cx: &mut TestAppContext) {
    let home = Home::new();
    let hosts = ["a", "b", "c"].map(|name| home.server(name));
    let mut app = home.open(cx);
    for host in &hosts {
        app.connect(host);
    }
    app.press("ctrl-shift-tab");
    let shown = app.terminal();
    for other in [&hosts[0], &hosts[2]] {
        app.click_middle(&row(other, 0));
        assert!(app.terminal() == shown);
    }
    assert_eq!(app.open(), ["b"]);
}

#[gpui::test]
fn leaving_a_page_goes_back_to_where_it_was_opened(cx: &mut TestAppContext) {
    let home = Home::new();
    let hosts = ["a", "b", "c"].map(|name| home.server(name));
    let mut app = home.open(cx);
    for host in &hosts {
        app.connect(host);
    }
    app.click(&row(&hosts[1], 0));
    app.act(Action::Tool(Tool::Settings));
    // What lies before it is gone meanwhile.
    app.click_middle(&row(&hosts[0], 0));
    assert_eq!(app.shown(), "Settings");
    app.press("escape");
    assert_eq!(app.shown(), "b");

    app.act(Action::Tool(Tool::Settings));
    app.click_middle(&row(&hosts[1], 0));
    app.press("escape");
    assert_eq!((app.open(), app.shown()), (vec_of(["c"]), "c".into()));
}

#[gpui::test]
fn a_closed_terminal_of_a_split_is_released(cx: &mut TestAppContext) {
    let home = Home::new();
    let (web, db) = (home.server("web"), home.server("db"));
    let mut app = home.open(cx);
    app.connect(&web);
    let closed = app.split_with(&db).downgrade();
    app.act(Action::Tool(Tool::Settings));
    app.click_middle(&row(&db, 0));
    assert_eq!(app.open(), ["web"]);
    app.until("disconnected", |app| app.cx.update(|_, _| closed.upgrade().is_none()));
    app.press("escape");
    assert_eq!(app.shown(), "web");
}

#[gpui::test]
fn a_server_opens_on_the_side_where_it_is_dropped(cx: &mut TestAppContext) {
    let home = Home::new();
    let (web, db) = (home.server("web"), home.server("db"));
    let mut app = home.open(cx);
    app.connect(&web);
    let from = app.middle_of(&format!("server-{}", db.id));
    app.drag(from, at(LEFT));
    assert_eq!((app.open(), app.shown()), (vec_of(["db|web"]), "db".into()));
    app.connected();

    let from = app.middle_of(&format!("server-{}", db.id));
    app.drag(from, at(RIGHT));
    assert_eq!(app.open(), ["db|web|db"]);
}

#[gpui::test]
fn the_last_terminal_of_a_split_can_be_dragged_into_another(cx: &mut TestAppContext) {
    let home = Home::new();
    let [a, b, c] = ["a", "b", "c"].map(|name| home.server(name));
    let mut app = home.open(cx);
    let first = app.connect(&a);
    app.split_with(&b);
    app.connect(&c);
    assert_eq!(app.open(), ["a|b", "c"]);

    let from = app.middle_of(&row(&b, 0));
    app.drag(from, at(RIGHT));
    assert_eq!((app.open(), app.shown()), (vec_of(["a", "c|b"]), "b".into()));
    let from = app.middle_of(&row(&a, 0));
    app.drag(from, at(LEFT));
    assert_eq!((app.open(), app.shown()), (vec_of(["a|c|b"]), "a".into()));
    assert!(app.terminal() == first && app.status(&first) == Status::Connected);

    // Nothing is left of the place it had alone.
    for left in [vec!["c|b"], vec!["b"], vec![]] {
        app.command("w");
        assert_eq!(app.open(), left);
        if let Some(next) = left.first() {
            let next = next.split('|').next().unwrap();
            assert_eq!(app.shown(), next);
        }
    }
    assert_eq!(app.shown(), "Start");
}

#[gpui::test]
fn a_terminal_dropped_on_the_list_gets_a_place_of_its_own(cx: &mut TestAppContext) {
    let home = Home::new();
    let (web, db) = (home.server("web"), home.server("db"));
    let mut app = home.open(cx);
    let first = app.connect(&web);
    let second = app.split_with(&db);
    let from = app.middle_of(&row(&db, 0));
    app.drag(from, at((130., 480.)));
    assert_eq!((app.open(), app.shown()), (vec_of(["web", "db"]), "db".into()));
    // Moving disconnects nothing.
    assert!([first, second].iter().all(|t| app.status(t) == Status::Connected));
}

#[gpui::test]
fn splitting_offers_this_server_and_the_others(cx: &mut TestAppContext) {
    let home = Home::new();
    let (web, _) = (home.server("web"), home.server("db"));
    let mut app = home.open(cx);
    app.connect(&web);
    app.command("d");
    app.press("enter");
    assert_eq!(app.open(), ["web|web"]);
    app.connected();
    app.command("d");
    app.write("db");
    app.press("enter");
    assert_eq!((app.open(), app.shown()), (vec_of(["web|web|db"]), "db".into()));
}

#[gpui::test]
fn keys_go_through_everything_that_is_open(cx: &mut TestAppContext) {
    let home = Home::new();
    let hosts = ["a", "b", "c"].map(|name| home.server(name));
    let mut app = home.open(cx);
    app.connect(&hosts[0]);
    app.split_with(&hosts[2]);
    app.connect(&hosts[1]);
    let mut seen = Vec::new();
    for _ in 0..4 {
        app.press("ctrl-tab");
        seen.push(app.shown());
    }
    // In the order of the list, also into splits.
    assert_eq!(seen, ["c", "a", "b", "c"]);
    app.press("ctrl-shift-tab");
    assert_eq!(app.shown(), "b");
    if cfg!(target_os = "macos") {
        app.press("cmd-1");
        assert_eq!(app.shown(), "a");
        app.press("cmd-9");
        assert_eq!(app.shown(), "a");
    }
    app.act(Action::Tool(Tool::Settings));
    app.press("ctrl-tab");
    assert_eq!(app.shown(), "a");
}

#[gpui::test]
fn the_window_closes_at_once_if_nothing_would_be_lost(cx: &mut TestAppContext) {
    let home = Home::new();
    let web = home.server("web");
    let mut app = home.open(cx);
    app.connect(&web);
    assert!(app.cx.simulate_close());
}
