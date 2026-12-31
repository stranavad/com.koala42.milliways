//! Settings of this computer. Everything takes effect at once.

use alacritty_terminal::vte::ansi::NamedColor;
use gpui::{
    AnyElement, App, Context, Div, Entity, FocusHandle, Focusable, FontWeight, SharedString,
    Window, div, prelude::*, px,
};

use crate::actions::Action;
use crate::module::{PageView, Room, ToolView, in_panel};
use crate::settings::{self, Settings, TEXT_SIZES};
use crate::terminal::draw::{LINE_HEIGHT, palette};
use crate::ui::icons::koala;
use crate::ui::menu::{Chosen, Item, Select};
use crate::ui::theme;
use crate::ui::widgets::{
    MONO, clickable, detail, error_text, label, page_body, page_header, quiet_text, section,
    stepper, switch,
};
use crate::ui::words;

pub struct SettingsPage {
    focus: FocusHandle,
    font: Entity<Select>,
    /// The font that comes with the app, then those of the system.
    fonts: Vec<SharedString>,
    error: Option<SharedString>,
}

impl Focusable for SettingsPage {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl SettingsPage {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut fonts = vec![SharedString::from(MONO)];
        fonts.extend(monospaced(window));
        let font = cx.new(|cx| Select::new("No other font was found.", cx).width(240.));
        cx.subscribe(&font, |this, _, Chosen(item), cx| {
            let font = (*item > 0).then(|| this.fonts[*item].to_string());
            this.change(cx, |settings| settings.font = font);
        })
        .detach();
        let this = Self { focus: cx.focus_handle(), font, fonts, error: None };
        this.fill(cx);
        this
    }

    fn fill(&self, cx: &mut Context<Self>) {
        let items = self.fonts.iter().map(|font| Item::new(font.clone())).collect();
        let value = settings::get(cx).font_family();
        let chosen = self.fonts.iter().position(|font| *font == value);
        self.font.update(cx, |select, cx| select.set(items, chosen, value, false, cx));
    }

    fn change(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Settings)) {
        self.error = settings::change(cx, change).err().map(|e| words::error(&e));
        self.fill(cx);
        cx.notify();
    }

    fn accents(&self, cx: &mut Context<Self>) -> Div {
        let chosen = settings::get(cx).accent_color();
        div().flex().gap_2().children(theme::ACCENTS.iter().enumerate().map(
            |(i, (name, color))| {
                let on = *color == chosen;
                clickable(("accent", i))
                    .flex()
                    .flex_1()
                    .flex_col()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .py_3()
                    .rounded(px(9.))
                    .border(px(1.5))
                    .border_color(if on { theme::accent() } else { theme::raised() })
                    .bg(if on { theme::selected() } else { theme::raised() })
                    .hover(|d| d.bg(theme::selected()))
                    .child(div().size(px(24.)).rounded_full().bg(gpui::rgb(*color)))
                    .child(div().max_w_full().truncate().child(*name))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.change(cx, |settings| settings.set_accent(*color))
                    }))
            },
        ))
    }

    fn preview(&self, cx: &Context<Self>) -> Div {
        let settings = settings::get(cx);
        let size = settings.text_size;
        let (green, blue) = (palette(NamedColor::Green), palette(NamedColor::Blue));
        div()
            .flex()
            .items_center()
            .overflow_hidden()
            .whitespace_nowrap()
            // The rows below stay where they are while the text changes its size.
            .h(px(60.))
            .px_4()
            .rounded(px(9.))
            .bg(theme::window())
            .font_family(settings.font_family())
            .text_size(px(size))
            .line_height(px((size * LINE_HEIGHT).round()))
            .child(div().text_color(green).child("deploy@web-1"))
            .child(":")
            .child(div().text_color(blue).child("/srv/www"))
            .child("$ docker compose ps")
            .child(
                div()
                    .flex_none()
                    .ml(px(size * 0.6))
                    .w(px(size * 0.6))
                    .h(px(size * 1.3))
                    .bg(theme::accent()),
            )
    }
}

/// One setting: name, what it does, and its control on the right.
fn row(name: &'static str, about: impl Into<SharedString>, control: impl IntoElement) -> Div {
    let about = about.into();
    div()
        .flex()
        .items_center()
        .gap(px(24.))
        .min_h(px(64.))
        .border_t_1()
        .border_color(theme::control())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(label(name))
                .when(!about.is_empty(), |d| d.child(detail(about))),
        )
        .child(div().flex_none().child(control))
}

/// Fonts of the system in which all letters are equally wide.
fn monospaced(window: &Window) -> Vec<SharedString> {
    let text = window.text_system();
    let size = px(20.);
    let mut names = text.all_font_names();
    names.sort_by_key(|name| name.to_lowercase());
    names.dedup();
    // Asking every font would load it, which takes long, so the name decides first.
    let known = |name: &String| {
        let lower = name.to_lowercase();
        !name.starts_with('.')
            && name != MONO
            && ["mono", "code", "menlo", "consol", "courier", "terminal", "fixed", "hack"]
                .iter()
                .any(|word| lower.contains(word))
    };
    let even = |name: &String| {
        let id = text.resolve_font(&gpui::font(SharedString::from(name.clone())));
        let width = |c| text.advance(id, size, c).map(|s| s.width).ok();
        width('i').is_some() && width('i') == width('W')
    };
    names.into_iter().filter(known).filter(even).map(Into::into).collect()
}

impl Render for SettingsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = settings::get(cx).clone();
        let (larger, smaller) = (Action::LargerText.keys(), Action::SmallerText.keys());
        let zoom = format!("Also with {larger} and {smaller}");
        let list = Action::ShowList.keys();
        let hides = format!("Off: it hides while you work, {list} brings it back");
        let size = settings.text_size;
        let limits = (size > *TEXT_SIZES.start(), size < *TEXT_SIZES.end());
        let view = cx.weak_entity();
        let part = |title: &'static str| div().flex().flex_col().child(section(title).mb(px(12.)));
        div()
            .size_full()
            .flex()
            .flex_col()
            .track_focus(&self.focus)
            .child(page_header("Settings", "Kept on this computer.", []))
            .child(
                page_body("settings").child(
                    div()
                        .max_w(px(760.))
                        .flex()
                        .flex_col()
                        .gap(px(32.))
                        .child(
                            part("Accent color").child(self.accents(cx)).child(
                                detail(
                                    "Used for the main button, the selected session, switches and \
                                 the cursor. Server colors and warnings stay the same.",
                                )
                                .mt(px(10.)),
                            ),
                        )
                        .child(
                            part("Terminal")
                                .child(self.preview(cx).mb(px(14.)))
                                .child(row(
                                    "Text size",
                                    zoom,
                                    stepper(
                                        "size",
                                        format!("{size:.0} px"),
                                        limits,
                                        move |by, _, cx| {
                                            let _ = view.update(cx, |this, cx| {
                                                this.change(cx, |s| s.text_size += by)
                                            });
                                        },
                                    ),
                                ))
                                .child(row("Font", "", self.font.clone())),
                        )
                        .child(
                            part("Server list")
                                .child(row(
                                    "Show addresses",
                                    "The second line under each server",
                                    switch(
                                        "addresses",
                                        settings.show_addresses,
                                        cx.listener(|this, _, _, cx| {
                                            this.change(cx, |s| {
                                                s.show_addresses = !s.show_addresses
                                            })
                                        }),
                                    ),
                                ))
                                .child(row(
                                    "Keep the list visible",
                                    hides,
                                    switch(
                                        "keep",
                                        settings.keep_list,
                                        cx.listener(|this, _, _, cx| {
                                            this.change(cx, |s| s.keep_list = !s.keep_list)
                                        }),
                                    ),
                                )),
                        )
                        .children(self.error.clone().map(error_text))
                        .child(
                            div().flex().items_center().gap_3().child(koala(28.)).child(
                                quiet_text("Milliways, made by Koala42")
                                    .font_weight(FontWeight::NORMAL),
                            ),
                        ),
                ),
            )
    }
}

impl PageView for Entity<SettingsPage> {
    fn focus(&self, cx: &App) -> FocusHandle {
        self.focus_handle(cx)
    }

    fn draw(&self, _: Room, _: &mut App) -> AnyElement {
        in_panel(self)
    }
}

impl ToolView for Entity<SettingsPage> {}
