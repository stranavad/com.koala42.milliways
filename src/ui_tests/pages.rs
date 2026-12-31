//! What holds for all pages and actions, the search, and pages about no server.

use super::*;
use crate::actions::KEYS;
use crate::core::hosts::Snippet;
use crate::ui::theme;

/// As GPUI names them. `⇧⌘D` is `cmd-shift-d`, and `Ctrl+Shift+−` is `ctrl-shift--`.
fn keystroke(shown: &str) -> String {
    let key = shown.chars().last().unwrap();
    let held = shown.strip_suffix(key).unwrap();
    let held = held.replace("⇧⌘", "cmd-shift-").replace('⌘', "cmd-").replace('+', "-");
    let key = key.to_string().replace('−', "-").replace('+', "=");
    (held + &key).to_lowercase()
}

#[gpui::test]
fn every_tool_opens_and_escape_leaves_it(cx: &mut TestAppContext) {
    let home = Home::new();
    let web = home.server("web");
    let mut app = home.open(cx);
    app.connect(&web);
    for tool in Tool::ALL {
        app.act(Action::Tool(tool));
        assert_eq!(app.shown(), tool.name());
        // Chosen again it stays.
        app.click(tool.name());
        assert_eq!(app.shown(), tool.name());
        // In a page with a search, the first one leaves only the search.
        app.press("escape escape");
        assert_eq!(app.shown(), "web", "{tool:?} is still there");
    }
}

/// Everything that an action could change at once.
fn glance(app: &mut App) -> impl PartialEq + use<> {
    let focused = app.cx.update(|window, cx| window.focused(cx));
    let size = app.read(|_, cx| settings::get(cx).text_size);
    (app.shown(), app.open(), focused, size, app.sees("new"))
}

#[gpui::test]
fn the_keys_of_every_action_do_something(_: &mut TestAppContext) {
    let home = Home::new();
    let web = home.server("web");
    for (action, mac, other) in KEYS {
        let mut cx = TestAppContext::single();
        let mut app = home.open(&mut cx);
        app.connect(&web);
        let before = glance(&mut app);
        app.press(&keystroke(if cfg!(target_os = "macos") { mac } else { other }));
        assert!(glance(&mut app) != before, "{action:?} did nothing");
        cx.quit();
    }
}

#[gpui::test]
fn the_search_opens_servers_and_addresses(cx: &mut TestAppContext) {
    let home = Home::new();
    let (web, _) = (home.server("web"), home.server("web-old"));
    let mut app = home.open(cx);
    app.command("k");
    app.write("web");
    app.press("enter");
    assert_eq!(app.shown(), "web");
    app.command("w");

    // The first one is followed by its pages.
    app.command("k");
    app.write("web-o");
    app.press("enter");
    assert_eq!(app.shown(), "web-old");
    app.connected();

    app.command("k");
    app.write(&format!("me@127.0.0.1:{}", web.port.unwrap()));
    app.press("enter");
    app.until("asks for the password", |app| app.sees("Log in"));
    assert_eq!(app.open(), ["web-old".to_string(), format!("me@127.0.0.1:{}", web.port.unwrap())]);
}

#[gpui::test]
fn the_search_opens_beside_with_the_command_key(cx: &mut TestAppContext) {
    let home = Home::new();
    let (web, _) = (home.server("web"), home.server("db"));
    let mut app = home.open(cx);
    app.connect(&web);
    app.command("k");
    app.write("db");
    app.press(if cfg!(target_os = "macos") { "cmd-enter" } else { "ctrl-enter" });
    assert_eq!((app.open(), app.shown()), (vec_of(["web|db"]), "db".into()));
}

#[gpui::test]
fn arrows_choose_in_the_search(cx: &mut TestAppContext) {
    let home = Home::new();
    for name in ["a", "b", "c"] {
        home.save(name, 1);
    }
    let mut app = home.open(cx);
    app.command("k");
    app.press("down down down up enter");
    // With an empty search, servers come first.
    assert_eq!(app.shown(), "c");
}

fn snippet(home: &Home, name: &str, command: &str) -> Snippet {
    let snippet = Snippet { name: name.into(), command: command.into(), ..Snippet::default() };
    home.services.store.save_snippet(snippet).unwrap()
}

fn commands(home: &Home) -> Vec<String> {
    home.data().visible_snippets().into_iter().map(|s| s.command).collect()
}

#[gpui::test]
fn a_snippet_being_edited_is_kept_until_it_is_saved(cx: &mut TestAppContext) {
    let home = Home::new();
    snippet(&home, "a", "uptime");
    snippet(&home, "b", "df");
    let mut app = home.open(cx);
    app.act(Action::Tool(Tool::Snippets));
    app.click("Command");
    app.press("end");
    app.write(" -h");
    // Another snippet, another page, and back.
    app.click("snippet-1");
    app.act(Action::Tool(Tool::Settings));
    app.act(Action::Tool(Tool::Snippets));
    app.click("snippet-0");
    assert_eq!(commands(&home), ["uptime", "df"]);
    app.click("Save");
    assert_eq!(commands(&home), ["uptime -h", "df"]);
}

#[gpui::test]
fn a_new_snippet_needs_a_command(cx: &mut TestAppContext) {
    let home = Home::new();
    let mut app = home.open(cx);
    app.act(Action::Tool(Tool::Snippets));
    app.click("New snippet");
    app.write("nameless");
    app.click("Save");
    assert!(commands(&home).is_empty());
    app.click("Command");
    app.write("uptime");
    app.click("Save");
    assert_eq!(commands(&home), ["uptime"]);
}

#[gpui::test]
fn deleting_a_snippet_takes_more_than_enter(cx: &mut TestAppContext) {
    let home = Home::new();
    snippet(&home, "a", "uptime");
    let mut app = home.open(cx);
    app.act(Action::Tool(Tool::Snippets));
    app.click("Delete");
    app.press("enter");
    assert_eq!(commands(&home), ["uptime"]);
    app.press("escape");
    assert!(!app.sees("Delete snippet"));
    app.click("Delete");
    app.click("Delete snippet");
    assert!(commands(&home).is_empty());
}

#[gpui::test]
fn a_snippet_that_cannot_be_deleted_stays_and_that_is_said(cx: &mut TestAppContext) {
    let home = Home::new();
    snippet(&home, "a", "uptime");
    let mut app = home.open(cx);
    app.act(Action::Tool(Tool::Snippets));
    // Written by a later version, which this one must not touch.
    let file = home.folder.file("hosts.json");
    std::fs::write(&file, r#"{"version": 99}"#).unwrap();
    app.click("Delete");
    app.click("Delete snippet");
    assert!(app.sees("error") && app.sees("snippet-0"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), r#"{"version": 99}"#);
}

#[gpui::test]
fn settings_apply_at_once_and_are_kept(cx: &mut TestAppContext) {
    let home = Home::new();
    let web = home.server("web");
    let mut app = home.open(cx);
    app.connect(&web);
    app.act(Action::Tool(Tool::Settings));
    app.click("accent-2");
    app.click("keep");
    // The list goes only once something is shown for which it can make room.
    app.press("escape");
    assert!(!app.sees("new"));
    let (accent, keep) = app.read(|_, cx| {
        let settings = settings::get(cx);
        (settings.accent_color(), settings.keep_list)
    });
    assert_eq!((accent, keep), (theme::ACCENTS[2].1, false));

    // As after a restart.
    app.cx.update(|_, cx| {
        settings::init(home.services.store.dir(), cx);
        assert!(!settings::get(cx).keep_list);
    });
}

#[gpui::test]
fn servers_are_imported_from_the_ssh_config(cx: &mut TestAppContext) {
    let home = Home::new();
    std::fs::write(home.folder.file("ssh_config"), "Host shop\nHostName 10.0.0.5\nUser me\n")
        .unwrap();
    let mut app = home.open(cx);
    app.act(Action::Import);
    app.until("shows it in the list", |app| {
        app.read(|window, _| window.hosts.iter().any(|host| host.name == "shop"))
    });
    assert_eq!(home.data().hosts[0].addresses, ["10.0.0.5"]);
}
