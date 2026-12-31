//! Drawing the window around what it shows.

use gpui::{
    AnyElement, App, Context, Div, DragMoveEvent, Entity, ExternalPaths, MouseButton,
    MouseMoveEvent, PlatformInput, StyleRefinement, Window, div, prelude::*, px, size,
};

use crate::module::{Loss, Room, in_panel};
use crate::settings;
use crate::terminal::panes::Dragged;
use crate::ui::theme;
use crate::ui::widgets::{
    BODY, GAP, UI, button, dialog, dialog_box, dialog_title, pane_message, quiet_text,
};
use crate::workspace::search::Search;
use crate::workspace::{Closing, Content, Page, Workspace, move_window, sidebar};

/// Narrower windows show the list only on demand.
const ROOM_FOR_LIST: f32 = 1100.;

impl Workspace {
    /// Whether the list has a place of its own.
    fn is_docked(&self, window: &Window, cx: &App) -> bool {
        let is_start = self.active.is_none() && matches!(self.page, Page::Start);
        if self.list_hidden {
            false
        } else if is_start {
            true
        } else {
            let wide = f32::from(window.viewport_size().width) >= ROOM_FOR_LIST;
            // Without a session the list is what the window is for.
            wide && (settings::get(cx).keep_list || self.active.is_none())
        }
    }

    pub(super) fn toggle_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let was_docked = self.is_docked(window, cx);
        if was_docked {
            self.list_hidden = true;
        } else if std::mem::take(&mut self.list_hidden) && self.is_docked(window, cx) {
            // It is back in its place.
        } else {
            self.peek = !self.peek;
            self.peek_by_pointer = false;
        }
        if self.peek {
            // So that it can be used with the keyboard.
            self.list_focus.focus(window, cx);
        } else {
            self.refocus(window, cx);
        }
        cx.notify();
    }

    /// Questions and errors that concern no single session.
    fn messages(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let mut messages = Vec::new();
        if let Some(leftover) = &self.leftover {
            let node = &leftover.managed;
            let more = match &leftover.previous {
                Some(before) => format!(
                    "Milliways ended unexpectedly. All traffic of this computer goes through \
                     {node}; before that it went through {before}."
                ),
                None => format!(
                    "Milliways ended unexpectedly, so all traffic of this computer still goes \
                     through {node}."
                ),
            };
            let restore = match &leftover.previous {
                Some(before) => format!("Switch back to {before}"),
                None => "Turn it off".into(),
            };
            messages.push(pane_message(
                theme::attention(),
                format!("The exit node {node} was left on"),
                more,
                [
                    button("restore-exit", restore)
                        .on_click(cx.listener(|this, _, _, cx| this.settle_leftover(true, cx)))
                        .into_any_element(),
                    button("keep-exit", "Keep it on")
                        .on_click(cx.listener(|this, _, _, cx| this.settle_leftover(false, cx)))
                        .into_any_element(),
                ],
            ));
        }
        if let Some(error) = &self.error {
            messages.push(pane_message(
                theme::danger(),
                "Something went wrong",
                error.clone(),
                [button("dismiss", "Dismiss")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.error = None;
                        cx.notify();
                    }))
                    .into_any_element()],
            ));
        }
        messages
    }

    fn question(&self, closing: &Closing, loss: Loss, cx: &mut Context<Self>) -> Div {
        let verb = if let Closing::Window = closing { "Quit" } else { "Close" };
        let act = format!("{verb} {}", loss.consequence());
        let (title, more) = loss.words();
        let closing = closing.clone();
        dialog(
            230.,
            dialog_box(&self.dialog_focus)
                .child(div().child(dialog_title(title)).child(quiet_text(more).mt_1()))
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .child(button("close-anyway", act).danger().on_click(cx.listener(
                            move |this, _, window, cx| match &closing {
                                Closing::Window => cx.quit(),
                                Closing::Rivals(terminal) => {
                                    this.closing = None;
                                    this.take_over(terminal, window, cx);
                                }
                                Closing::Page(view) => {
                                    this.closing = None;
                                    if let Some(place) = this.place_of_page(view.id()) {
                                        this.remove(&place, window, cx);
                                    }
                                    cx.notify();
                                }
                            },
                        )))
                        .child(button("keep-open", "Keep open").on_click(cx.listener(
                            |this, _, window, cx| {
                                this.closing = None;
                                this.refocus(window, cx);
                                cx.notify();
                            },
                        ))),
                ),
        )
    }

    /// What lies beside the list.
    fn content(&self, room: Room, cx: &mut Context<Self>) -> AnyElement {
        match self.active.map(|i| &self.open[i]) {
            Some(Content::Terminals(panes)) => {
                panes.update(cx, |panes, _| (panes.room, panes.lead) = (room.size, room.lead));
                panes.clone().into_any_element()
            }
            Some(Content::Page(open)) => open.view.draw(room, cx),
            None => match &self.page {
                Page::Start => in_panel(&self.start),
                Page::Edit(form) => in_panel(form),
                Page::Tool(_, view) => view.draw(room, cx),
            },
        }
    }

    /// The list over the contents.
    fn peeking(&self, list: AnyElement, cx: &mut Context<Self>) -> Div {
        div()
            .absolute()
            .inset_0()
            // A click beside it only puts it away.
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            this.peek = false;
                            this.refocus(window, cx);
                            window.prevent_default();
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                        if this.peek_by_pointer && event.position.x > px(sidebar::WIDTH + 16.) {
                            this.peek = false;
                            cx.notify();
                        }
                    })),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .h_full()
                    .occlude()
                    .shadow(theme::popover_shadow())
                    .child(list),
            )
    }

    fn searching(&self, search: Entity<Search>, height: f32, cx: &mut Context<Self>) -> Div {
        div()
            .absolute()
            .inset_0()
            .occlude()
            .bg(theme::scrim())
            .flex()
            .justify_center()
            .items_start()
            .pt(px((height * 0.2).min(130.)))
            .px_4()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    window.prevent_default();
                    this.dismiss_search(window, cx);
                    cx.stop_propagation();
                }),
            )
            .child(
                div()
                    .max_w_full()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(search),
            )
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let docked = self.is_docked(window, cx);
        if docked {
            self.peek = false;
        }
        let whole = window.viewport_size();
        let left = if docked { sidebar::WIDTH } else { GAP };
        let room = size(whole.width - px(left + GAP), whole.height - px(2. * GAP));
        // The window's buttons lie over the first header.
        let lead = cfg!(target_os = "macos") && !docked && !window.is_fullscreen();
        let content = self.content(Room { size: room, lead }, cx);
        let messages = self.messages(cx);
        // Not drawn again for every change of a terminal.
        let style = StyleRefinement::default().flex_none().w(px(sidebar::WIDTH)).h_full();
        let list = (docked || self.peek).then(|| self.list.clone().cached(style));
        let list = list.map(IntoElement::into_any_element);
        let (docked_list, peeking) = if docked { (list, None) } else { (None, list) };
        let peeking = peeking.map(|list| self.peeking(list, cx));
        // The pointer at the edge brings the list.
        let edge = (!docked && !self.peek && self.search.is_none()).then(|| {
            div().id("edge").absolute().left_0().top(px(44.)).bottom_0().w(px(4.)).on_hover(
                cx.listener(|this, inside: &bool, _, cx| {
                    if *inside && !cx.has_active_drag() && !this.peek {
                        this.peek = true;
                        this.peek_by_pointer = true;
                        cx.notify();
                    }
                }),
            )
        });
        let height = f32::from(whole.height);
        let search = self.search.clone().map(|search| self.searching(search, height, cx));
        let question =
            self.closing.clone().map(|(closing, loss)| self.question(&closing, loss, cx));
        div()
            .size_full()
            .relative()
            .flex()
            .bg(theme::window())
            .font_family(UI)
            .text_size(px(BODY.0))
            .line_height(px(BODY.1))
            .text_color(theme::text())
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            // GPUI lets nothing accept a drop after typing until the mouse moves, and a drag from
            // another program does not count as that.
            .on_drag_move(|event: &DragMoveEvent<ExternalPaths>, window, cx| {
                if window.last_input_was_keyboard() {
                    let position = event.event.position;
                    window.defer(cx, move |window, cx| {
                        let pressed_button = Some(MouseButton::Left);
                        let modifiers = Default::default();
                        let moved = MouseMoveEvent { position, pressed_button, modifiers };
                        window.dispatch_event(PlatformInput::MouseMove(moved), cx);
                    });
                }
            })
            // A server dragged out of a list that covers the terminals has to reach them.
            .on_drag_move(cx.listener(|this, event: &DragMoveEvent<Dragged>, _, cx| {
                if this.peek && event.event.position.x > px(sidebar::WIDTH + 4.) {
                    this.peek = false;
                    cx.notify();
                }
            }))
            .children(docked_list)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .flex_col()
                    .gap(px(GAP))
                    .min_w_0()
                    .h_full()
                    .py(px(GAP))
                    .pr(px(GAP))
                    .when(!docked, |d| d.pl(px(GAP)))
                    // The top of a page moves the window; controls keep the mouse to themselves.
                    .on_mouse_down(MouseButton::Left, |event, window, cx| {
                        if event.position.y < px(52.) {
                            move_window(event, window, cx)
                        }
                    })
                    .child(div().flex_1().min_h_0().child(content))
                    .children(messages),
            )
            .children(edge)
            .children(peeking)
            .children(search)
            .children(question)
    }
}
