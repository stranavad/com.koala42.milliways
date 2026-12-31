//! A text field that offers what was typed before, and takes anything new.

use gpui::{
    AnyElement, App, Bounds, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent,
    MouseButton, Pixels, ScrollHandle, SharedString, Window, canvas, deferred, div, prelude::*, px,
};

use crate::ui::icons::Icon;
use crate::ui::menu::step;
use crate::ui::text_field::{Changed, Submitted, TextField};
use crate::ui::theme;
use crate::ui::widgets::{BODY, Shorten as _, popover};

/// Heights of a row and of the longest list.
const ROW: f32 = 34.;
const MOST: f32 = 272.;

/// One row of the list.
#[derive(Clone, Debug, PartialEq)]
enum Offer {
    /// Empties the field.
    Nothing,
    Known(String),
    New(String),
}

/// What to offer for a text. `typed` once the user has changed it since the list was opened;
/// before that it is only what is chosen now, so there is all to choose from.
fn offers(known: &[String], text: &str, typed: bool) -> Vec<Offer> {
    let text = text.trim();
    let all = known.iter().cloned().map(Offer::Known);
    if !typed || text.is_empty() {
        let nothing = (!text.is_empty()).then_some(Offer::Nothing);
        return nothing.into_iter().chain(all).collect();
    }
    let query = text.to_lowercase();
    let new = !known.iter().any(|name| name == text);
    known
        .iter()
        .filter(|name| name.to_lowercase().contains(&query))
        .cloned()
        .map(Offer::Known)
        .chain(new.then(|| Offer::New(text.into())))
        .collect()
}

/// The text in the field counts, so what is typed needs no confirmation in the list.
pub struct Combo {
    field: Entity<TextField>,
    known: Vec<String>,
    /// What an empty field means.
    nothing: SharedString,
    /// What something new is called, such as "New group".
    new: SharedString,
    open: bool,
    typed: bool,
    /// The field is being filled from the list.
    picking: bool,
    selected: Option<usize>,
    scroll: ScrollHandle,
    /// Where the field was drawn last, to place the list.
    drawn: Bounds<Pixels>,
}

impl EventEmitter<Submitted> for Combo {}
impl EventEmitter<Changed> for Combo {}

impl Focusable for Combo {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.field.focus_handle(cx)
    }
}

impl Combo {
    pub fn new(
        nothing: &'static str,
        new: &'static str,
        text: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let field = cx.new(|cx| TextField::with_text(nothing, text, cx).bare(BODY));
        cx.subscribe(&field, |this, _, _: &Submitted, cx| match this.selected_offer(cx) {
            Some(offer) => this.pick(offer, cx),
            None => {
                this.close(cx);
                cx.emit(Submitted);
            }
        })
        .detach();
        cx.subscribe(&field, |this, _, _: &Changed, cx| {
            if !std::mem::take(&mut this.picking) {
                (this.open, this.typed, this.selected) = (true, true, None);
            }
            cx.emit(Changed);
            cx.notify();
        })
        .detach();
        Self {
            field,
            known: vec![],
            nothing: nothing.into(),
            new: new.into(),
            open: false,
            typed: false,
            picking: false,
            selected: None,
            scroll: ScrollHandle::new(),
            drawn: Bounds::default(),
        }
    }

    pub fn text<'a>(&self, cx: &'a App) -> &'a str {
        self.field.read(cx).text()
    }

    pub fn offer(&mut self, known: Vec<String>, cx: &mut Context<Self>) {
        self.known = known;
        cx.notify();
    }

    fn offers(&self, cx: &App) -> Vec<Offer> {
        if self.open { offers(&self.known, self.text(cx), self.typed) } else { vec![] }
    }

    fn selected_offer(&self, cx: &App) -> Option<Offer> {
        self.offers(cx).into_iter().nth(self.selected?)
    }

    fn show(&mut self, cx: &mut Context<Self>) {
        if !self.open {
            (self.open, self.typed, self.selected) = (true, false, None);
            cx.notify();
        }
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        (self.open, self.selected) = (false, None);
        cx.notify();
    }

    fn pick(&mut self, offer: Offer, cx: &mut Context<Self>) {
        let text = match offer {
            Offer::Nothing => String::new(),
            Offer::Known(text) | Offer::New(text) => text,
        };
        if text != self.text(cx) {
            self.picking = true;
            self.field.update(cx, |field, cx| field.set_text(text, cx));
        }
        self.close(cx);
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let count = self.offers(cx).len();
        match event.keystroke.key.as_str() {
            "escape" if count > 0 => self.close(cx),
            "down" if !self.open => self.show(cx),
            key @ ("up" | "down") if count > 0 => {
                let next = step(self.selected, key == "up", count);
                self.selected = Some(next);
                self.scroll.scroll_to_item(next);
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn row(&self, i: usize, offer: Offer, cx: &mut Context<Self>) -> AnyElement {
        let (icon, label, quiet) = match &offer {
            Offer::Nothing => (None, self.nothing.clone(), true),
            Offer::Known(name) => (None, name.clone().into(), false),
            Offer::New(name) => (Some(Icon::Plus), format!("{} “{name}”", self.new).into(), false),
        };
        div()
            .id(("offer", i))
            .debug_selector(|| format!("offer-{label}"))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .h(px(ROW))
            .px(px(10.))
            .rounded(px(7.))
            .when(self.selected == Some(i), |d| d.bg(theme::selected()))
            .when(quiet, |d| d.text_color(theme::text_quiet()))
            // The pointer and the arrow keys choose the same row.
            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                if this.selected != Some(i) {
                    this.selected = Some(i);
                    cx.notify();
                }
            }))
            .children(icon.map(|icon| icon.draw(16., theme::text_soft())))
            .child(div().min_w_0().shorten().child(label))
            .on_click(cx.listener(move |this, _, _, cx| this.pick(offer.clone(), cx)))
            .into_any_element()
    }
}

impl Render for Combo {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focus = self.focus_handle(cx);
        let focused = focus.is_focused(window);
        // Leaving the field in any way closes the list.
        self.open &= focused;
        let rows: Vec<_> =
            self.offers(cx).into_iter().enumerate().map(|(i, o)| self.row(i, o, cx)).collect();
        // Beside the frame of the list, its distance from the field and from the window.
        let around = px(6. + 20. + 8.);
        let below = window.viewport_size().height - self.drawn.bottom() - around;
        let over = self.drawn.top() - around;
        let height = px(MOST).min(px(ROW) * rows.len());
        let above = below < height && over > below;
        let room = px(MOST).min(if above { over } else { below }).max(px(ROW));
        let view = cx.entity();
        let list = (!rows.is_empty()).then(|| {
            let list = div()
                .id("offers")
                .max_h(room)
                .flex()
                .flex_col()
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .children(rows)
                // Without this, Enter would take a row the pointer only passed.
                .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                    if !hovered {
                        this.selected = None;
                        cx.notify();
                    }
                }));
            // The field keeps the keys.
            let list = popover()
                .w_full()
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .child(list);
            div()
                .absolute()
                .left_0()
                .w_full()
                .map(|d| if above { d.bottom(px(42.)) } else { d.top(px(42.)) })
                .child(deferred(list).with_priority(2))
        });
        div()
            .relative()
            .w_full()
            .on_key_down(cx.listener(Self::key_down))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .h(px(36.))
                    .pl(px(11.))
                    .pr(px(9.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(if focused { theme::accent() } else { theme::field_border() })
                    .bg(theme::window())
                    .capture_any_mouse_down(cx.listener(|this, _, _, cx| this.show(cx)))
                    // Beside the text, as on the arrow.
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        window.prevent_default();
                        focus.focus(window, cx);
                    })
                    .child(div().flex_1().min_w_0().child(self.field.clone()))
                    .child(Icon::Down.draw(14., theme::text_quiet())),
            )
            .child(
                canvas(
                    move |bounds, _, cx| view.update(cx, |this, _| this.drawn = bounds),
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .children(list)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offers_what_is_known_and_what_is_new() {
        let known = ["Home".to_string(), "Production".into()];
        let (home, production) = (Offer::Known("Home".into()), Offer::Known("Production".into()));
        let offers = |text, typed| offers(&known, text, typed);
        assert_eq!(offers("", false), [home.clone(), production.clone()]);
        // What is chosen now does not hide the others.
        assert_eq!(offers("Home", false), [Offer::Nothing, home.clone(), production.clone()]);
        assert_eq!(offers("", true), [home.clone(), production.clone()]);
        assert_eq!(offers(" prod", true), [production, Offer::New("prod".into())]);
        assert_eq!(offers("Home", true), std::slice::from_ref(&home));
        // Groups that differ only in case stay apart.
        assert_eq!(offers("home", true), [home, Offer::New("home".into())]);
        assert_eq!(offers("Lab", true), [Offer::New("Lab".into())]);
    }
}
