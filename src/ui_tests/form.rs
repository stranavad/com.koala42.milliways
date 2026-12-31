//! The page to add and change a server.

use super::*;

impl App<'_> {
    fn edit(&mut self, host: &Host) {
        // High enough for the whole page.
        self.resize(1240., 1400.);
        self.act(Action::Edit(host.id.clone()));
    }
}

fn names(home: &Home) -> Vec<String> {
    home.data().visible_hosts().into_iter().map(|host| host.name).collect()
}

#[gpui::test]
fn an_address_is_all_that_a_new_server_needs(cx: &mut TestAppContext) {
    let home = Home::new();
    let mut app = home.open(cx);
    app.command("n");
    app.write("root@web.example.com:2222");
    app.press("enter");
    let host = &home.data().hosts[0];
    assert_eq!((&host.name[..], &host.addresses[0][..]), ("web.example.com", "web.example.com"));
    assert_eq!((host.user.as_deref(), host.port), (Some("root"), Some(2222)));
    assert!(app.shown() == "Start" && app.sees(&format!("server-{}", host.id)));
}

#[gpui::test]
fn what_is_wrong_keeps_the_page_open(cx: &mut TestAppContext) {
    let home = Home::new();
    let mut app = home.open(cx);
    app.command("n");
    for wrong in ["", "two words", "host:notaport"] {
        app.write(wrong);
        app.click("Save");
        assert_eq!((app.shown(), names(&home)), ("Form".into(), vec![]), "{wrong:?}");
        app.press("home shift-end backspace");
    }
}

#[gpui::test]
fn an_unsaved_server_is_kept_while_something_else_is_looked_at(cx: &mut TestAppContext) {
    let home = Home::new();
    let mut app = home.open(cx);
    app.command("n");
    app.write("half");
    app.press("escape");
    assert_eq!((app.shown(), names(&home)), ("Start".into(), vec![]));
    app.command("n");
    app.write("-typed");
    app.press("enter");
    assert_eq!(names(&home), ["half-typed"]);

    app.command("n");
    app.write("given-up");
    app.click("Cancel");
    app.command("n");
    app.press("enter");
    assert_eq!((app.shown(), names(&home).len()), ("Form".into(), 1), "it was still there");
}

#[gpui::test]
fn a_new_server_starts_blank_beside_one_that_is_being_added(cx: &mut TestAppContext) {
    let home = Home::new();
    let port = start(server(false));
    let mut app = home.open(cx);
    app.connect_to(port);
    let key = app.read(|w, cx| w.current(cx).unwrap().key);
    app.hover(&format!("server-{key}"));
    app.click(&format!("add-{key}"));
    app.write("0");
    app.command("n");
    app.press("enter");
    // Without an address there is nothing to save.
    assert_eq!((app.shown(), names(&home)), ("Form".into(), vec![]));

    app.press("escape");
    app.hover(&format!("server-{key}"));
    app.click(&format!("add-{key}"));
    app.press("enter");
    assert_eq!(home.data().hosts[0].addresses, ["127.0.0.10"]);
}

#[gpui::test]
fn servers_cannot_lead_through_each_other(cx: &mut TestAppContext) {
    let home = Home::new();
    let first = home.save("first", 1);
    home.save_with("second", 2, |host| host.jump = Some(first.id.clone()));
    let mut app = home.open(cx);
    app.edit(&first);
    app.click("Password");
    // To the choice of a server to go through, where the only other one is below "none".
    app.press("tab down down enter");
    app.click("Save");
    assert_eq!(app.shown(), "Form");
    assert_eq!(home.data().hosts.iter().find(|h| h.id == first.id).unwrap().jump, None);
}

#[gpui::test]
fn servers_with_the_same_name_are_told_apart(cx: &mut TestAppContext) {
    let home = Home::new();
    let twins = [home.save("twin", 1), home.save("twin", 2)];
    let second = home.data().visible_hosts()[1].clone();
    assert!(twins.contains(&second));
    let web = home.save("web", 3);
    let through = || home.data().hosts.iter().find(|h| h.id == web.id).unwrap().jump.clone();
    let mut app = home.open(cx);
    app.edit(&web);
    app.click("Password");
    app.press("tab down down down enter");
    app.click("Save");
    assert_eq!(through().as_ref(), Some(&second.id));

    // Opened again, the choice starts at the one that is set.
    app.edit(&web);
    app.click("Password");
    app.press("tab down enter");
    app.click("Save");
    assert_eq!(through().as_ref(), Some(&second.id));
}

#[gpui::test]
fn a_device_that_was_added_is_kept_like_typed_text(cx: &mut TestAppContext) {
    let tailscale = crate::core::tailscale::tests::Fake::new("devices", "", true);
    let setup = Setup { tailscale: Some(Cli(tailscale.cli())), ..Setup::default() };
    let home = Home::with(setup);
    let web = home.save("web", 1);
    let mut app = home.open(cx);
    app.edit(&web);
    let first = app.middle_of("Remove this address");
    app.click("Choose from Tailscale");
    app.write("two");
    app.until("added a row", |app| {
        // Does nothing before the devices are known.
        app.press("enter");
        app.middle_of("Remove this address").y > first.y
    });
    app.press("escape");
    assert_eq!(app.shown(), "Start");
    app.edit(&web);
    app.click("Save");
    assert_eq!(home.data().hosts[0].addresses, ["127.0.0.1", "two.example.ts.net"]);
}

#[gpui::test]
fn deleting_takes_more_than_enter(cx: &mut TestAppContext) {
    let home = Home::new();
    let host = home.server("web");
    let mut app = home.open(cx);
    app.edit(&host);
    app.click("Delete server");
    app.press("enter");
    assert_eq!(names(&home), ["web"]);
    app.press("escape");
    assert_eq!((app.shown(), names(&home)), ("Form".into(), vec_of(["web"])));

    app.click("Delete server");
    app.click("Delete server");
    assert_eq!((app.shown(), names(&home)), ("Start".into(), vec![]));
    app.until("forgot the password", |_| home.password(&host.id).is_none());
}

#[gpui::test]
fn a_typed_password_goes_to_the_keychain_only(cx: &mut TestAppContext) {
    let home = Home::new();
    let mut app = home.open(cx);
    app.command("n");
    app.resize(1240., 1400.);
    app.write("web");
    app.click("Password");
    app.write("typed");
    app.press("enter");
    let id = home.data().hosts[0].id.clone();
    app.until("saved it", |_| home.password(&id).as_deref() == Some("typed"));
    let file = std::fs::read_to_string(home.folder.file("hosts.json")).unwrap();
    assert!(!file.contains("typed"), "{file}");
}

#[gpui::test]
fn a_password_just_saved_can_be_forgotten(cx: &mut TestAppContext) {
    let home = Home::new();
    let host = home.save("web", 1);
    let mut app = home.open(cx);
    app.edit(&host);
    app.click("Password");
    app.write("typed");
    app.press("enter");
    app.until("saved it", |_| home.data().hosts[0].password_updated_at.is_some());
    app.edit(&host);
    app.until("offers to forget it", |app| app.sees("Forget the saved password"));
}

#[gpui::test]
fn a_saved_password_is_forgotten_with_saving(cx: &mut TestAppContext) {
    let home = Home::new();
    let host = home.server("web");
    let mut app = home.open(cx);
    app.edit(&host);
    app.click("Forget the saved password");
    assert!(home.password(&host.id).is_some());
    app.click("Save");
    app.until("forgot it", |_| home.password(&host.id).is_none());
}

#[gpui::test]
fn a_locked_keychain_is_reported_after_the_page_is_gone(cx: &mut TestAppContext) {
    let home = Home::with(Setup { without_keychain: true, ..Setup::default() });
    let mut app = home.open(cx);
    app.command("n");
    app.resize(1240., 1400.);
    app.write("web");
    app.click("Password");
    app.write("typed");
    app.press("enter");
    assert_eq!((app.shown(), names(&home)), ("Start".into(), vec_of(["web"])));
    app.until("says so", |app| app.sees("Dismiss"));
    app.click("Dismiss");
    assert!(!app.sees("Dismiss"));
}

#[gpui::test]
fn a_group_is_chosen_or_made_while_typing(cx: &mut TestAppContext) {
    let home = Home::new();
    home.save_with("db", 1, |host| host.group = Some("Production".into()));
    home.save_with("nas", 2, |host| host.group = Some("Home".into()));
    let web = home.save("web", 3);
    let group = || home.data().hosts.iter().find(|h| h.id == web.id).unwrap().group.clone();
    let mut app = home.open(cx);

    app.edit(&web);
    app.click("Group");
    assert!(app.sees("offer-Home") && app.sees("offer-Production"));
    app.click("offer-Production");
    assert!(!app.sees("offer-Production"), "the list stays open");
    app.click("Save");
    assert_eq!(group().as_deref(), Some("Production"));

    // The others are offered beside the one that is set. By keyboard, below "none".
    app.edit(&web);
    app.click("Group");
    app.press("down down enter");
    assert_eq!(app.shown(), "Form");
    app.press("enter");
    assert_eq!(group().as_deref(), Some("Home"));

    app.edit(&web);
    app.click("Group");
    app.press("home shift-end backspace");
    app.write("Lab");
    assert!(app.sees("offer-New group “Lab”") && !app.sees("offer-Home"));
    app.click("offer-New group “Lab”");
    app.click("Save");
    assert_eq!(group().as_deref(), Some("Lab"));

    // What is typed counts without the list, also if a known name contains it.
    app.edit(&web);
    app.click("Group");
    app.press("home shift-end backspace");
    app.write("Pro");
    app.press("enter");
    assert_eq!(group().as_deref(), Some("Pro"));

    app.edit(&web);
    app.click("Group");
    app.click("offer-Without a group");
    app.click("Save");
    assert_eq!(group(), None);
}

#[gpui::test]
fn escape_and_leaving_the_field_close_the_list_of_groups(cx: &mut TestAppContext) {
    let home = Home::new();
    let web = home.save_with("web", 1, |host| host.group = Some("Home".into()));
    let mut app = home.open(cx);
    app.edit(&web);
    app.click("Group");
    app.press("escape");
    assert!(app.shown() == "Form" && !app.sees("offer-Home"));
    app.press("down");
    assert!(app.sees("offer-Home"));
    app.press("tab");
    assert!(!app.sees("offer-Home"));
    app.press("escape");
    assert_eq!(app.shown(), "Start");
}

#[gpui::test]
fn the_form_is_in_the_middle_and_fits(cx: &mut TestAppContext) {
    let home = Home::new();
    let mut app = home.open(cx);
    app.command("n");
    for (width, height) in [(2400., 1400.), (1240., 800.), (900., 600.)] {
        app.resize(width, height);
        let form = app.bounds_of("form-box").unwrap();
        // The page is between the list and the edges of the window.
        // In a narrow window the list is hidden.
        let left = px(if width < 1100. { 8. } else { crate::workspace::sidebar::WIDTH });
        let (before, after) = (form.left() - left, px(width) - form.right());
        assert!((before - after).abs() < px(9.), "{width}: {before} {after}");
        assert!((form.top() - (px(height) - form.bottom())).abs() < px(2.), "{height}: {form:?}");
        assert!(form.top() > px(8.) && app.sees("Save"), "{height}: {form:?}");
    }
}

#[gpui::test]
fn many_groups_do_not_cover_the_field(cx: &mut TestAppContext) {
    let home = Home::new();
    for i in 0..12 {
        home.save_with(&format!("s{i}"), 1, |host| host.group = Some(format!("Group {i:02}")));
    }
    let mut app = home.open(cx);
    app.command("n");
    app.resize(900., 600.);
    app.click("Group");
    let (field, first) = (app.bounds_of("Group").unwrap(), app.bounds_of("offer-Group 00"));
    let first = first.unwrap();
    assert!(first.top() >= field.bottom() || first.bottom() <= field.top() + px(24.));
    // The pointer only passes over a row; Enter then saves instead of taking it.
    app.hover("offer-Group 00");
    app.hover("Save");
    app.press("enter");
    assert!(app.shown() == "Form" && app.sees("Save"));
    app.click("Group");
    app.press("up enter");
    app.press("home shift-end backspace");
    app.write("Group 1");
    assert!(app.sees("offer-Group 10") && !app.sees("offer-Group 00"));
}
