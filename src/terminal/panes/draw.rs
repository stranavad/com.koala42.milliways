//! The panes with their headers, the borders between them, and where something will land.

use gpui::{
    AnyElement, App, Axis, ClickEvent, Context, Div, DragMoveEvent, Entity, ExternalPaths,
    Focusable, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, StyleRefinement, Window,
    canvas, div, prelude::*, px, relative,
};

use super::tree::{Area, Divider, WHOLE};
use super::{Direction, Dragged, Landing, Panes, PanesEvent, Popup, page_here};
use crate::actions::Action;
use crate::connection::Status;
use crate::module::{ServerPage, Tool};
use crate::terminal::TerminalView;
use crate::ui::icons::Icon;
use crate::ui::menu::{Menu, hanging};
use crate::ui::theme;
use crate::ui::widgets::{
    Button, DragLabel, GAP, LEAD, Mark, Shorten as _, detail, dot, drop_target, icon_button,
    popover, quiet, ring, segmented, separator, strong,
};
use crate::ui::words::plural;

/// Of the header of each pane.
const HEADER: f32 = 44.;

/// Narrower panes keep only one button with a word.
const NARROW: f32 = 260. + 80. * ServerPage::ALL.len() as f32;

/// Whether the header of a pane has room for only one button with a word. `lead` if the window's
/// buttons lie over it.
fn is_narrow(width: f32, lead: bool) -> bool {
    width - start(lead) + 16. < NARROW
}

/// Where a header starts.
fn start(lead: bool) -> f32 {
    if lead { LEAD } else { 16. }
}

/// What the buttons in the header of one pane need.
struct Tools<'a> {
    terminal: &'a Entity<TerminalView>,
    /// What hangs from one of them.
    popup: Option<&'a Popup>,
    window: &'a Window,
}

impl Tools<'_> {
    /// Makes the pane the current one, then acts on it.
    fn act(
        &self,
        act: impl Fn(&mut Panes, &mut Window, &mut Context<Panes>) + 'static,
        cx: &Context<Panes>,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        let terminal = self.terminal.clone();
        cx.listener(move |this, _, window, cx| {
            this.focus(terminal.clone(), window, cx);
            act(this, window, cx);
        })
    }

    /// A button with what hangs from it, if that is open.
    fn hang(&self, button: Button, open: Option<(Div, &Entity<Menu>)>) -> AnyElement {
        let button = button.open(open.is_some());
        let content = open.map(|(content, menu)| hanging(content, 34., true, menu, self.window));
        div().relative().flex_none().child(button).children(content).into_any_element()
    }

    fn all(&self, narrow: bool, cx: &Context<Panes>) -> Vec<AnyElement> {
        let mut tools = if narrow { vec![self.more(cx)] } else { self.with_words(cx) };
        let close = format!("Close  {}", Action::Close.keys());
        let close = icon_button("close", Icon::Close, close)
            .on_click(self.act(|_, _, cx| cx.emit(PanesEvent::Close), cx));
        tools.extend([
            separator().into_any_element(),
            self.split(Axis::Horizontal, cx),
            self.split(Axis::Vertical, cx),
            close.into_any_element(),
        ]);
        tools
    }

    fn with_words(&self, cx: &Context<Panes>) -> Vec<AnyElement> {
        let pages = ServerPage::ALL.map(|page| {
            quiet(page.name(), page.icon(), page.name())
                .on_click(self.act(move |_, _, cx| cx.emit(page_here(page)), cx))
                .into_any_element()
        });
        let snippets = quiet("snippets", Icon::Snippets, "Snippets")
            .on_click(self.act(|this, window, cx| this.offer_snippets(window, cx), cx));
        pages.into_iter().chain([self.hang(snippets, self.snippets(cx))]).collect()
    }

    /// Stands for the buttons with words.
    fn more(&self, cx: &Context<Panes>) -> AnyElement {
        let more = quiet("more", Icon::More, "More")
            .on_click(self.act(|this, window, cx| this.offer_more(window, cx), cx));
        let open = match self.popup {
            Some(Popup::More(menu)) => Some((popover().w(px(200.)).child(menu.clone()), menu)),
            _ => self.snippets(cx),
        };
        self.hang(more, open)
    }

    fn snippets(&self, cx: &Context<Panes>) -> Option<(Div, &Entity<Menu>)> {
        let Some(Popup::Snippets(menu)) = self.popup else { return None };
        let manage =
            quiet("manage", Icon::Edit, "Manage").on_click(cx.listener(|this, _, window, cx| {
                this.dismiss(window, cx);
                cx.emit(PanesEvent::Act(Action::Tool(Tool::Snippets)))
            }));
        let below = div()
            .flex()
            .items_center()
            .pl(px(10.))
            .pr(px(2.))
            .child(detail("Nothing runs until you press Enter.").flex_1())
            .child(manage);
        Some((popover().w(px(400.)).gap_2().child(menu.clone()).child(below), menu))
    }

    fn split(&self, axis: Axis, cx: &Context<Panes>) -> AnyElement {
        let (id, icon, action, words) = match axis {
            Axis::Horizontal => ("right", Icon::SplitRight, Action::SplitRight, "Split right"),
            Axis::Vertical => ("down", Icon::SplitDown, Action::SplitDown, "Split down"),
        };
        let button = icon_button(id, icon, format!("{words}  {}", action.keys()))
            .on_click(self.act(move |this, window, cx| this.offer_split(axis, window, cx), cx));
        let open = match self.popup {
            Some(Popup::Split { axis: open, menu }) if *open == axis => {
                Some((split_menu(axis, menu, cx), menu))
            }
            _ => None,
        };
        self.hang(button, open)
    }
}

/// Servers to open beside the current terminal, and on which side.
fn split_menu(axis: Axis, menu: &Entity<Menu>, cx: &Context<Panes>) -> Div {
    let view = cx.weak_entity();
    let sides = [(Icon::SplitRight, "On the right"), (Icon::SplitDown, "Below")];
    let chosen = usize::from(axis == Axis::Vertical);
    let sides = segmented("side", sides, chosen, move |side, window, cx| {
        let _ = view.update(cx, |this, cx| {
            if let Some(Popup::Split { axis, .. }) = &mut this.popup {
                *axis = [Axis::Horizontal, Axis::Vertical][side];
            }
            this.focus_handle(cx).focus(window, cx);
            cx.notify();
        });
    });
    let hint = detail("You can also drag a server from the list onto a terminal.");
    popover().w(px(360.)).gap_2().child(sides).child(menu.clone()).child(hint.px(px(10.)).pb_1())
}

impl Panes {
    /// Of the header of a pane, and whether the window's buttons lie over it.
    fn header_place(&self, area: &Area) -> (f32, bool) {
        let lead = self.lead && area.x < 0.001 && area.y < 0.001;
        (f32::from(self.room.width) * area.w - GAP, lead)
    }

    /// Whether the button that the open menu hangs from is gone. The menu would keep the keys
    /// without being seen.
    fn has_lost_popup(&self, leaves: &[(Entity<TerminalView>, Area)], cx: &App) -> bool {
        let Some(popup) = &self.popup else { return false };
        let current = leaves.iter().find(|(terminal, _)| *terminal == self.current);
        let narrow = current.is_some_and(|(_, area)| {
            let (width, lead) = self.header_place(area);
            is_narrow(width, lead)
        });
        !self.has_tools(cx) || !narrow && matches!(popup, Popup::More(_))
    }

    fn header(
        &self,
        i: usize,
        terminal: &Entity<TerminalView>,
        width: f32,
        lead: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let view = terminal.read(cx);
        let current = *terminal == self.current;
        let (name, status) = (view.name(), view.status());
        // A fast connection changes nothing here but the dot.
        let quick = view.is_quick(cx);
        let mark = if quick { ring() } else { dot(status.color()) };
        let tools = if status == Status::Connected || quick {
            let popup = self.popup.as_ref().filter(|_| current);
            Tools { terminal, popup, window }.all(is_narrow(width, lead), cx)
        } else {
            let label = if view.is_connecting() { "Stop" } else { "Close" };
            let terminal = terminal.clone();
            let stop = quiet("close", Icon::Close, label).on_click(cx.listener(
                move |this, _, window, cx| {
                    this.focus(terminal.clone(), window, cx);
                    cx.emit(PanesEvent::Close)
                },
            ));
            vec![stop.into_any_element()]
        };
        let dragged = Dragged::Terminal { from: cx.entity(), terminal: terminal.clone() };
        let (label, focused) = (name.clone(), terminal.clone());
        div()
            .id(("header", i))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.))
            .h(px(HEADER))
            .pl(px(start(lead)))
            .pr_2()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    this.focus(focused.clone(), window, cx);
                    window.prevent_default();
                    // Alone it has nowhere to go, so dragging it moves the window.
                    if this.is_split() {
                        cx.stop_propagation();
                    }
                }),
            )
            .on_drag(dragged, move |_, offset, _, cx| {
                let (mark, text) = (Mark::Tile(label.clone()), label.clone());
                cx.new(|_| DragLabel { mark, text, offset })
            })
            .child(mark)
            .child(
                div().flex_1().min_w_0().pl_2().pr_2().child(
                    strong(name).shorten().when(!current, |d| d.text_color(theme::text_soft())),
                ),
            )
            .children(tools)
    }

    /// Follows something dragged over a pane.
    fn drag_over(
        &mut self,
        terminal: &Entity<TerminalView>,
        event: &DragMoveEvent<Dragged>,
        cx: &mut Context<Self>,
    ) {
        let (bounds, at) = (event.bounds, event.event.position);
        let dragged = event.drag(cx);
        let itself = matches!(dragged, Dragged::Terminal { terminal: t, .. } if t == terminal);
        let inside = bounds.contains(&at) && !itself;
        let landing = inside.then(|| {
            let x = (at.x - bounds.origin.x) / bounds.size.width;
            let y = (at.y - bounds.origin.y) / bounds.size.height;
            Landing::Side(terminal.clone(), Direction::nearest(x, y), dragged.name(cx))
        });
        self.land(terminal, landing, cx);
    }

    fn land(
        &mut self,
        terminal: &Entity<TerminalView>,
        landing: Option<Landing>,
        cx: &mut Context<Self>,
    ) {
        let is_here = match &self.landing {
            Some(Landing::Side(there, ..) | Landing::Files(there, _)) => there == terminal,
            None => false,
        };
        // Another pane may have it already.
        if (landing.is_some() || is_here) && self.landing != landing {
            self.landing = landing;
            cx.notify();
        }
    }

    fn landing(&self, terminal: &Entity<TerminalView>, cx: &Context<Self>) -> Option<Div> {
        let landing = self.landing.as_ref().filter(|_| cx.has_active_drag())?;
        // Below the header, a little inside of the pane.
        let place = div().absolute().top(px(HEADER)).left_0().right_0().bottom_0().p(px(6.));
        let half = relative(0.5);
        match landing {
            Landing::Side(there, side, name) if there == terminal => {
                let target = drop_target(format!("Open {name} here"));
                let place = place.flex();
                Some(match side {
                    Direction::Left => place.child(target.w(half).h_full()),
                    Direction::Right => place.justify_end().child(target.w(half).h_full()),
                    Direction::Up => place.child(target.w_full().h(half)),
                    Direction::Down => place.items_end().child(target.w_full().h(half)),
                })
            }
            Landing::Files(there, count) if there == terminal => {
                let name = terminal.read(cx).name();
                let label = format!("Upload {} to {name}", plural(*count, "file"));
                Some(place.child(drop_target(label).size_full()))
            }
            _ => None,
        }
    }

    fn pane(
        &self,
        i: usize,
        terminal: Entity<TerminalView>,
        area: Area,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let (width, lead) = self.header_place(&area);
        let header = self.header(i, &terminal, width, lead, window, cx);
        let landing = self.landing(&terminal, cx);
        let current = terminal == self.current;
        let (over, files, dropped) = (terminal.clone(), terminal.clone(), terminal.clone());
        // The other panes draw nothing again while one of them prints.
        let whole = StyleRefinement::default().size_full();
        // Half of the gap on every side where another pane is.
        let gap = |is_edge: bool| px(if is_edge { 0. } else { GAP / 2. });
        let end = |start: f32, size: f32| start + size > 0.999;
        div()
            .id(("pane", i))
            .absolute()
            .left(relative(area.x))
            .top(relative(area.y))
            .w(relative(area.w))
            .h(relative(area.h))
            .pl(gap(area.x < 0.001))
            .pr(gap(end(area.x, area.w)))
            .pt(gap(area.y < 0.001))
            .pb(gap(end(area.y, area.h)))
            .on_drag_move(cx.listener(move |this, event, _, cx| this.drag_over(&over, event, cx)))
            .on_drag_move(cx.listener(move |this, event: &DragMoveEvent<ExternalPaths>, _, cx| {
                let count = event.drag(cx).paths().len();
                let inside = event.bounds.contains(&event.event.position);
                let landing = inside.then(|| Landing::Files(files.clone(), count));
                this.land(&files, landing, cx);
            }))
            .on_drop(cx.listener(|this, dragged: &Dragged, _, cx| {
                if let Some(Landing::Side(target, side, _)) = this.landing.take() {
                    cx.emit(PanesEvent::Join { dragged: dragged.clone(), target, side });
                }
                cx.notify();
            }))
            .on_drop(cx.listener(move |this, paths: &ExternalPaths, window, cx| {
                this.landing = None;
                this.focus(dropped.clone(), window, cx);
                cx.emit(PanesEvent::Drop(paths.paths().to_vec()));
            }))
            .child(
                div()
                    .relative()
                    .size_full()
                    .flex()
                    .flex_col()
                    .rounded(px(10.))
                    .overflow_hidden()
                    .bg(theme::panel())
                    // Always there, so that the focus changes no sizes.
                    .border_1()
                    .border_color(if current { theme::control_hover() } else { theme::panel() })
                    .child(header)
                    .child(div().flex_1().min_h_0().child(terminal.cached(whole)))
                    .children(landing),
            )
    }

    fn divider(&self, i: usize, divider: Divider, cx: &mut Context<Self>) -> impl IntoElement {
        let Divider { axis, ratio, area, .. } = divider;
        let handle = div().id(("divider", i)).group("divider").absolute().occlude();
        let line = div().rounded_full().group_hover("divider", |d| d.bg(theme::control_hover()));
        let handle = match axis {
            Axis::Horizontal => handle
                .left(relative(area.x + area.w * ratio))
                .top(relative(area.y))
                .h(relative(area.h))
                .w(px(GAP))
                .ml(px(-GAP / 2.))
                .px(px(3.))
                .py(px(10.))
                .cursor_ew_resize()
                .child(line.size_full()),
            Axis::Vertical => handle
                .top(relative(area.y + area.h * ratio))
                .left(relative(area.x))
                .w(relative(area.w))
                .h(px(GAP))
                .mt(px(-GAP / 2.))
                .py(px(3.))
                .px(px(10.))
                .cursor_ns_resize()
                .child(line.size_full()),
        };
        handle.on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                this.grab(divider.clone(), event, cx);
            }),
        )
    }
}

impl Render for Panes {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        window.set_window_title(self.current.read(cx).title());
        if !cx.has_active_drag() {
            self.landing = None;
        }
        let leaves = self.leaves();
        if self.has_lost_popup(&leaves, cx) {
            cx.defer_in(window, |this, window, cx| this.dismiss(window, cx));
        }
        let mut panes = Vec::new();
        for (i, (terminal, area)) in leaves.into_iter().enumerate() {
            panes.push(self.pane(i, terminal, area, window, cx).into_any_element());
        }
        let mut dividers = Vec::new();
        if let Some(root) = &self.root {
            root.dividers(WHOLE, &mut vec![], &mut dividers);
        }
        let mut handles = Vec::new();
        for (i, divider) in dividers.into_iter().enumerate() {
            handles.push(self.divider(i, divider, cx).into_any_element());
        }
        let (measured, moved) = (cx.entity(), cx.entity());
        let dragging = self.dragging.as_ref().map(|dragging| dragging.divider.axis);
        div()
            .size_full()
            .relative()
            .child(
                canvas(
                    move |bounds, _, cx| measured.update(cx, |this, _| this.bounds = bounds),
                    move |_, _, window, _| {
                        if dragging.is_none() {
                            return;
                        }
                        // The pointer may leave the panes while it drags a border.
                        let released = moved.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                            if phase.bubble() {
                                moved.update(cx, |this, cx| this.drag(event, cx));
                            }
                        });
                        window.on_mouse_event(move |_: &MouseUpEvent, _, _, cx| {
                            released.update(cx, |this, cx| {
                                if this.dragging.take().is_some() {
                                    cx.notify();
                                }
                            });
                        });
                    },
                )
                .absolute()
                .inset_0(),
            )
            .children(panes)
            .children(handles)
            // Keeps the pointer's shape, and the mouse from selecting text in the panes.
            .children(dragging.map(|axis| {
                let cover = div().absolute().inset_0().occlude();
                match axis {
                    Axis::Horizontal => cover.cursor_ew_resize(),
                    Axis::Vertical => cover.cursor_ns_resize(),
                }
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_the_buttons_of_narrow_panes() {
        assert!(is_narrow(NARROW - 1., false) && !is_narrow(NARROW, false));
        // The window's buttons take some of the room.
        assert!(is_narrow(NARROW + 61., true) && !is_narrow(NARROW + 62., true));
    }
}
