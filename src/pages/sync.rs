//! Page for syncing with another computer of the user over Tailscale.

use std::net::IpAddr;
use std::sync::Arc;

use gpui::{
    AnyElement, App, Context, Div, Entity, FocusHandle, Focusable, FontWeight, KeyDownEvent,
    SharedString, Task, Window, div, prelude::*, px,
};

use crate::app::Services;
use crate::core::ssh::runtime;
use crate::core::sync::{self, Changes, Counts, Event, Outcome, Summary};
use crate::core::tailscale::Peer;
use crate::module::{PageView, Room, ToolView, in_panel};
use crate::tasks;
use crate::ui::icons::Icon;
use crate::ui::text_field::{Submitted, TextField};
use crate::ui::theme;
use crate::ui::widgets::{
    MONO, button, detail, error_text, main_button, page_body, page_header, quiet_text, section,
    strong,
};
use crate::ui::words::{self, capitalize, plural};

/// Listens for the other computer for as long as it exists.
pub struct SyncPage {
    focus: FocusHandle,
    services: Arc<Services>,
    /// `None` until they are known.
    peers: Option<Vec<Peer>>,
    /// Code to type on the other computer.
    code: Option<String>,
    /// The device being paired with, and the field for its code.
    pairing: Option<(Peer, Entity<TextField>)>,
    /// Name of the computer synced with.
    other: Option<String>,
    status: Option<SharedString>,
    /// The status is about the result.
    done: bool,
    /// Loading takes long enough to say so.
    slow: bool,
    error: Option<SharedString>,
    listening: Option<Task<()>>,
    /// Dropping it cancels.
    syncing: Option<Task<()>>,
}

impl Focusable for SyncPage {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.pairing {
            Some((_, field)) => field.focus_handle(cx),
            None => self.focus.clone(),
        }
    }
}

impl SyncPage {
    pub fn new(services: Arc<Services>, cx: &mut Context<Self>) -> Self {
        let loading = runtime().spawn(services.tailscale.clone().devices());
        tasks::when_done(loading, cx, |this: &mut Self, peers, cx| {
            match peers {
                Ok(peers) => this.start(peers, cx),
                Err(e) => this.error = Some(words::error(&e)),
            }
            cx.notify();
        })
        .detach();
        tasks::after(tasks::SLOW, cx, |this, cx| {
            this.slow = true;
            cx.notify();
        })
        .detach();
        Self {
            focus: cx.focus_handle(),
            services,
            peers: None,
            other: None,
            done: false,
            slow: false,
            code: None,
            pairing: None,
            status: None,
            error: None,
            listening: None,
            syncing: None,
        }
    }

    fn start(&mut self, peers: Vec<Peer>, cx: &mut Context<Self>) {
        let own = peers.iter().find(|p| p.is_self).and_then(address);
        let mut others: Vec<Peer> = peers
            .into_iter()
            .filter(|p| !p.is_self && p.online && matches!(p.os.as_str(), "macOS" | "linux"))
            .collect();
        // Tagged devices belong to no user but may still be the user's.
        others.sort_by_key(|p| !p.same_user);
        self.peers = Some(others);
        let Some(own) = own else {
            self.error = Some("This computer has no Tailscale address.".into());
            return;
        };
        let mut events = sync::listen(own, self.services.vault.clone());
        self.listening = Some(cx.spawn(async move |this, cx| {
            while let Some(event) = events.recv().await {
                let updated = this.update(cx, |this, cx| {
                    this.handle(event);
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
            }
        }));
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::Code(code) => self.code = Some(code),
            Event::Connected(ip) => {
                let peers = self.peers.iter().flatten();
                let peer = peers.into_iter().find(|p| p.ips.contains(&ip.to_string()));
                let name = peer.map_or(ip.to_string(), |p| p.name.clone());
                self.error = None;
                self.done = false;
                self.status = Some(format!("{name} is connecting ...").into());
                self.other = Some(name);
            }
            Event::NeedsCode => {
                self.status = Some("Type the code from above on the other computer.".into())
            }
            Event::Paired => self.status = Some("Paired. Syncing ...".into()),
            Event::Synced(summary) => self.finish(&summary),
            Event::Error(e) => {
                self.status = None;
                self.error = Some(capitalize(&e).into());
            }
        }
    }

    fn finish(&mut self, summary: &Summary) {
        let other = self.other.as_deref().unwrap_or("the other computer");
        self.status = Some(describe(summary, other).into());
        self.done = true;
        let problem = |place, changes: &Changes| {
            let error = changes.keychain_error.as_ref()?;
            Some(format!("Passwords were not synced {place}: {error}"))
        };
        self.error = problem("on this computer", &summary.here)
            .or_else(|| problem("on the other computer", &summary.there))
            .map(Into::into);
    }

    fn sync(
        &mut self,
        peer: Peer,
        code: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ip) = address(&peer) else { return };
        self.error = None;
        self.done = false;
        self.other = Some(peer.name.clone());
        self.status = Some(format!("Syncing with {} ...", peer.name).into());
        let result = sync::sync_with(ip, code, self.services.vault.clone());
        self.syncing = Some(cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = result.await else { return };
            let _ = this.update_in(cx, |this, window, cx| {
                this.syncing = None;
                this.status = None;
                match result {
                    Ok(Outcome::Synced(summary)) => {
                        if this.pairing.take().is_some() {
                            this.focus.focus(window, cx);
                        }
                        this.finish(&summary);
                    }
                    Ok(Outcome::NeedsCode) => this.ask_code(peer, window, cx),
                    Ok(Outcome::WrongCode) => {
                        this.error = Some(
                            "This is not the code. Look at the other computer’s screen again."
                                .into(),
                        )
                    }
                    Err(e) => this.error = Some(words::error(&e)),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn ask_code(&mut self, peer: Peer, window: &mut Window, cx: &mut Context<Self>) {
        let field = cx.new(|cx| TextField::new("1234 5678", cx).mono());
        cx.subscribe_in(&field, window, |this, _, _: &Submitted, window, cx| {
            this.submit_code(window, cx)
        })
        .detach();
        field.focus_handle(cx).focus(window, cx);
        self.pairing = Some((peer, field));
    }

    fn submit_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A second try would cancel one that may have used up the code.
        if self.syncing.is_some() {
            return;
        }
        if let Some((peer, field)) = &self.pairing {
            let code = field.read(cx).text().to_string();
            self.sync(peer.clone(), Some(code), window, cx);
        }
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pairing = None;
        self.syncing = None;
        self.status = None;
        self.error = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Otherwise it leaves the page.
        if event.keystroke.key == "escape" && (self.pairing.is_some() || self.syncing.is_some()) {
            self.cancel(window, cx);
            cx.stop_propagation();
        }
    }
}

impl SyncPage {
    fn steps(&self) -> Div {
        let card = || div().flex_1().min_w_0().p(px(18.)).rounded(px(10.)).bg(theme::raised());
        // Its place is there before the code is.
        let code = self.code.as_ref().map_or(String::new(), |code| {
            let (a, b) = code.split_at(code.len() / 2);
            format!("{a} {b}")
        });
        div()
            .flex()
            .gap(px(10.))
            .child(
                card()
                    .child(strong("1. Open this page on both computers"))
                    .child(quiet_text("Then press Sync on one of them.").mt_1()),
            )
            .child(
                card().child(strong("2. The first time, type this code there")).child(
                    div()
                        .mt_2()
                        .h(px(34.))
                        .font_family(MONO)
                        .text_size(px(28.))
                        .line_height(px(34.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(SharedString::from(code)),
                ),
            )
    }

    fn computer(&self, i: usize, peer: &Peer, cx: &mut Context<Self>) -> Div {
        let busy = self.syncing.is_some();
        let asked = self.pairing.as_ref().filter(|(p, _)| p.id == peer.id);
        let target = peer.clone();
        let system = if peer.os == "linux" { "Linux" } else { peer.os.as_str() };
        let about = if asked.is_some() {
            format!("Type the code that {} shows", peer.name)
        } else {
            system.to_string()
        };
        let row = div()
            .flex()
            .items_center()
            .gap(px(14.))
            .h(px(60.))
            .px(px(14.))
            .rounded(px(9.))
            .bg(theme::raised())
            .child(Icon::Laptop.draw(16., theme::text_quiet()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .truncate()
                            .child(SharedString::from(peer.name.clone())),
                    )
                    .child(detail(about).truncate()),
            );
        match asked {
            Some((_, field)) => row
                .child(div().flex_none().w(px(130.)).child(field.clone()))
                .child(
                    main_button("pair", "Pair and sync")
                        .enabled(!busy)
                        .on_click(cx.listener(|this, _, window, cx| this.submit_code(window, cx))),
                )
                .child(
                    button("cancel", "Cancel")
                        .on_click(cx.listener(|this, _, window, cx| this.cancel(window, cx))),
                ),
            None => row.child(
                button(("sync", i), "Sync").enabled(!busy && self.pairing.is_none()).on_click(
                    cx.listener(move |this, _, window, cx| {
                        this.sync(target.clone(), None, window, cx)
                    }),
                ),
            ),
        }
    }
}

impl Render for SyncPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let peers = self.peers.clone();
        let list =
            match &peers {
                None if self.error.is_some() || !self.slow => None,
                None => Some(quiet_text("Looking for computers ...")),
                Some(peers) if peers.is_empty() => {
                    Some(quiet_text("No other computer of your tailnet is online."))
                }
                Some(peers) => Some(div().flex().flex_col().gap(px(6.)).children(
                    peers.iter().enumerate().map(|(i, peer)| self.computer(i, peer, cx)),
                )),
            };
        let status = self.status.clone().map(|text| {
            let done = self.done;
            div()
                .flex()
                .gap(px(10.))
                .when(done, |d| {
                    d.child(div().pt(px(1.)).child(Icon::Check.draw(16., theme::success())))
                })
                .child(div().flex_1().min_w_0().child(text))
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .child(page_header(
                "Sync with another computer",
                "Servers, snippets and saved passwords go directly over Tailscale, encrypted. \
                 Key files are never sent.",
                [],
            ))
            .child(
                page_body("sync").child(
                    div()
                        .max_w(px(760.))
                        .flex()
                        .flex_col()
                        .gap(px(28.))
                        .child(self.steps())
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_3()
                                .child(section("Computers online"))
                                .children(list),
                        )
                        .children(status)
                        .children(self.error.clone().map(error_text)),
                ),
            )
    }
}

/// Prefers IPv4, which both sides certainly have.
fn address(peer: &Peer) -> Option<IpAddr> {
    let mut ips: Vec<IpAddr> = peer.ips.iter().filter_map(|ip| ip.parse().ok()).collect();
    ips.sort_by_key(|ip| !ip.is_ipv4());
    ips.first().copied()
}

fn describe(summary: &Summary, other: &str) -> String {
    let got = |changes: &Changes| {
        let total = |c: &Counts| c.added + c.changed + c.deleted;
        let mut parts: Vec<String> = [
            (total(&changes.hosts), "server"),
            (total(&changes.snippets), "snippet"),
            (changes.passwords, "password"),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, what)| plural(count, what))
        .collect();
        let last = parts.pop().unwrap_or("nothing new".into());
        if parts.is_empty() { last } else { format!("{} and {last}", parts.join(", ")) }
    };
    let (here, there) = (got(&summary.here), got(&summary.there));
    format!("Synced with {other}. This computer got {here}; {other} got {there}.")
}

impl PageView for Entity<SyncPage> {
    fn focus(&self, cx: &App) -> FocusHandle {
        self.focus_handle(cx)
    }

    fn draw(&self, _: Room, _: &mut App) -> AnyElement {
        in_panel(self)
    }
}

impl ToolView for Entity<SyncPage> {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_each_computer_got() {
        let hosts = Counts { added: 1, changed: 1, ..Counts::default() };
        let here = Changes { hosts, passwords: 1, ..Changes::default() };
        let summary = Summary { here, there: Changes::default() };
        assert_eq!(
            describe(&summary, "studio"),
            "Synced with studio. This computer got 2 servers and 1 password; studio got nothing new."
        );
    }

    #[test]
    fn prefers_the_older_kind_of_address() {
        let peer = |ips: &[&str]| Peer {
            ips: ips.iter().map(|ip| ip.to_string()).collect(),
            ..Peer::default()
        };
        let v4 = peer(&["fd7a::1", "100.64.0.2"]);
        assert_eq!(address(&v4), "100.64.0.2".parse().ok());
        assert_eq!(address(&peer(&["fd7a::1"])), "fd7a::1".parse().ok());
        assert_eq!(address(&peer(&[])), None);
    }
}
