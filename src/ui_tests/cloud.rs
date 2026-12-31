//! Machines of Google Cloud, with a program that stands in for `gcloud`.

use super::*;

/// One project with one running machine, whose SSH server is at this port.
fn fake_gcloud(home: &Home, port: u16) {
    use std::os::unix::fs::PermissionsExt as _;
    let machine = r#"{"name":"web-1","zone":"here","status":"RUNNING","networkInterfaces":[]}"#;
    let script = format!(
        r#"#!/usr/bin/env bash
case "$*" in
"projects list"*) echo '[{{"projectId":"shop","name":"Shop","lifecycleState":"ACTIVE"}}]' ;;
*"instances list"*) echo '[{machine}]' ;;
*"instances describe"*) echo '{{"id":"42","status":"RUNNING"}}' ;;
*"project-info describe"*) echo '{{}}' ;;
*start-iap-tunnel*) exec 3<>/dev/tcp/127.0.0.1/{port}; cat <&3 & cat >&3; kill $! ;;
*) exit 1 ;;
esac
"#
    );
    let file = home.folder.file("gcloud");
    // Linux runs no file that is open for writing, also if only a parallel test inherited it.
    std::fs::write(home.folder.file("source"), script).unwrap();
    let source = home.folder.file("source");
    let copied = std::process::Command::new("cp").args([&source, &file]).status();
    assert!(copied.unwrap().success());
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700)).unwrap();
}

/// The page with the machines of the project.
fn machines<'a>(home: &Home, cx: &'a mut TestAppContext) -> App<'a> {
    fake_gcloud(home, start(server(false)));
    let mut app = home.open(cx);
    app.act(Action::Tool(Tool::Cloud));
    app.until("listed the projects", |app| app.sees("project-0"));
    app.press("down");
    app.until("listed the machines", |app| app.sees("Terminal"));
    app
}

#[gpui::test]
fn a_machine_opens_as_terminal_and_can_be_added(cx: &mut TestAppContext) {
    let home = Home::new();
    let mut app = machines(&home, cx);
    app.click("Add to list");
    assert_eq!(home.data().hosts[0].addresses, ["iap://shop/here/web-1"]);
    assert!(!app.sees("Add to list"));
    app.click("Terminal");
    assert_eq!(app.shown(), "web-1");
    app.until("asks", |app| app.asks());
    if app.sees("Trust and connect") {
        app.click("Trust and connect");
    }
    app.until("asks for the password", |app| app.sees("Log in"));
    app.write(PASSWORD);
    app.press("enter");
    app.connected();
}

#[gpui::test]
fn the_pages_of_a_machine_are_opened_once(cx: &mut TestAppContext) {
    let home = Home::new();
    let mut app = machines(&home, cx);
    for page in ServerPage::ALL {
        for _ in 0..2 {
            app.act(Action::Tool(Tool::Cloud));
            app.click(page.name());
            assert_eq!(app.shown(), format!("web-1 {}", page.name()));
        }
    }
    assert_eq!(app.open().len(), ServerPage::ALL.len());
}
