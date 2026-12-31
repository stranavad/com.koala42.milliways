//! What the window shows while nothing is open.

use std::sync::Arc;

use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    SharedString, Window, div, prelude::*, px,
};

use crate::actions::{Action, Do};
use crate::app::Services;
use crate::core::hosts::Host;
use crate::core::import;
use crate::core::ssh::{Target, runtime};
use crate::module::{ServerPage, Tool};
use crate::settings::{self, Recent};
use crate::tasks;
use crate::ui::icons::Icon;
use crate::ui::text_field::{Changed, Submitted, TextField};
use crate::ui::theme;
use crate::ui::widgets::{
    button, clickable, detail, error_text, list_heading, main_button, page_title, quiet,
    quiet_text, tile,
};
use crate::ui::words::{self, capitalize};

pub enum StartEvent {
    Do(Do),
    /// Servers were added to the list.
    Imported,
}

pub struct Start {
    services: Arc<Services>,
    focus: FocusHandle,
    address: Entity<TextField>,
    pub hosts: Vec<Host>,
    importing: bool,
    /// Result of the import.
    notice: Option<SharedString>,
    error: Option<SharedString>,
}

impl EventEmitter<StartEvent> for Start {}

impl Focusable for Start {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.address.focus_handle(cx)
    }
}

impl Start {
    pub fn new(services: Arc<Services>, cx: &mut Context<Self>) -> Self {
        let address =
            cx.new(|cx| TextField::new("Or type an address: user@host:port", cx).height(40.));
        cx.subscribe(&address, |this, _, _: &Submitted, cx| this.connect(cx)).detach();
        cx.subscribe(&address, |this, _, _: &Changed, cx| {
            this.error = None;
            cx.notify();
        })
        .detach();
        Self {
            services,
            focus: cx.focus_handle(),
            address,
            hosts: vec![],
            importing: false,
            notice: None,
            error: None,
        }
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        let text = self.address.read(cx).text().trim().to_string();
        if text.is_empty() {
            return;
        }
        match Target::parse(&text) {
            Ok(target) => {
                self.address.update(cx, |field, cx| field.set_text("", cx));
                cx.emit(StartEvent::Do(Do::Connect(target)));
            }
            Err(e) => self.error = Some(format!("{}.", words::error(&e)).into()),
        }
        cx.notify();
    }

    pub fn import(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.importing, true) {
            return;
        }
        let services = self.services.clone();
        let work = runtime().spawn_blocking(move || {
            import::import(services.ssh_config.as_deref(), &services.store)
        });
        tasks::when_done(work, cx, |this, result, cx| {
            this.importing = false;
            (this.notice, this.error) = (None, None);
            match result {
                Ok(summary) => {
                    let added = words::plural(summary.added.len(), "server");
                    let skipped = summary.skipped.len();
                    let mut lines = vec![format!("{added} added, {skipped} in the list already.")];
                    lines.extend(summary.warnings);
                    this.notice = Some(lines.join("\n").into());
                    cx.emit(StartEvent::Imported);
                }
                Err(e) => this.error = Some(words::error(&e)),
            }
            cx.notify();
        })
        .detach();
        cx.notify();
    }

    fn recent(&self, i: usize, recent: &Recent, cx: &mut Context<Self>) -> Option<AnyElement> {
        let ago = words::ago(recent.time());
        let host = self.hosts.iter().find(|host| host.id == recent.server);
        // The id of a server that was deleted says nothing.
        let target = match host {
            Some(_) => None,
            None if uuid::Uuid::try_parse(&recent.server).is_ok() => return None,
            None => Some(Target::parse(&recent.server).ok()?),
        };
        let name = host
            .map_or_else(|| crate::servers::address_name(&recent.server), |host| host.name.clone());
        let about = match host.map(|host| &host.group) {
            Some(Some(group)) => format!("{group}, {ago}"),
            Some(None) => capitalize(&ago),
            None => format!("Not in your list, {ago}"),
        };
        let act = |what: Do| {
            cx.listener(move |_: &mut Self, _: &gpui::ClickEvent, _, cx| {
                cx.emit(StartEvent::Do(what.clone()))
            })
        };
        let id = recent.server.clone();
        let terminal = match &target {
            Some(target) => Do::Connect(target.clone()),
            None => Do::Terminal(id.clone()),
        };
        Some(
            clickable(("recent", i))
                .flex()
                .items_center()
                .gap_3()
                .h(px(56.))
                .px_3()
                .rounded(px(8.))
                .bg(theme::raised())
                .hover(|d| d.bg(theme::selected()))
                .child(tile(&name, 30.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(div().font_weight(FontWeight::MEDIUM).truncate().child(name))
                        .child(detail(about).truncate()),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .child(
                            quiet(("terminal", i), Icon::Terminal, "Terminal")
                                .on_click(act(terminal.clone())),
                        )
                        .when(target.is_none(), |d| {
                            d.child(
                                quiet(("files", i), Icon::Folder, "Files")
                                    .on_click(act(Do::Page(ServerPage::Files, id.clone()))),
                            )
                            .child(
                                quiet(("ports", i), Icon::Ports, "Ports")
                                    .on_click(act(Do::Page(ServerPage::Ports, id))),
                            )
                        }),
                )
                .on_click(act(terminal))
                .into_any_element(),
        )
    }
}

impl Render for Start {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let recent = settings::get(cx).recent.clone();
        let recent: Vec<_> = recent
            .iter()
            .enumerate()
            .filter_map(|(i, recent)| self.recent(i, recent, cx))
            .collect();
        let has_servers = !self.hosts.is_empty();
        let hint = if has_servers {
            "Click a server on the left to open its terminal."
        } else {
            "Add your first server, or connect to an address."
        };
        let action = |action: Action| {
            cx.listener(move |_: &mut Self, _: &gpui::ClickEvent, _, cx| {
                cx.emit(StartEvent::Do(Do::Action(action.clone())))
            })
        };
        // In a low window the content moves up rather than out of sight.
        let top = (f32::from(window.viewport_size().height) * 0.2 - 10.).clamp(24., 170.);
        div().id("start").size_full().overflow_y_scroll().track_focus(&self.focus).child(
            div().flex().justify_center().px_6().pt(px(top)).pb_6().child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(24.))
                    .w(px(600.))
                    .max_w_full()
                    .child(
                        div()
                            .child(page_title("Nothing is open"))
                            .child(quiet_text(hint).mt(px(2.))),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(div().flex_1().min_w_0().child(self.address.clone()))
                                    .child(
                                        main_button("connect", "Connect").height(40.).on_click(
                                            cx.listener(|this, _, _, cx| this.connect(cx)),
                                        ),
                                    ),
                            )
                            .children(self.error.clone().map(error_text)),
                    )
                    .when(!recent.is_empty(), |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child(list_heading("Recent").mb_1())
                                .children(recent),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                button("new", "New server")
                                    .icon(Icon::Plus)
                                    .on_click(action(Action::NewServer)),
                            )
                            .child(
                                button("import", "Import from ~/.ssh/config")
                                    .enabled(!self.importing)
                                    .on_click(action(Action::Import)),
                            )
                            .child(
                                button("cloud", "Google Cloud")
                                    .icon(Icon::Cloud)
                                    .on_click(action(Action::Tool(Tool::Cloud))),
                            ),
                    )
                    .children(self.notice.clone().map(quiet_text)),
            ),
        )
    }
}
