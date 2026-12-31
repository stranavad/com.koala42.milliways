//! Lists to choose from: menus that hang from a button, and fields with known choices.

use gpui::{
    Anchor, AnyElement, App, Context, Div, Entity, EventEmitter, FocusHandle, Focusable,
    KeyDownEvent, MouseButton, ScrollHandle, SharedString, Window, anchored, deferred, div, point,
    prelude::*, px,
};

use crate::ui::icons::Icon;
use crate::ui::text_field::{Changed, Submitted, TextField};
use crate::ui::theme;
use crate::ui::widgets::{MONO, Mark, Shorten as _, clickable, detail, popover, quiet_text};

/// Longer lists get a search field.
const MANY: usize = 8;

#[derive(Clone)]
pub struct Item {
    pub mark: Option<Mark>,
    pub label: SharedString,
    /// Beside the label, or below it in a list of two lines.
    pub about: SharedString,
}

impl Item {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self { mark: None, label: label.into(), about: "".into() }
    }
    pub fn mark(mut self, mark: Mark) -> Self {
        self.mark = Some(mark);
        self
    }
    pub fn about(mut self, about: impl Into<SharedString>) -> Self {
        self.about = about.into();
        self
    }
    fn matches(&self, query: &str) -> bool {
        self.label.to_lowercase().contains(query) || self.about.to_lowercase().contains(query)
    }
}

pub enum MenuEvent {
    /// Position among all items.
    Picked(usize),
    Dismissed,
}

/// The list of a menu, with its search field and keys. Its owner puts it into a box.
pub struct Menu {
    focus: FocusHandle,
    items: Vec<Item>,
    search: Option<Entity<TextField>>,
    /// Position among the items that match.
    selected: usize,
    scroll: ScrollHandle,
    /// Name and command above each other.
    two_lines: bool,
    /// What Enter does, beside the chosen row.
    enter: SharedString,
    empty: SharedString,
}

impl EventEmitter<MenuEvent> for Menu {}

impl Focusable for Menu {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search.as_ref().map_or(self.focus.clone(), |search| search.focus_handle(cx))
    }
}

impl Menu {
    pub fn new(items: Vec<Item>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            focus: cx.focus_handle(),
            search: None,
            selected: 0,
            scroll: ScrollHandle::new(),
            two_lines: false,
            enter: "↵".into(),
            empty: "No match.".into(),
            items: vec![],
        };
        if items.len() > MANY {
            this = this.searchable("Search", window, cx);
        }
        this.items = items;
        this
    }

    pub fn searchable(
        mut self,
        placeholder: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| TextField::new(placeholder, cx));
        cx.subscribe_in(&search, window, |this, _, _: &Submitted, _, cx| this.pick(cx)).detach();
        cx.subscribe(&search, |this, _, _: &Changed, cx| {
            this.selected = 0;
            this.scroll.set_offset(point(px(0.), px(0.)));
            cx.notify();
        })
        .detach();
        self.search = Some(search);
        self
    }

    pub fn two_lines(mut self, enter: &'static str) -> Self {
        (self.two_lines, self.enter) = (true, enter.into());
        self
    }

    pub fn empty(mut self, text: impl Into<SharedString>) -> Self {
        self.empty = text.into();
        self
    }

    pub fn select(mut self, item: usize) -> Self {
        self.selected = item.min(self.items.len().saturating_sub(1));
        self.scroll.scroll_to_item(self.selected);
        self
    }

    pub fn set_empty(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.empty = text.into();
        cx.notify();
    }

    pub fn set_items(&mut self, items: Vec<Item>, cx: &mut Context<Self>) {
        self.items = items;
        self.selected = self.selected.min(self.shown(cx).len().saturating_sub(1));
        cx.notify();
    }

    fn shown(&self, cx: &App) -> Vec<usize> {
        let query = self.search.as_ref().map(|search| search.read(cx).text().trim().to_lowercase());
        let query = query.unwrap_or_default();
        (0..self.items.len()).filter(|&i| self.items[i].matches(&query)).collect()
    }

    fn pick(&mut self, cx: &mut Context<Self>) {
        if let Some(&item) = self.shown(cx).get(self.selected) {
            cx.emit(MenuEvent::Picked(item));
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() && event.keystroke.key != "tab" {
            return;
        }
        match event.keystroke.key.as_str() {
            "escape" => cx.emit(MenuEvent::Dismissed),
            "enter" => self.pick(cx),
            key @ ("up" | "down") => {
                self.selected = step(Some(self.selected), key == "up", self.shown(cx).len())
            }
            // Leaving with Tab would leave the menu open without its keys.
            "tab" => {}
            _ => return,
        }
        self.scroll.scroll_to_item(self.selected);
        cx.stop_propagation();
        cx.notify();
    }

    fn row(&self, place: usize, item: usize, cx: &mut Context<Self>) -> AnyElement {
        let Item { mark, label, about } = self.items[item].clone();
        let selected = place == self.selected;
        let label = div().min_w_0().shorten().child(label);
        let text = if self.two_lines {
            div()
                .flex_1()
                .min_w_0()
                .child(label.font_weight(gpui::FontWeight::MEDIUM))
                .child(detail(about).font_family(MONO).truncate())
        } else {
            let has_more = !about.is_empty();
            div()
                .flex()
                .flex_1()
                .items_center()
                .gap(px(10.))
                .min_w_0()
                .child(label)
                .when(has_more, |d| d.child(detail(about).flex_1().min_w(px(40.)).truncate()))
        };
        div()
            .id(("item", item))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .h(px(if self.two_lines { 48. } else { 38. }))
            .px(px(10.))
            .rounded(px(7.))
            .when(selected, |d| d.bg(theme::selected()))
            // The pointer and the arrow keys choose the same row.
            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                if this.selected != place {
                    this.selected = place;
                    cx.notify();
                }
            }))
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .children(mark.map(|mark| mark.draw(22.)))
            .child(text)
            .child(detail(self.enter.clone()).flex_none().when(!selected, |d| d.invisible()))
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(MenuEvent::Picked(item))))
            .into_any_element()
    }
}

impl Render for Menu {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.shown(cx);
        let empty = shown.is_empty().then(|| quiet_text(self.empty.clone()).px(px(10.)).py_2());
        let rows: Vec<_> =
            shown.into_iter().enumerate().map(|(i, item)| self.row(i, item, cx)).collect();
        div()
            .flex()
            .flex_col()
            .min_h_0()
            .gap_2()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .children(self.search.clone())
            .children(empty)
            .child(
                div()
                    .id("items")
                    .flex()
                    .flex_col()
                    .max_h(px(if self.two_lines { 336. } else { 304. }))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(rows),
            )
    }
}

/// Hangs a box with a menu from the element it is a child of, which has to be `relative`. A click
/// outside only dismisses the menu.
pub fn hanging(
    content: Div,
    below: f32,
    right_edges: bool,
    menu: &Entity<Menu>,
    window: &Window,
) -> Div {
    let (size, menu) = (window.viewport_size(), menu.clone());
    let cover = div().w(size.width).h(size.height).occlude().on_mouse_down(
        MouseButton::Left,
        move |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
            menu.update(cx, |_, cx| cx.emit(MenuEvent::Dismissed));
        },
    );
    let cover = anchored().position(point(px(0.), px(0.))).child(cover);
    let (corner, place) = if right_edges {
        (Anchor::TopRight, div().absolute().right_0())
    } else {
        (Anchor::TopLeft, div().absolute().left_0())
    };
    let content = anchored().anchor(corner).snap_to_window_with_margin(px(8.)).child(content);
    div()
        .absolute()
        .inset_0()
        .child(deferred(cover).with_priority(1))
        .child(place.top(px(below)).child(deferred(content).with_priority(2)))
}

/// The user chose this item.
pub struct Chosen(pub usize);

/// Looks like a field, and opens a menu of what is possible.
pub struct Select {
    focus: FocusHandle,
    value: SharedString,
    /// Shown in place of a value that stands for nothing.
    is_empty: bool,
    items: Vec<Item>,
    chosen: usize,
    menu: Option<Entity<Menu>>,
    width: Option<f32>,
    /// What to say if there is nothing to choose from.
    nothing: SharedString,
}

impl EventEmitter<Chosen> for Select {}

impl Select {
    pub fn new(nothing: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle().tab_stop(true).tab_index(0),
            value: "".into(),
            is_empty: false,
            items: vec![],
            chosen: 0,
            menu: None,
            width: None,
            nothing: nothing.into(),
        }
    }

    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }

    /// `chosen` is the item that is chosen now. `value` is shown even if it is not among the
    /// items, such as a device that is gone.
    pub fn set(
        &mut self,
        items: Vec<Item>,
        chosen: Option<usize>,
        value: impl Into<SharedString>,
        is_empty: bool,
        cx: &mut Context<Self>,
    ) {
        (self.value, self.is_empty) = (value.into(), is_empty);
        self.chosen = chosen.unwrap_or(0);
        if let Some(menu) = &self.menu {
            menu.update(cx, |menu, cx| menu.set_items(items.clone(), cx));
        }
        self.items = items;
        cx.notify();
    }

    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (items, nothing) = (self.items.clone(), self.nothing.clone());
        let chosen = self.chosen;
        let menu = cx.new(|cx| Menu::new(items, window, cx).empty(nothing).select(chosen));
        cx.subscribe_in(&menu, window, |this, _, event, window, cx| {
            this.menu = None;
            this.focus.focus(window, cx);
            if let MenuEvent::Picked(item) = event {
                cx.emit(Chosen(*item));
            }
            cx.notify();
        })
        .detach();
        menu.focus_handle(cx).focus(window, cx);
        self.menu = Some(menu);
        cx.notify();
    }
}

impl Render for Select {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.menu.is_some()
            || self.focus.is_focused(window) && window.last_input_was_keyboard();
        let menu = self.menu.clone().map(|menu| {
            let width = self.width.unwrap_or(360.).max(260.);
            hanging(popover().w(px(width)).child(menu.clone()), 42., false, &menu, window)
        });
        div()
            .relative()
            .w_full()
            .when_some(self.width, |d, width| d.w(px(width)))
            .child(
                clickable("select")
                    .track_focus(&self.focus)
                    .focus_visible(|d| d)
                    .flex()
                    .items_center()
                    .gap_2()
                    .h(px(36.))
                    .pl(px(11.))
                    .pr(px(9.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(if active { theme::accent() } else { theme::field_border() })
                    .bg(theme::window())
                    .when(!active, |d| d.hover(|d| d.border_color(theme::idle())))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .when(self.is_empty, |d| d.text_color(theme::text_quiet()))
                            .child(self.value.clone()),
                    )
                    .child(Icon::Down.draw(14., theme::text_quiet()))
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        if event.keystroke.key == "down" && this.menu.is_none() {
                            this.open(window, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .on_click(cx.listener(|this, _, window, cx| this.open(window, cx))),
            )
            .children(menu)
    }
}

/// The row that an arrow key moves to in a list of `count`.
pub fn step(now: Option<usize>, up: bool, count: usize) -> usize {
    match now {
        None => 0,
        Some(now) if up => now.saturating_sub(1),
        Some(now) => (now + 1).min(count.saturating_sub(1)),
    }
}

/// A clickable row for lists that are not menus.
pub fn choice_row(id: impl Into<gpui::ElementId>, selected: bool) -> gpui::Stateful<Div> {
    clickable(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(10.))
        .px(px(10.))
        .rounded(px(7.))
        .when(selected, |d| d.bg(theme::selected()))
        .when(!selected, |d| d.hover(|d| d.bg(theme::raised())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrow_keys_stay_in_the_list() {
        assert_eq!((step(None, true, 3), step(None, false, 3)), (0, 0));
        assert_eq!((step(Some(0), true, 3), step(Some(1), true, 3)), (0, 0));
        assert_eq!((step(Some(1), false, 3), step(Some(2), false, 3)), (2, 2));
        assert_eq!(step(Some(0), false, 0), 0);
    }
}
