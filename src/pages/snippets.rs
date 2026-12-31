//! Page for saved commands. They are put at the prompt from the menu above a terminal.

use gpui::{
    AnyElement, App, Context, Div, Entity, FocusHandle, Focusable, FontWeight, KeyDownEvent,
    ScrollHandle, SharedString, Window, div, prelude::*, px,
};

use crate::core::hosts::{HostStore, Snippet};
use crate::module::{PageView, Room, ToolView};
use crate::ui::icons::Icon;
use crate::ui::menu::{choice_row, step};
use crate::ui::text_field::{Changed, Submitted, TextField};
use crate::ui::theme;
use crate::ui::widgets::{
    GAP, MARGIN, MONO, button, confirm_delete, detail, empty_message, error_text, labeled,
    main_button, page_body, page_header, panel, quiet, quiet_text, side_panel,
};
use crate::ui::words;

/// A snippet being edited. What is not saved stays while others are looked at.
struct Draft {
    /// As saved; a new one has no id.
    snippet: Snippet,
    name: Entity<TextField>,
    command: Entity<TextField>,
}

impl Draft {
    fn is_changed(&self, cx: &App) -> bool {
        self.name.read(cx).text() != self.snippet.name
            || self.command.read(cx).text() != self.snippet.command
    }
}

pub struct SnippetsPage {
    /// Keeps keys working after a click beside the fields.
    focus: FocusHandle,
    dialog_focus: FocusHandle,
    store: HostStore,
    snippets: Vec<Snippet>,
    search: Entity<TextField>,
    drafts: Vec<Draft>,
    /// Id of the chosen snippet; empty for a new one.
    chosen: Option<String>,
    deleting: bool,
    error: Option<SharedString>,
    scroll: ScrollHandle,
    /// The window's buttons lie over the first panel.
    lead: bool,
}

impl Focusable for SnippetsPage {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if self.deleting { self.dialog_focus.clone() } else { self.search.focus_handle(cx) }
    }
}

impl SnippetsPage {
    pub fn new(store: HostStore, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| TextField::new("Search", cx));
        cx.subscribe(&search, |_, _, _: &Changed, cx| cx.notify()).detach();
        cx.subscribe_in(&search, window, |this, _, _: &Submitted, window, cx| {
            if let Some(draft) = this.draft() {
                draft.command.focus_handle(cx).focus(window, cx);
            }
        })
        .detach();
        Self {
            focus: cx.focus_handle(),
            dialog_focus: cx.focus_handle(),
            store,
            snippets: vec![],
            search,
            drafts: vec![],
            chosen: None,
            deleting: false,
            error: None,
            scroll: ScrollHandle::new(),
            lead: false,
        }
    }

    /// Call when the page is shown.
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.deleting = false;
        // Sync may have changed what is not being edited.
        let unchanged: Vec<String> = self
            .drafts
            .iter()
            .filter(|d| !d.is_changed(cx))
            .map(|d| d.snippet.id.clone())
            .collect();
        self.drafts.retain(|d| !unchanged.contains(&d.snippet.id));
        let error = self.reload();
        let exists = |id: &String| id.is_empty() || self.snippets.iter().any(|s| s.id == *id);
        let chosen = self.chosen.clone().filter(exists);
        let chosen = chosen.or_else(|| self.snippets.first().map(|s| s.id.clone()));
        self.chosen = None;
        if let Some(id) = chosen {
            self.choose(&id, window, cx);
        }
        self.error = error;
        cx.notify();
    }

    /// Returns what went wrong. Then the snippets stay as they were.
    fn reload(&mut self) -> Option<SharedString> {
        match self.store.load() {
            Ok(data) => self.snippets = data.visible_snippets(),
            Err(e) => return Some(words::error(&e)),
        }
        None
    }

    fn filtered(&self, cx: &App) -> Vec<Snippet> {
        let query = self.search.read(cx).text().trim().to_lowercase();
        let matches = |s: &&Snippet| {
            s.name.to_lowercase().contains(&query) || s.command.to_lowercase().contains(&query)
        };
        self.snippets.iter().filter(matches).cloned().collect()
    }

    fn draft(&self) -> Option<&Draft> {
        let id = self.chosen.as_ref()?;
        self.drafts.iter().find(|draft| draft.snippet.id == *id)
    }

    fn choose(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.chosen = Some(id.into());
        self.error = None;
        if self.draft().is_none() {
            let saved = self.snippets.iter().find(|s| s.id == id);
            let snippet = saved.cloned().unwrap_or_default();
            let (name, command) = (snippet.name.clone(), snippet.command.clone());
            let name = cx.new(|cx| TextField::with_text("The same as the command", name, cx));
            let command = cx.new(|cx| {
                TextField::with_text("journalctl -fu nginx", command, cx).several_lines(150.).mono()
            });
            for field in [&name, &command] {
                cx.subscribe_in(field, window, |this, _, _: &Submitted, window, cx| {
                    this.save(window, cx)
                })
                .detach();
                cx.subscribe(field, |this, _, _: &Changed, cx| {
                    this.error = None;
                    cx.notify();
                })
                .detach();
            }
            self.drafts.push(Draft { snippet, name, command });
        }
        cx.notify();
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.choose("", window, cx);
        if let Some(draft) = self.draft() {
            draft.name.focus_handle(cx).focus(window, cx);
        }
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.draft() else { return };
        let command = draft.command.read(cx).text().trim().to_string();
        if command.is_empty() {
            self.error = Some("Type a command.".into());
            return cx.notify();
        }
        let name = draft.name.read(cx).text().trim().to_string();
        let first_line = command.lines().next().unwrap_or_default();
        let name = if name.is_empty() { first_line.to_string() } else { name };
        let id = draft.snippet.id.clone();
        match self.store.save_snippet(Snippet { name, command, ..draft.snippet.clone() }) {
            Ok(saved) => {
                self.drafts.retain(|draft| draft.snippet.id != id);
                let error = self.reload();
                self.choose(&saved.id, window, cx);
                self.error = error;
                self.focus.focus(window, cx);
            }
            Err(e) => self.error = Some(words::error(&e)),
        }
        cx.notify();
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.deleting = false;
        self.focus.focus(window, cx);
        cx.notify();
        let Some(id) = self.chosen.clone() else { return };
        if !id.is_empty()
            && let Err(e) = self.store.delete_snippet(&id)
        {
            return self.error = Some(words::error(&e));
        }
        self.chosen = None;
        self.drafts.retain(|draft| draft.snippet.id != id);
        let place = self.snippets.iter().position(|s| s.id == id).unwrap_or(0);
        let error = self.reload();
        // The next one takes its place.
        let next = self.snippets.get(place).or(self.snippets.last()).map(|s| s.id.clone());
        if let Some(next) = next {
            self.choose(&next, window, cx);
        }
        self.error = error;
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let searching = self.search.focus_handle(cx).is_focused(window);
        match event.keystroke.key.as_str() {
            "escape" if self.deleting => {
                self.deleting = false;
                self.focus.focus(window, cx);
            }
            _ if self.deleting => return,
            // The first one leaves the field, the next one the page.
            "escape" if !self.focus.is_focused(window) => self.focus.focus(window, cx),
            key @ ("up" | "down") if searching || self.focus.is_focused(window) => {
                let shown = self.filtered(cx);
                let now = shown.iter().position(|s| Some(&s.id) == self.chosen.as_ref());
                let next = step(now, key == "up", shown.len());
                if let Some(snippet) = shown.get(next) {
                    self.choose(&snippet.id.clone(), window, cx);
                    self.scroll.scroll_to_item(next);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn list(&self, cx: &mut Context<Self>) -> Div {
        let snippets = self.filtered(cx);
        let none = snippets.is_empty() && !self.snippets.is_empty();
        let row = |i: usize, id: String, name: String, command: String, changed: bool| {
            let chosen = self.chosen.as_deref() == Some(&id);
            let name = if name.is_empty() { "New snippet".into() } else { name };
            choice_row(("snippet", i), chosen)
                .h(px(52.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(div().font_weight(FontWeight::MEDIUM).truncate().child(name))
                        .child(detail(command.replace('\n', " ")).font_family(MONO).truncate()),
                )
                .when(changed, |d| {
                    d.child(detail("not saved").flex_none().text_color(theme::attention()))
                })
                .on_click(cx.listener(move |this, _, window, cx| this.choose(&id, window, cx)))
        };
        let changed = |id: &str| {
            self.drafts.iter().any(|draft| draft.snippet.id == id && draft.is_changed(cx))
        };
        let new = self.drafts.iter().find(|draft| draft.snippet.id.is_empty()).map(|draft| {
            let text = |field: &Entity<TextField>| field.read(cx).text().to_string();
            row(usize::MAX, String::new(), text(&draft.name), text(&draft.command), true)
        });
        let rows: Vec<_> = snippets
            .into_iter()
            .enumerate()
            .map(|(i, s)| {
                let changed = changed(&s.id);
                row(i, s.id, s.name, s.command, changed)
            })
            .collect();
        side_panel(340., self.lead)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap(px(6.))
                    .mb(px(10.))
                    .child(div().flex_1().min_w_0().child(self.search.clone()))
                    .child(
                        button("new", "New")
                            .icon(Icon::Plus)
                            .height(36.)
                            .on_click(cx.listener(|this, _, window, cx| this.add(window, cx))),
                    ),
            )
            .children(new.map(|new| new.mb(px(2.))))
            .when(none, |d| d.child(quiet_text("No match.").px(px(10.))))
            .child(
                div()
                    .id("snippets")
                    .flex()
                    .flex_1()
                    .flex_col()
                    .min_h_0()
                    .gap(px(2.))
                    .pb(px(10.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(rows),
            )
    }

    fn editor(&self, cx: &mut Context<Self>) -> Div {
        let page = panel().flex().flex_1().flex_col().min_w_0().h_full();
        let Some(draft) = self.draft() else {
            let new = button("first", "New snippet")
                .icon(Icon::Plus)
                .on_click(cx.listener(|this, _, window, cx| this.add(window, cx)));
            return page.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .p(px(MARGIN))
                    .children(self.error.clone().map(error_text))
                    .child(empty_message(
                        "Save the commands you type often",
                        "They are put at the prompt of any terminal and do not run by themselves.",
                    ))
                    .child(div().flex().child(new)),
            );
        };
        let is_new = draft.snippet.id.is_empty();
        let title = if is_new { "New snippet".to_string() } else { draft.snippet.name.clone() };
        let changed = draft.is_changed(cx);
        let delete = quiet("delete", Icon::Trash, if is_new { "Discard" } else { "Delete" })
            .danger()
            .on_click(cx.listener(move |this, _, window, cx| {
                if is_new {
                    return this.delete(window, cx);
                }
                this.deleting = true;
                this.dialog_focus.focus(window, cx);
                cx.notify();
            }))
            .into_any_element();
        let save = main_button("save", "Save")
            .enabled(changed)
            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx)))
            .into_any_element();
        page.child(page_header(
            title,
            "Choose it from Snippets above any terminal. It is put at the prompt and does not \
             run by itself.",
            [delete, save],
        ))
        .child(
            page_body("editor").child(
                div()
                    .max_w(px(640.))
                    .flex()
                    .flex_col()
                    .gap(px(18.))
                    .child(labeled("Name", &draft.name, None, None))
                    .child(labeled("Command", &draft.command, None, None))
                    .children(self.error.clone().map(error_text)),
            ),
        )
    }
}

impl Render for SnippetsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let question = self.draft().filter(|_| self.deleting).map(|draft| {
            confirm_delete(
                &self.dialog_focus,
                format!("Delete “{}”?", draft.snippet.name),
                "It is also removed from computers you sync with.",
                "Delete snippet",
                cx.listener(|this, _, window, cx| this.delete(window, cx)),
                cx.listener(|this, _, window, cx| {
                    this.deleting = false;
                    this.focus.focus(window, cx);
                    cx.notify();
                }),
            )
        });
        div()
            .size_full()
            .relative()
            .flex()
            .gap(px(GAP))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .child(self.list(cx))
            .child(self.editor(cx))
            .children(question)
    }
}

impl PageView for Entity<SnippetsPage> {
    fn focus(&self, cx: &App) -> FocusHandle {
        self.focus_handle(cx)
    }

    fn draw(&self, room: Room, cx: &mut App) -> AnyElement {
        self.update(cx, |page, _| page.lead = room.lead);
        self.clone().into_any_element()
    }
}

impl ToolView for Entity<SnippetsPage> {
    fn shown(&self, window: &mut Window, cx: &mut App) {
        self.update(cx, |page, cx| page.refresh(window, cx));
    }
}
