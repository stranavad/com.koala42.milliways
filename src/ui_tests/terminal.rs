//! One terminal: typing, selecting, and a connection that is lost.

use super::*;

/// A terminal on a server that sends back whatever it gets.
fn echoing<'a>(home: &Home, cx: &'a mut TestAppContext) -> (App<'a>, Entity<TerminalView>) {
    let host = home.server("web");
    let mut app = home.open(cx);
    let terminal = app.connect(&host);
    (app, terminal)
}

impl App<'_> {
    #[track_caller]
    fn until_text(&mut self, text: &str) {
        let terminal = self.terminal();
        self.until(&format!("showed {text:?}"), |app| app.text(&terminal).contains(text));
    }

    fn copied(&self) -> Option<String> {
        self.cx.read_from_clipboard().and_then(|item| item.text())
    }

    fn clip(&self, text: &str) {
        self.cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.into()));
    }
}

#[gpui::test]
fn typing_reaches_the_server_and_returns(cx: &mut TestAppContext) {
    let home = Home::new();
    let (mut app, terminal) = echoing(&home, cx);
    app.write("echo žluť");
    app.until_text("echo žluť");
    // Keys that belong to the app do not reach it.
    app.command("k");
    app.write("hidden");
    app.press("escape");
    app.write("!");
    app.until_text("žluť!");
    assert!(!app.text(&terminal).contains("hidden"));
}

#[gpui::test]
fn pasting_sends_all_lines(cx: &mut TestAppContext) {
    let home = Home::new();
    let (mut app, _) = echoing(&home, cx);
    app.clip("one two\nthree");
    app.command("v");
    // What comes back between them only returns to the start, so the second covers the first.
    app.until_text("threewo");
}

#[gpui::test]
fn dragging_selects_text_to_copy(cx: &mut TestAppContext) {
    let home = Home::new();
    let (mut app, _) = echoing(&home, cx);
    app.write("hello world");
    app.until_text("hello world");
    app.clip("before");
    app.command("c");
    assert_eq!(app.copied().as_deref(), Some("before"), "nothing was selected");

    let edge = px(1.);
    let (first, last) = (app.cell_before_cursor(11), app.cell_before_cursor(7));
    let from = point(first.left() + edge, first.center().y);
    let to = point(last.right() - edge, last.center().y);
    app.drag(from, to);
    app.command("c");
    assert_eq!(app.copied().as_deref(), Some("hello"));

    let in_second_word = app.cell_before_cursor(2).center();
    app.double_click(in_second_word);
    app.command("c");
    assert_eq!(app.copied().as_deref(), Some("world"));

    // Typing ends the selection.
    app.write("!");
    app.clip("before");
    app.command("c");
    assert_eq!(app.copied().as_deref(), Some("before"));
}

#[gpui::test]
fn the_mouse_belongs_to_programs_that_ask_for_it(cx: &mut TestAppContext) {
    let home = Home::new();
    let (mut app, _) = echoing(&home, cx);
    app.write("x");
    app.until_text("x");
    let cell = app.cell_before_cursor(1).center();
    // Sent back, this turns on reports of clicks. What follows is seen without its first part.
    app.press("escape");
    app.write("[?1000h");
    app.press("escape");
    app.write("[?1006h");
    app.write("ready");
    app.until_text("ready");
    app.cx.simulate_click(cell, Modifiers::none());
    // The report comes back as an unknown sequence, which shows nothing; the selection does.
    app.double_click(cell);
    app.clip("before");
    app.command("c");
    assert_eq!(app.copied().as_deref(), Some("before"));

    app.cx.simulate_mouse_down(cell, MouseButton::Left, Modifiers::shift());
    let to = app.cell_before_cursor(0).center();
    app.cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::shift());
    app.cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::shift());
    app.command("c");
    assert_eq!(app.copied().as_deref(), Some("xready"));
}

#[gpui::test]
fn text_of_an_input_method_is_sent_once_it_is_complete(cx: &mut TestAppContext) {
    let home = Home::new();
    let (mut app, terminal) = echoing(&home, cx);
    let compose = |app: &mut App, text: &str| {
        app.cx.update(|window, cx| {
            terminal.update(cx, |t, cx| {
                t.replace_and_mark_text_in_range(None, text, None, window, cx);
                assert!(t.marked_text_range(window, cx).is_some());
            })
        })
    };
    compose(&mut app, "´");
    app.cx.update(|window, cx| {
        terminal.update(cx, |t, cx| t.replace_text_in_range(None, "é", window, cx))
    });
    app.write("tude");
    app.until_text("étude");
    assert!(!app.text(&terminal).contains('´'));
}

#[gpui::test]
fn a_snippet_is_put_at_the_prompt_and_does_not_run(cx: &mut TestAppContext) {
    let home = Home::new();
    let snippet = crate::core::hosts::Snippet {
        name: "Disk usage".into(),
        command: "df -h".into(),
        ..Default::default()
    };
    home.services.store.save_snippet(snippet).unwrap();
    let (mut app, terminal) = echoing(&home, cx);
    app.command("p");
    app.write("disk");
    app.press("enter");
    app.until_text("df -h");
    app.write("|");
    app.until_text("df -h|");
    assert!(!app.text(&terminal).contains("disk"));
}

/// A terminal whose connection can be cut, with some text in it.
fn on_a_line<'a>(home: &Home, cx: &'a mut TestAppContext) -> (App<'a>, Line) {
    let line = Line::to(start(server(false)));
    let host = home.save("web", line.port);
    home.services.vault.set_password(&host.id, PASSWORD).unwrap();
    let mut app = home.open(cx);
    app.connect(&host);
    app.write("before");
    app.until_text("before");
    (app, line)
}

#[gpui::test]
fn enter_connects_again_without_waiting(cx: &mut TestAppContext) {
    let home = Home::new();
    let (mut app, line) = on_a_line(&home, cx);
    line.cut();
    // After four failures it waits for 5 s.
    let enough = line.attempts() + 5;
    app.until("tried again", |app| {
        app.press("enter");
        line.attempts() >= enough
    });
    line.mend();
    let mended = Instant::now();
    let terminal = app.terminal();
    app.until("connected", |app| {
        if app.sees("Try now ↵") {
            app.press("enter");
        }
        app.status(&terminal) == Status::Connected
    });
    assert!(mended.elapsed() < Duration::from_secs(4), "{:?}", mended.elapsed());
    app.write("after");
    app.until_text("after");
    assert!(app.text(&terminal).contains("before"));
}

#[gpui::test]
fn escape_stops_connecting_and_keeps_the_text(cx: &mut TestAppContext) {
    let home = Home::new();
    let (mut app, line) = on_a_line(&home, cx);
    let terminal = app.terminal();
    line.cut();
    app.until("noticed", |app| app.sees("Stop trying"));
    app.press("escape");
    app.until("stopped", |app| app.status(&terminal) == Status::Closed);
    assert!(app.text(&terminal).contains("before"));
    assert_eq!(app.open(), ["web"]);

    line.mend();
    app.press("enter");
    app.connected();
}

#[gpui::test]
fn text_size_changes_with_keys_and_is_kept(cx: &mut TestAppContext) {
    let home = Home::new();
    let (mut app, _) = echoing(&home, cx);
    let size = |app: &App| app.read(|_, cx| settings::get(cx).text_size);
    let normal = size(&app);
    app.command("=");
    app.command("=");
    assert_eq!(size(&app), normal + 2.);
    let file = std::fs::read_to_string(home.folder.file("settings.json")).unwrap();
    assert!(file.contains(&format!("\"text_size\": {:.1}", normal + 2.)), "{file}");
    app.command("-");
    assert_eq!(size(&app), normal + 1.);
    app.command("0");
    assert_eq!(size(&app), normal);
}
