//! The components of the design system. Screens are put together from these.

use gpui::{
    AnyElement, AnyView, App, AppContext as _, ClickEvent, Context, Div, ElementId, Entity,
    FocusHandle, FontWeight, KeyDownEvent, MouseButton, Rgba, SharedString, Stateful, Styled,
    Window, div, prelude::*, px, relative,
};

use crate::ui::icons::Icon;
use crate::ui::theme;

pub const UI: &str = "Inter";
pub const MONO: &str = "JetBrains Mono";

/// Text size and line height, in pixels.
pub const BODY: (f32, f32) = (13., 18.);
pub const DETAIL: (f32, f32) = (12., 16.);

/// Between panels, and between them and the edge of the window.
pub const GAP: f32 = 8.;
/// From the side of a page to its contents.
pub const MARGIN: f32 = 28.;
/// Of a [`table_row`].
pub const ROW: f32 = 40.;
/// Where a header under the window's buttons starts on macOS.
pub const LEAD: f32 = 78.;

type OnClick = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// Something to click that is not a button, such as a row. It can be reached with Tab, and the
/// mouse does not take the keyboard away from where it is.
pub fn clickable(id: impl Into<ElementId>) -> Stateful<Div> {
    let id = id.into();
    div()
        // So that tests find it. Nothing in the app itself.
        .debug_selector(|| id.to_string())
        .id(id)
        .tab_index(0)
        .focus_visible(|d| d.shadow(theme::focus_ring_inside()))
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Main,
    Framed,
    Quiet,
    /// An icon alone.
    Icon,
}

#[derive(IntoElement)]
pub struct Button {
    id: ElementId,
    kind: Kind,
    label: SharedString,
    icon: Option<Icon>,
    icon_after: Option<Icon>,
    enabled: bool,
    danger: bool,
    open: bool,
    height: f32,
    tip: Option<SharedString>,
    on_click: Option<OnClick>,
}

fn new_button(id: impl Into<ElementId>, kind: Kind, label: impl Into<SharedString>) -> Button {
    Button {
        id: id.into(),
        kind,
        label: label.into(),
        icon: None,
        icon_after: None,
        enabled: true,
        danger: false,
        open: false,
        height: if matches!(kind, Kind::Main | Kind::Framed) { 32. } else { 28. },
        tip: None,
        on_click: None,
    }
}

pub fn button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    new_button(id, Kind::Framed, label)
}

/// The obvious next step. At most one on the screen.
pub fn main_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    new_button(id, Kind::Main, label)
}

/// For rows and toolbars, where frames would be noisy.
pub fn quiet(id: impl Into<ElementId>, icon: Icon, label: impl Into<SharedString>) -> Button {
    new_button(id, Kind::Quiet, label).icon(icon)
}

/// Only for: split, close, up, refresh, remove. Everything else gets a word.
pub fn icon_button(id: impl Into<ElementId>, icon: Icon, tip: impl Into<SharedString>) -> Button {
    new_button(id, Kind::Icon, "").icon(icon).tip(tip)
}

impl Button {
    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }
    pub fn icon_after(mut self, icon: Icon) -> Self {
        self.icon_after = Some(icon);
        self
    }
    /// Disabled buttons stay where they are.
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }
    /// What it opened hangs from it.
    pub fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }
    pub fn height(mut self, height: f32) -> Self {
        self.height = height;
        self
    }
    pub fn tip(mut self, tip: impl Into<SharedString>) -> Self {
        self.tip = Some(tip.into());
        self
    }
    /// Does not reach what the button lies on.
    pub fn on_click(mut self, act: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(act));
        self
    }
}

impl RenderOnce for Button {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let Self { kind, enabled, danger, open, .. } = self;
        let framed = matches!(kind, Kind::Main | Kind::Framed);
        let color = match kind {
            _ if !enabled => theme::text_quiet(),
            _ if danger => theme::danger(),
            Kind::Main => theme::on_accent(),
            Kind::Framed => theme::text(),
            _ if open => theme::text(),
            _ => theme::text_soft(),
        };
        let (fill, hover) = match kind {
            Kind::Main if enabled => (Some(theme::accent()), theme::accent_hover()),
            Kind::Main | Kind::Framed if !enabled => (Some(theme::control()), theme::control()),
            Kind::Main | Kind::Framed if open => {
                (Some(theme::control_hover()), theme::control_hover())
            }
            Kind::Main | Kind::Framed => (Some(theme::control()), theme::control_hover()),
            _ => (open.then(theme::control), theme::control()),
        };
        let quiet_text = matches!(kind, Kind::Quiet | Kind::Icon) && !danger;
        div()
            .id(self.id)
            .debug_selector(|| self.tip.as_ref().unwrap_or(&self.label).to_string())
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .h(px(self.height))
            .max_w(px(340.))
            .map(|d| match kind {
                Kind::Icon => d.w(px(28.)).rounded(px(6.)),
                Kind::Quiet => d.gap(px(6.)).px(px(8.)).rounded(px(6.)),
                _ => d.gap(px(7.)).px(px(13.)).rounded(px(7.)).font_weight(FontWeight::MEDIUM),
            })
            .text_color(color)
            .when_some(fill, |d, fill| d.bg(fill))
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .when(enabled, |d| {
                d.tab_index(0)
                    .focus_visible(|d| {
                        d.shadow(if framed {
                            theme::focus_ring(theme::panel())
                        } else {
                            theme::focus_ring_inside()
                        })
                    })
                    .hover(|d| {
                        let d = d.bg(hover);
                        if quiet_text { d.text_color(theme::text()) } else { d }
                    })
            })
            .children(self.icon.map(|icon| ink(icon, 16.)))
            .when(kind != Kind::Icon, |d| d.child(div().min_w_0().truncate().child(self.label)))
            .children(self.icon_after.map(|icon| ink(icon, 16.)))
            .when_some(self.tip, |d, tip| d.tooltip(tooltip(tip)))
            .on_click(move |event, window, cx| {
                cx.stop_propagation();
                if let (true, Some(act)) = (enabled, &self.on_click) {
                    act(event, window, cx)
                }
            })
    }
}

/// An icon in the color of the text beside it, also while that changes under the pointer.
fn ink(icon: Icon, size: f32) -> InkIcon {
    InkIcon(icon, size)
}

#[derive(IntoElement)]
struct InkIcon(Icon, f32);

impl RenderOnce for InkIcon {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        self.0.draw(self.1, window.text_style().color.into())
    }
}

struct Tooltip(SharedString);

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // Beside the pointer, not under it.
        div().pl_2().pt_2().child(
            detail(self.0.clone())
                .font_family(UI)
                .text_color(theme::text())
                .max_w(px(360.))
                .px(px(8.))
                .py(px(4.))
                .rounded(px(6.))
                .bg(theme::raised())
                .shadow(theme::popover_shadow()),
        )
    }
}

pub fn tooltip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView {
    let text = text.into();
    move |_, cx| {
        let text = text.clone();
        cx.new(|_| Tooltip(text)).into()
    }
}

/// What a dragged thing looks like under the pointer.
#[derive(Clone, Debug)]
pub enum Mark {
    Tile(SharedString),
    Icon(Icon),
}

impl Mark {
    pub fn draw(&self, size: f32) -> AnyElement {
        match self {
            Self::Tile(name) => tile(name, size).into_any_element(),
            Self::Icon(icon) => div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(size))
                .child(icon.draw(16., theme::text_quiet()))
                .into_any_element(),
        }
    }
}

/// What follows the pointer while something is dragged.
pub struct DragLabel {
    pub mark: Mark,
    pub text: SharedString,
    /// Where it was grabbed, as GPUI places this at the corner of the dragged element.
    pub offset: gpui::Point<gpui::Pixels>,
}

impl Render for DragLabel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().pl(self.offset.x + px(10.)).pt(self.offset.y + px(6.)).child(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .h(px(44.))
                .max_w(px(300.))
                .pl(px(8.))
                .pr(px(16.))
                .rounded(px(9.))
                .bg(theme::control())
                .shadow(theme::popover_shadow())
                .font_family(UI)
                .text_size(px(BODY.0))
                .line_height(px(BODY.1))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::text())
                .child(self.mark.draw(28.))
                .child(div().min_w_0().truncate().child(self.text.clone())),
        )
    }
}

/// Frames where something dragged will land without covering it. Give it a place and a size.
pub fn drop_frame() -> Div {
    div().rounded(px(8.)).border(px(1.5)).border_color(theme::accent())
}

/// Says what a drop will do, inside of a [`drop_frame`].
pub fn drop_label(label: impl Into<SharedString>) -> Div {
    drop_frame()
        .px_4()
        .py_2()
        .bg(theme::accent_soft())
        .font_weight(FontWeight::MEDIUM)
        .child(div().shorten().child(label.into()))
}

/// Where something dragged will land. Give it a place and a size.
pub fn drop_target(label: impl Into<SharedString>) -> Div {
    drop_frame()
        .flex()
        .items_center()
        .justify_center()
        .px_4()
        .bg(theme::accent_soft())
        .text_size(px(15.))
        .line_height(px(20.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme::text())
        .child(div().min_w_0().truncate().child(label.into()))
}

/// Two characters that stand for a server.
fn initials(name: &str) -> String {
    let first = |word: &str| word.chars().find(|c| c.is_alphanumeric());
    let mut words = name.split_whitespace().filter_map(first);
    let (one, two) = (words.next(), words.next());
    let mut letters = name.chars().filter(|c| c.is_alphanumeric());
    let start = letters.next();
    let digit = name.chars().next_back().filter(char::is_ascii_digit);
    let second = two.or(digit.filter(|_| name.chars().count() > 1)).or_else(|| letters.next());
    let upper = |c: char| c.to_uppercase().next().unwrap_or(c);
    one.or(start).into_iter().chain(second).map(upper).collect()
}

/// The colored square that makes a server recognizable everywhere.
pub fn tile(name: &str, size: f32) -> Div {
    let (radius, text) = match size as u32 {
        ..=22 => (6., 10.),
        23..=26 => (7., 11.),
        27..=32 => (8., 12.),
        _ => (10., 14.),
    };
    div()
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(size))
        .rounded(px(radius))
        .bg(theme::tile(name))
        .text_size(px(text))
        .line_height(px(text + 4.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::tile_text())
        .child(SharedString::from(initials(name)))
}

pub fn switch(
    id: impl Into<ElementId>,
    on: bool,
    toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    clickable(id)
        .focus_visible(|d| d.shadow(theme::focus_ring(theme::panel())))
        .flex()
        .flex_none()
        .items_center()
        .w(px(34.))
        .h(px(20.))
        .p(px(3.))
        .rounded_full()
        .bg(if on { theme::accent() } else { theme::idle() })
        .when(on, |d| d.justify_end())
        .child(div().size(px(14.)).rounded_full().bg(if on {
            theme::on_accent()
        } else {
            theme::text()
        }))
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            toggle(event, window, cx)
        })
}

pub fn checkbox(
    id: impl Into<ElementId>,
    on: bool,
    label: impl Into<SharedString>,
    toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    clickable(id)
        .flex()
        .items_center()
        .gap_2()
        .rounded(px(4.))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(15.))
                .rounded(px(3.))
                .border_1()
                .border_color(if on { theme::accent() } else { theme::idle() })
                .when(on, |d| {
                    d.bg(theme::accent()).child(Icon::Check.draw(11., theme::on_accent()))
                }),
        )
        .child(div().min_w_0().child(label.into()))
        .on_click(toggle)
}

/// Two or three choices where one is always on.
pub fn segmented(
    id: &'static str,
    options: impl IntoIterator<Item = (Icon, &'static str)>,
    chosen: usize,
    choose: impl Fn(usize, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    div().flex().p(px(3.)).rounded(px(8.)).bg(theme::window()).children(
        options.into_iter().enumerate().map(move |(i, (icon, label))| {
            let choose = choose.clone();
            let color = if i == chosen { theme::text() } else { theme::text_quiet() };
            clickable((id, i))
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .h(px(28.))
                .rounded(px(6.))
                .text_color(color)
                .when(i == chosen, |d| d.bg(theme::control_hover()))
                .child(icon.draw(16., color))
                .child(label)
                .on_click(move |_, window, cx| choose(i, window, cx))
        }),
    )
}

/// A small number changed one step at a time. `None` disables a button at its limit.
pub fn stepper(
    id: &'static str,
    value: impl Into<SharedString>,
    (can_less, can_more): (bool, bool),
    step: impl Fn(f32, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let part = |i: usize, sign: &'static str, tip: &'static str, enabled: bool, by: f32| {
        let step = step.clone();
        let color = if enabled { theme::text_soft() } else { theme::idle() };
        clickable((id, i))
            .flex()
            .items_center()
            .justify_center()
            .size(px(28.))
            .rounded(px(6.))
            .text_size(px(15.))
            .text_color(color)
            .when(enabled, |d| d.hover(|d| d.bg(theme::control()).text_color(theme::text())))
            .tooltip(tooltip(tip))
            .child(sign)
            .on_click(move |_, window, cx| {
                if enabled {
                    step(by, window, cx)
                }
            })
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .p(px(3.))
        .rounded(px(8.))
        .bg(theme::window())
        .child(part(0, "−", "Smaller", can_less, -1.))
        .child(div().w(px(52.)).text_center().child(value.into()))
        .child(part(1, "+", "Larger", can_more, 1.))
}

/// The state of a connection. A word near it says the same.
pub fn dot(color: Rgba) -> Div {
    div().flex_none().size(px(8.)).rounded_full().bg(color)
}

/// The same for something not connected.
pub fn ring() -> Div {
    div().flex_none().size(px(8.)).rounded_full().border(px(1.5)).border_color(theme::idle())
}

pub fn separator() -> Div {
    div().flex_none().w(px(1.)).h(px(16.)).mx(px(6.)).bg(theme::control_hover())
}

pub fn page_title(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(20.))
        .line_height(px(26.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.into())
}

pub fn dialog_title(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(16.))
        .line_height(px(22.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.into())
}

/// Heading of a part of a page.
pub fn section(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(14.))
        .line_height(px(20.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.into())
}

pub fn strong(text: impl Into<SharedString>) -> Div {
    div().font_weight(FontWeight::SEMIBOLD).child(text.into())
}

pub fn label(text: impl Into<SharedString>) -> Div {
    div().font_weight(FontWeight::MEDIUM).child(text.into())
}

pub fn detail(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(DETAIL.0))
        .line_height(px(DETAIL.1))
        .text_color(theme::text_quiet())
        .child(text.into())
}

pub fn quiet_text(text: impl Into<SharedString>) -> Div {
    div().text_color(theme::text_quiet()).child(text.into())
}

pub fn error_text(text: impl Into<SharedString>) -> Div {
    div().debug_selector(|| "error".into()).text_color(theme::danger()).child(text.into())
}

/// Heading of a list inside of a panel, menu or dialog.
pub fn list_heading(text: impl Into<SharedString>) -> Div {
    detail(text).font_weight(FontWeight::MEDIUM)
}

/// The top of a page: what it is and does, and what can be done on the right.
pub fn page_header(
    title: impl Into<SharedString>,
    about: impl Into<SharedString>,
    actions: impl IntoIterator<Item = AnyElement>,
) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_3()
        .pt(px(22.))
        .pb(px(18.))
        .px(px(MARGIN))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(page_title(title).shorten())
                .child(quiet_text(about).mt(px(4.))),
        )
        .children(actions)
}

/// A page or a pane.
pub fn panel() -> Div {
    div().rounded(px(10.)).bg(theme::panel()).overflow_hidden()
}

/// The part of a page below its header, which scrolls.
pub fn page_body(id: &'static str) -> Stateful<Div> {
    div().id(id).flex_1().min_h_0().overflow_y_scroll().px(px(MARGIN)).pb(px(24.))
}

/// A page that is a single form: in the middle of the room there is, however large, in a quiet frame.
/// `body` scrolls if the room is too low.
pub fn centered_box(id: &'static str, header: Div, body: Stateful<Div>) -> Div {
    div().size_full().flex().items_center().justify_center().p_4().child(
        div()
            .debug_selector(|| id.into())
            .flex()
            .flex_col()
            .w(px(880.))
            .max_w_full()
            .max_h_full()
            .rounded(px(12.))
            .border_1()
            .border_color(theme::control())
            .overflow_hidden()
            .child(header)
            .child(body),
    )
}

/// A list to choose from at the left of a page. `lead` if the window's buttons lie over it.
pub fn side_panel(width: f32, lead: bool) -> Div {
    panel().flex().flex_none().flex_col().w(px(width)).h_full().px(px(10.)).pt(px(if lead {
        36.
    } else {
        14.
    }))
}

/// Something that goes on or waits for the user, in one line below a page.
pub fn bar(icon: Icon, color: Rgba, text: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(12.))
        .h(px(48.))
        .pl_4()
        .pr_2()
        .rounded(px(10.))
        .bg(theme::raised())
        .child(icon.draw(16., color))
        .child(text)
}

/// How much is done, from 0 to 1.
pub fn progress(done: f32) -> Div {
    let filled = div().h_full().w(relative(done.clamp(0., 1.))).rounded_full().bg(theme::accent());
    div().h(px(4.)).rounded_full().bg(theme::control_hover()).child(filled)
}

/// A menu or small tool above the page.
pub fn popover() -> Div {
    div()
        .flex()
        .flex_col()
        .rounded(px(10.))
        .bg(theme::raised())
        .shadow(theme::popover_shadow())
        .p(px(10.))
        .occlude()
        .text_color(theme::text())
        .font_weight(FontWeight::NORMAL)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

/// A question over the page, which waits below a scrim.
pub fn dialog(top: f32, content: impl IntoElement) -> Div {
    div()
        .absolute()
        .inset_0()
        .occlude()
        .bg(theme::scrim())
        .flex()
        .flex_col()
        .items_center()
        .justify_start()
        .px_4()
        .pb_4()
        // In a low window it moves up rather than out of sight.
        .child(div().flex_shrink(1.).h(px(top)).min_h(px(16.)))
        .child(content)
}

/// Moves the focus to the next or previous thing to use inside of `root`, from its end to its start.
fn tab_within(root: &FocusHandle, back: bool, window: &mut Window, cx: &mut App) {
    let inside =
        |window: &Window, cx: &App| root.contains_focused(window, cx) && !root.is_focused(window);
    if !back {
        window.focus_next(cx);
        if !inside(window, cx) {
            root.focus(window, cx);
            window.focus_next(cx);
        }
        return;
    }
    window.focus_prev(cx);
    if inside(window, cx) {
        return;
    }
    root.focus(window, cx);
    let mut last = root.clone();
    // No dialog has nearly as many.
    for _ in 0..50 {
        window.focus_next(cx);
        if !inside(window, cx) {
            break;
        }
        last = window.focused(cx).unwrap_or(last);
    }
    last.focus(window, cx);
}

/// The box of a [`dialog`]. Give it the focus when it opens: Tab then stays inside.
pub fn dialog_box(focus: &FocusHandle) -> Div {
    let root = focus.clone();
    div()
        .track_focus(focus)
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            let m = event.keystroke.modifiers;
            if event.keystroke.key == "tab" && !m.control && !m.platform && !m.alt {
                tab_within(&root, m.shift, window, cx);
                cx.stop_propagation();
            }
        })
        .flex()
        .flex_none()
        .flex_col()
        .gap(px(16.))
        .w(px(520.))
        .max_w_full()
        .p(px(24.))
        .rounded(px(12.))
        .bg(theme::raised())
        .shadow(theme::dialog_shadow())
        .occlude()
}

/// Asks before something is deleted. The button that deletes needs a click or Tab, never a mere
/// Enter.
pub fn confirm_delete(
    focus: &FocusHandle,
    title: impl Into<SharedString>,
    more: impl Into<SharedString>,
    act: impl Into<SharedString>,
    delete: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    keep: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let buttons = div()
        .flex()
        .justify_between()
        .child(button("delete-now", act).danger().on_click(delete))
        .child(button("keep", "Cancel").on_click(keep));
    let content =
        dialog_box(focus).child(dialog_title(title)).child(quiet_text(more)).child(buttons);
    dialog(230., content)
}

/// A page of its own in a [`dialog`], such as the steps of connecting.
pub fn dialog_page(content: impl IntoElement) -> Div {
    div()
        .w(px(660.))
        .max_w_full()
        .h(px(460.))
        .rounded(px(12.))
        .bg(theme::panel())
        .shadow(theme::dialog_shadow())
        .overflow_hidden()
        .occlude()
        .child(content)
}

/// Text to compare or copy exactly.
pub fn code_box() -> Div {
    div().px(px(12.)).py(px(10.)).rounded(px(7.)).bg(theme::window()).font_family(MONO)
}

/// Nothing to show yet: what to do about it, or what is going on.
pub fn empty_message(text: impl Into<SharedString>, more: impl Into<SharedString>) -> Div {
    let more = more.into();
    div()
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(text.into())
        .when(!more.is_empty(), |d| d.child(quiet_text(more)))
}

/// Something happened in this pane that the user should know or decide.
pub fn pane_message(
    color: Rgba,
    title: impl Into<SharedString>,
    more: impl Into<SharedString>,
    actions: impl IntoIterator<Item = AnyElement>,
) -> Div {
    let more = more.into();
    div()
        .flex()
        .flex_none()
        .gap_3()
        .px_4()
        .py(px(14.))
        .rounded(px(8.))
        .bg(theme::selected())
        .text_color(theme::text())
        .child(div().pt(px(1.)).child(Icon::Warning.draw(16., color)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(strong(title))
                .when(!more.is_empty(), |d| d.child(quiet_text(more).mt(px(2.))))
                .child(div().flex().flex_wrap().gap_2().mt(px(12.)).children(actions)),
        )
}

/// One cell of a table: a share of the width, cut off rather than wrapped.
pub fn cell(share: f32) -> Div {
    div().flex_none().w(relative(share)).min_w_0().px_3().truncate()
}

pub fn table_header(columns: impl IntoIterator<Item = Div>) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(px(32.))
        .border_b_1()
        .border_color(theme::control())
        .text_size(px(DETAIL.0))
        .line_height(px(DETAIL.1))
        .text_color(theme::text_quiet())
        .children(columns)
}

/// A row of a table with a line below it, unless it is the last one. `fill` marks a selected one.
pub fn table_row(id: impl Into<ElementId>, last: bool, fill: Option<Rgba>) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .h(px(ROW))
        .border_b_1()
        .border_color(if last { gpui::transparent_black() } else { theme::control().into() })
        .when_some(fill, |d, fill| d.bg(fill))
        .when(fill.is_none(), |d| d.hover(|d| d.bg(theme::raised())))
}

/// A field with its label above, and below it a hint or what is wrong.
pub fn labeled(
    title: impl Into<SharedString>,
    field: &Entity<impl Render>,
    hint: Option<SharedString>,
    error: Option<SharedString>,
) -> Div {
    let below = match (error, hint) {
        (Some(error), _) => Some(detail(error).text_color(theme::danger())),
        (None, hint) => hint.map(detail),
    };
    let title = title.into();
    div()
        .debug_selector(|| title.to_string())
        .flex()
        .flex_col()
        .min_w_0()
        .gap(px(6.))
        .child(label(title))
        .child(field.clone())
        .children(below)
}

/// Keys that do the same as what they stand beside.
pub fn keys(text: impl Into<SharedString>) -> Div {
    div()
        .flex_none()
        .px(px(6.))
        .py(px(1.))
        .rounded(px(4.))
        .bg(theme::control())
        .text_size(px(DETAIL.0))
        .line_height(px(DETAIL.1))
        .text_color(theme::text_soft())
        .child(text.into())
}

pub trait Shorten: Styled + Sized {
    /// Cuts out the middle of a name that does not fit: `web-1 to web-9` differ at the end, and
    /// files have their kind there.
    fn shorten(self) -> Self {
        self.overflow_hidden().whitespace_nowrap().text_ellipsis_middle()
    }
}

impl Shorten for Div {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortens_names_to_two_characters() {
        for (name, short) in [
            ("home server", "HS"),
            ("web-1", "W1"),
            ("shop", "SH"),
            ("client portal 2", "CP"),
            ("x", "X"),
            ("7", "7"),
            ("deploy@10.0.4.11", "D1"),
            ("(old) žižkov", "OŽ"),
            ("---", ""),
            ("", ""),
        ] {
            assert_eq!(initials(name), short, "{name}");
        }
    }
}
