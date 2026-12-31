//! Everything by name: servers, containers, snippets and actions, or a new address.

use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent,
    ScrollHandle, SharedString, Window, div, prelude::*, px,
};

use crate::actions::{Action, Do, Offer};
use crate::core::hosts::{Forward, Host};
use crate::core::ssh::Target;
use crate::module::ServerPage;
use crate::servers;
use crate::ui::icons::Icon;
use crate::ui::text_field::{Changed, Submitted, TextField};
use crate::ui::theme;
use crate::ui::widgets::{Mark, Shorten as _, clickable, detail, keys, list_heading, quiet_text};

pub enum SearchEvent {
    /// `beside` the current terminal, where that is possible.
    Chosen {
        what: Do,
        beside: bool,
    },
    Dismissed,
}

/// Everything there is to find.
#[derive(Default)]
pub struct Findable {
    pub hosts: Vec<Host>,
    /// Ids of servers with an open terminal.
    pub open: Vec<String>,
    /// Number of open ports by server.
    pub ports: Vec<(String, usize)>,
    /// Server key and name, name of the container, and its port.
    pub containers: Vec<(String, SharedString, String, Forward)>,
    /// Name and command.
    pub snippets: Vec<(String, String)>,
    pub actions: Vec<Offer>,
    /// There is a terminal to open something beside.
    pub has_terminal: bool,
}

#[derive(Clone, Debug)]
struct Found {
    group: &'static str,
    mark: Mark,
    label: String,
    about: String,
    /// What Enter does, shown while it is chosen.
    enter: SharedString,
    /// Its own keys, always shown.
    keys: &'static str,
    what: Do,
}

pub struct Search {
    focus: FocusHandle,
    field: Entity<TextField>,
    all: Findable,
    found: Vec<Found>,
    selected: usize,
    /// ⌘ was held with Enter, which does not reach the text field's event.
    beside: bool,
    scroll: ScrollHandle,
}

impl EventEmitter<SearchEvent> for Search {}

impl Focusable for Search {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.field.focus_handle(cx)
    }
}

impl Search {
    pub fn new(all: Findable, cx: &mut Context<Self>) -> Self {
        let field = cx.new(|cx| {
            TextField::new("Search servers and actions, or type an address", cx)
                .bare((15., 20.))
                .icon(Icon::Search)
                .height(52.)
        });
        cx.subscribe(&field, |this, _, _: &Submitted, cx| this.choose(this.selected, cx)).detach();
        cx.subscribe(&field, |this, field, _: &Changed, cx| {
            this.found = find(&this.all, field.read(cx).text());
            this.selected = 0;
            this.scroll.set_offset(gpui::Point::default());
            cx.notify();
        })
        .detach();
        let found = find(&all, "");
        Self {
            focus: cx.focus_handle(),
            field,
            all,
            found,
            selected: 0,
            beside: false,
            scroll: ScrollHandle::new(),
        }
    }

    fn choose(&mut self, i: usize, cx: &mut Context<Self>) {
        if let Some(found) = self.found.get(i) {
            let what = found.what.clone();
            cx.emit(SearchEvent::Chosen { what, beside: self.beside });
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() && event.keystroke.key != "tab" {
            return;
        }
        let last = self.found.len().saturating_sub(1);
        match event.keystroke.key.as_str() {
            "escape" => cx.emit(SearchEvent::Dismissed),
            "up" => self.selected = self.selected.saturating_sub(1),
            "down" => self.selected = (self.selected + 1).min(last),
            "pageup" => self.selected = self.selected.saturating_sub(8),
            "pagedown" => self.selected = (self.selected + 8).min(last),
            // There is nothing else to go to.
            "tab" => {}
            _ => return,
        }
        // Headings are items of the scrolled list too. The first row brings its heading along.
        let starts = |i: usize| i == 0 || self.found[i].group != self.found[i - 1].group;
        let headings =
            (0..=self.selected.min(last)).filter(|&i| !self.found.is_empty() && starts(i));
        let headings = headings.count();
        let item = self.selected + headings;
        self.scroll.scroll_to_item(if self.selected == 0 { 0 } else { item });
        cx.stop_propagation();
        cx.notify();
    }

    fn row(&self, i: usize, found: &Found, cx: &mut Context<Self>) -> AnyElement {
        let selected = i == self.selected;
        let Found { mark, label, about, enter, keys, .. } = found.clone();
        let right = if keys.is_empty() { enter } else { keys.into() };
        clickable(("found", i))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .h(px(38.))
            .px(px(10.))
            .rounded(px(7.))
            .when(selected, |d| d.bg(theme::selected()))
            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                if this.selected != i {
                    this.selected = i;
                    cx.notify();
                }
            }))
            .child(match mark {
                Mark::Icon(icon) => icon.draw(16., theme::text_soft()).into_any_element(),
                mark => mark.draw(22.),
            })
            .child(div().min_w_0().shorten().child(label))
            .child(detail(about).flex_1().min_w_0().truncate())
            .child(detail(right).flex_none().when(keys.is_empty() && !selected, |d| d.invisible()))
            .on_click(cx.listener(move |this, event: &gpui::ClickEvent, _, cx| {
                this.beside = event.modifiers().secondary(cx);
                this.choose(i, cx)
            }))
            .into_any_element()
    }
}

/// Puts together what matches, in the order in which it is shown.
fn find(all: &Findable, text: &str) -> Vec<Found> {
    let query = text.trim().to_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    let matches = |text: &str| {
        let text = text.to_lowercase();
        words.iter().all(|word| text.contains(word))
    };
    let mut found = Vec::new();
    let mut edits = Vec::new();
    let mut first = true;
    let pages = ServerPage::ALL.map(|page| page.name().to_lowercase() + " ").concat();
    // Names that start with the text come first, then the order of the list.
    let mut hosts: Vec<&Host> = all
        .hosts
        .iter()
        .filter(|host| {
            let name = format!("{} {pages}edit", host.name);
            servers::matches(host, &query) || matches(&name)
        })
        .collect();
    let starts = |host: &&Host| !host.name.to_lowercase().starts_with(&query);
    hosts.sort_by_key(|host| (starts(host), !matches(&host.name)));
    for host in hosts {
        let id = host.id.clone();
        let by_name = servers::matches(host, &query);
        if by_name {
            let is_open = all.open.contains(&id);
            found.push(Found {
                group: "Servers",
                mark: Mark::Tile(host.name.clone().into()),
                label: host.name.clone(),
                about: servers::describe(host, &all.hosts),
                enter: (if is_open { "Go to terminal ↵" } else { "Open terminal ↵" }).into(),
                keys: "",
                what: Do::Terminal(id.clone()),
            });
        }
        // For every server they would only make the list long, unless they are asked for.
        let wanted = !matches(&host.name) || first && !query.is_empty();
        for page in ServerPage::ALL {
            let name = page.name().to_lowercase();
            let label = format!("{} {name}", host.name);
            if matches(&label) && wanted {
                let open = all.ports.iter().find(|(key, _)| *key == id).map_or(0, |(_, n)| *n);
                let is_on = page == ServerPage::Ports && open > 0;
                found.push(Found {
                    group: "Servers",
                    mark: Mark::Icon(page.icon()),
                    label,
                    about: if is_on { format!("{open} open") } else { String::new() },
                    enter: format!("Open {name} ↵").into(),
                    keys: "",
                    what: Do::Page(page, id.clone()),
                });
            }
        }
        let edit = Offer::new(Action::Edit(id), &host.name);
        if matches(&edit.label) && wanted {
            edits.push(edit);
        }
        first = false;
    }
    // Without a search they would hide the actions.
    if !query.is_empty() {
        for (key, server, name, forward) in &all.containers {
            if matches(&format!("{name} {server}")) {
                found.push(Found {
                    group: "Containers",
                    mark: Mark::Icon(Icon::Server),
                    label: name.clone(),
                    about: format!("on {server}, port {}", forward.remote_port),
                    enter: "Open port ↵".into(),
                    keys: "",
                    what: Do::Container(key.clone(), forward.clone()),
                });
            }
        }
        for (name, command) in &all.snippets {
            if matches(&format!("{name} {command}")) {
                found.push(Found {
                    group: "Snippets",
                    mark: Mark::Icon(Icon::Snippets),
                    label: name.clone(),
                    about: command.split_whitespace().collect::<Vec<_>>().join(" "),
                    enter: (if all.has_terminal {
                        "Put at prompt ↵"
                    } else {
                        "Show snippets ↵"
                    })
                    .into(),
                    keys: "",
                    what: Do::Snippet(command.clone()),
                });
            }
        }
    }
    for Offer { action, icon, label } in all.actions.iter().chain(&edits) {
        if matches(label) {
            found.push(Found {
                group: "Actions",
                mark: Mark::Icon(*icon),
                label: label.clone(),
                about: String::new(),
                enter: "↵".into(),
                keys: action.keys(),
                what: Do::Action(action.clone()),
            });
        }
    }
    let address = text.trim();
    if !address.contains(char::is_whitespace)
        && !address.is_empty()
        && let Ok(target) = Target::parse(address)
    {
        found.push(Found {
            group: "New address",
            mark: Mark::Icon(Icon::ArrowRight),
            label: format!("Connect to “{address}”"),
            about: String::new(),
            enter: "Connect ↵".into(),
            keys: "",
            what: Do::Connect(target),
        });
    }
    found
}

impl Render for Search {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut rows: Vec<AnyElement> = Vec::new();
        for (i, found) in self.found.iter().enumerate() {
            if i == 0 || self.found[i - 1].group != found.group {
                rows.push(
                    list_heading(found.group)
                        .flex_none()
                        .px(px(10.))
                        .pt(px(10.))
                        .pb_1()
                        .into_any_element(),
                );
            }
            rows.push(self.row(i, found, cx));
        }
        let empty = rows.is_empty().then(|| {
            quiet_text("Nothing is called that. An address looks like user@host:port.")
                .px(px(10.))
                .py_3()
        });
        let room = f32::from(window.viewport_size().height) - 130. - 52. - 38. - 32.;
        let command = if cfg!(target_os = "macos") { "⌘↵" } else { "Ctrl+↵" };
        let hint = |key: &'static str, text: &'static str| {
            div().flex().items_center().gap(px(5.)).child(keys(key)).child(detail(text))
        };
        let has_terminal = self.all.has_terminal;
        div()
            .flex()
            .flex_none()
            .flex_col()
            .w(px(600.))
            .max_w_full()
            .rounded(px(12.))
            .bg(theme::raised())
            .shadow(theme::dialog_shadow())
            .occlude()
            .track_focus(&self.focus)
            // Before the text field, which handles Enter.
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                this.beside = event.keystroke.modifiers.secondary(cx);
            }))
            .on_key_down(cx.listener(Self::key_down))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_3()
                    .px(px(18.))
                    .border_b_1()
                    .border_color(theme::control_hover())
                    .child(self.field.clone())
                    .child(quiet_text("Esc").flex_none()),
            )
            .child(
                div()
                    .id("found")
                    .flex()
                    .flex_col()
                    .max_h(px(room.clamp(120., 480.)))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .px_2()
                    .pt_1()
                    .pb_2()
                    .children(empty)
                    .children(rows),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap(px(18.))
                    .px(px(18.))
                    .py(px(10.))
                    .border_t_1()
                    .border_color(theme::control_hover())
                    .child(hint("↑↓", "choose"))
                    .child(hint("↵", "open"))
                    .when(has_terminal, |d| d.child(hint(command, "open beside"))),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::Tool;

    fn sample() -> Findable {
        let host = |name: &str, address: &str| Host {
            id: name.into(),
            name: name.into(),
            addresses: vec![address.into()],
            ..Host::default()
        };
        let forward = Forward::parse("5432").unwrap();
        Findable {
            hosts: vec![host("db-1", "10.0.4.20"), host("old web", "a"), host("web-1", "b")],
            containers: vec![("web-1".into(), "web-1".into(), "shop-db".into(), forward)],
            snippets: vec![("Disk usage".into(), "du -h".into())],
            actions: vec![Offer::new(Action::Tool(Tool::Sync), "")],
            ..Findable::default()
        }
    }

    fn labels(query: &str) -> Vec<String> {
        find(&sample(), query).into_iter().map(|found| found.label).collect()
    }

    #[test]
    fn finds_by_words() {
        assert_eq!(labels(""), ["db-1", "old web", "web-1", "Sync with another computer"]);
        assert_eq!(
            labels("web"),
            [
                "web-1",
                "web-1 files",
                "web-1 ports",
                "old web",
                "shop-db",
                "Edit web-1",
                "Connect to “web”"
            ]
        );
        assert_eq!(labels("db-1 fi"), ["db-1 files"]);
        assert_eq!(labels("edit web"), ["Edit old web", "Edit web-1"]);
        assert_eq!(labels("10.0.4"), ["db-1", "Connect to “10.0.4”"]);
        assert_eq!(labels("disk us"), ["Disk usage"]);
        assert_eq!(labels("no such thing"), [""; 0]);
    }
}
