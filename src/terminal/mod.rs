//! A terminal: draws the screen, turns input into session commands and says what is wrong.

pub mod draw;
mod input;
pub mod keys;
pub mod panes;
pub mod screen;

use std::sync::Arc;
use std::time::{Duration, Instant};

use alacritty_terminal::index::{Point as GridPoint, Side};
use gpui::{
    App, ClipboardItem, Context, Div, ElementInputHandler, Entity, EventEmitter, FocusHandle,
    Focusable, Font, MouseButton, Pixels, Point, SharedString, Size, Task, Window, canvas, div,
    font, point, prelude::*, px, size,
};
use tokio::sync::mpsc;

use self::draw::paint;
use self::input::Pressed;
use crate::connection::{Status, is_cancelled};
use crate::core::ssh::{self, Command, Event, Plan, PtySize, Services};
use crate::login::{Login, LoginEvent, SavePassword};
use crate::terminal::screen::{Effect, GridSize, Screen};
use crate::ui::theme;
use crate::ui::widgets::{MONO, button, pane_message};
use crate::ui::words::capitalize;
use crate::{servers, settings, tasks};

/// How long to wait for a closed connection to give its exit node back.
const HANDOVER: Duration = Duration::from_secs(8);

enum State {
    Connecting,
    Connected,
    Reconnecting {
        reason: String,
        next: Option<Instant>,
    },
    /// With what went wrong, if something did.
    Closed(Option<SharedString>),
}

pub enum TerminalEvent {
    Save(SavePassword),
    /// The user gave up, so the pane is not needed.
    Close,
    /// Another exit node is in use. The answer is [`TerminalView::set_rivals`].
    FindRivals,
    /// Close these and connect.
    CloseRivals,
}

impl EventEmitter<TerminalEvent> for TerminalView {}

/// Why the exit node cannot be switched.
struct Busy {
    wanted: String,
    used: String,
    /// Names of the servers connected through the other one.
    rivals: Vec<SharedString>,
}

pub struct TerminalView {
    /// Of the text and everything shown instead of it.
    area: FocusHandle,
    focus: FocusHandle,
    plan: Plan,
    services: Arc<dyn Services>,
    screen: Screen,
    state: State,
    login: Entity<Login>,
    /// There is text of an earlier connection to keep in sight.
    was_connected: bool,
    busy: Option<Busy>,
    /// Until then another exit node still in use is waited for.
    handover: Option<Instant>,
    /// The node was still in use when it was last tried.
    in_the_way: bool,
    /// Another pane beside it is the current one.
    dimmed: bool,
    /// Redraws while waiting to reconnect.
    ticking: Option<Task<()>>,
    /// Listens to the current session, or waits to start the next one. A new one ends it, so that
    /// nothing of an older session arrives any more.
    session: Option<Task<()>>,
    /// Shows an unfinished update of the screen at its deadline.
    unfinished: Option<(Instant, Task<()>)>,
    commands: Option<mpsc::UnboundedSender<Command>>,
    title: String,
    name: String,
    font: Font,
    font_size: Pixels,
    cell: Size<Pixels>,
    origin: Point<Pixels>,
    /// Text being composed by an input method, not sent yet.
    marked: Option<String>,
    /// Where the end of the selection was dragged to last.
    selecting: Option<(GridPoint, Side)>,
    pressed: Pressed,
    last_mouse_cell: Option<GridPoint<usize>>,
    scroll_rest: f32,
}

impl Focusable for TerminalView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if self.shows_login(cx) { self.login.focus_handle(cx) } else { self.focus.clone() }
    }
}

impl TerminalView {
    pub fn new(
        name: String,
        plan: Plan,
        services: Arc<dyn Services>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        let login = cx.new(|cx| Login::new(name.clone(), plan.clone(), cx));
        cx.observe(&login, |_, _, cx| cx.notify()).detach();
        cx.subscribe_in(&login, window, |this, _, event, window, cx| match event {
            LoginEvent::Retry => this.connect(window, cx),
            LoginEvent::Cancel if this.was_connected => this.stop(cx),
            LoginEvent::Cancel => cx.emit(TerminalEvent::Close),
        })
        .detach();
        // Redraw the cursor when the window gains or loses focus.
        cx.observe_window_activation(window, |_, _, cx| cx.notify()).detach();
        Self {
            area: cx.focus_handle(),
            focus,
            login,
            was_connected: false,
            busy: None,
            handover: None,
            in_the_way: false,
            dimmed: false,
            plan,
            services,
            screen: Screen::new(GridSize { cols: 80, rows: 24 }),
            state: State::Closed(None),
            ticking: None,
            session: None,
            unfinished: None,
            commands: None,
            title: name.clone(),
            name,
            font: font(MONO),
            font_size: px(settings::get(cx).text_size),
            cell: size(px(8.), px(16.)),
            origin: point(px(0.), px(0.)),
            marked: None,
            selecting: None,
            pressed: Pressed::default(),
            last_mouse_cell: None,
            scroll_rest: 0.,
        }
    }

    pub fn name(&self) -> SharedString {
        self.name.clone().into()
    }

    /// What the remote program calls the window, by default the name.
    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn status(&self) -> Status {
        match self.state {
            State::Connected => Status::Connected,
            State::Closed(_) => Status::Closed,
            _ => Status::Waiting,
        }
    }

    /// Contains the focus whenever this terminal has it.
    pub fn area(&self) -> FocusHandle {
        self.area.clone()
    }

    #[cfg(test)]
    pub fn screen_text(&self) -> String {
        self.screen.text()
    }

    /// Whether a question waits for an answer.
    pub fn needs_you(&self, cx: &App) -> bool {
        self.login.read(cx).has_question()
    }

    /// Connecting for so short that nothing is said about it yet.
    pub fn is_quick(&self, cx: &App) -> bool {
        self.is_connecting() && !self.was_connected && !self.login.read(cx).is_visible()
    }

    pub fn is_connecting(&self) -> bool {
        matches!(self.state, State::Connecting)
    }

    /// Whether the steps or a question take the place of the text.
    pub fn shows_login(&self, cx: &App) -> bool {
        !self.was_connected && self.busy.is_none() && !matches!(self.state, State::Connected)
            || self.login.read(cx).shows_question()
    }

    pub fn set_dimmed(&mut self, dimmed: bool, cx: &mut Context<Self>) {
        if self.dimmed != dimmed {
            self.dimmed = dimmed;
            cx.notify();
        }
    }

    /// What it is connected to, for opening another pane like it.
    pub fn plan(&self) -> &Plan {
        &self.plan
    }

    pub fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut session = ssh::start(self.plan.clone(), self.services.clone(), self.pty_size());
        self.commands = Some(session.commands);
        self.state = State::Connecting;
        self.busy = None;
        self.login.update(cx, |login, cx| login.start(cx));
        self.keep_focus(window, cx);
        self.session = Some(cx.spawn_in(window, async move |this, cx| {
            while let Some(first) = session.events.recv().await {
                let updated = this.update_in(cx, |view, window, cx| {
                    view.handle_event(first, window, cx);
                    // Take what is already queued, so a burst costs one redraw.
                    for _ in 0..64 {
                        let Ok(event) = session.events.try_recv() else { break };
                        view.handle_event(event, window, cx);
                    }
                    view.watch_sync(cx);
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
            }
        }));
        cx.notify();
    }

    /// Also right after the focus moved here, before anything is drawn again.
    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus.is_focused(window)
            || self.login.focus_handle(cx).is_focused(window)
            || self.area.contains_focused(window, cx)
    }

    /// After what is shown has changed: the keys go there, if they went to this terminal.
    fn keep_focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_focus(window, cx) {
            self.focus_handle(cx).focus(window, cx);
        }
    }

    fn handle_event(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            Event::Data(bytes) => {
                let effects = self.screen.feed(&bytes);
                self.apply(effects, cx);
            }
            Event::Login(ssh::LoginEvent::ExitNodeBusy { .. }) if self.is_taking_over() => {
                self.in_the_way = true
            }
            Event::Login(ssh::LoginEvent::ExitNodeBusy { wanted, used }) => {
                self.busy = Some(Busy { wanted, used, rivals: vec![] });
                cx.emit(TerminalEvent::FindRivals);
            }
            Event::Login(event) => {
                // The first question of a reconnect takes the place of the text.
                let had_focus = self.has_focus(window, cx);
                let save = self.login.update(cx, |login, cx| login.handle(event, window, cx));
                if let Some(save) = save {
                    cx.emit(TerminalEvent::Save(save));
                }
                if had_focus {
                    self.focus_handle(cx).focus(window, cx);
                }
            }
            Event::Reconnecting { reason, next } => {
                if let State::Connected = self.state {
                    self.reset_modes();
                }
                self.ticking = next.map(|_| self.tick(cx));
                self.state = State::Reconnecting { reason, next };
            }
            Event::Connected => {
                self.state = State::Connected;
                self.was_connected = true;
                (self.busy, self.handover) = (None, None);
                let had_focus = self.has_focus(window, cx);
                self.login.update(cx, |login, cx| login.done(cx));
                if had_focus {
                    self.focus.focus(window, cx);
                }
            }
            Event::Closed(result) => self.closed(result, window, cx),
        }
    }

    fn closed(&mut self, result: Result<(), String>, window: &mut Window, cx: &mut Context<Self>) {
        self.commands = None;
        self.ticking = None;
        // Before the login changes what has it.
        let had_focus = self.has_focus(window, cx);
        if std::mem::take(&mut self.in_the_way) {
            self.state = State::Connecting;
            self.session = Some(cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(300)).await;
                let _ = this.update_in(cx, |this, window, cx| this.connect(window, cx));
            }));
            return;
        }
        if self.was_connected {
            self.reset_modes();
        }
        // The user ended it, so there is nothing to explain.
        let problem = result.err().filter(|e| !is_cancelled(e)).map(SharedString::from);
        if self.was_connected || self.busy.is_some() {
            self.login.update(cx, |login, cx| login.done(cx));
        } else {
            let reason = problem.clone().unwrap_or("The server closed the connection.".into());
            self.login.update(cx, |login, cx| login.fail(reason, cx));
        }
        self.state = State::Closed(problem);
        if had_focus {
            self.focus_handle(cx).focus(window, cx);
        }
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.command(Command::Stop);
        cx.notify();
    }

    /// Who uses the other exit node.
    pub fn set_rivals(&mut self, rivals: Vec<SharedString>, cx: &mut Context<Self>) {
        if let Some(busy) = &mut self.busy {
            busy.rivals = rivals;
            cx.notify();
        }
    }

    fn is_taking_over(&self) -> bool {
        self.handover.is_some_and(|until| Instant::now() < until)
    }

    /// Connects once the closed connections have given their exit node back.
    pub fn take_over(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.handover = Some(Instant::now() + HANDOVER);
        self.connect(window, cx);
    }

    /// The exit node it holds or waits for.
    pub fn exit_node(&self) -> Option<&String> {
        servers::exit_node(&self.plan).filter(|_| !matches!(self.state, State::Closed(_)))
    }

    /// Leaves whatever modes a full-screen program had set.
    fn reset_modes(&mut self) {
        self.pressed = Pressed::default();
        self.print("\x1b[?1049l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?2004l\x1b[?25h\x1b[0m\r\n");
    }

    /// Keeps the countdown moving.
    fn tick(&self, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(500)).await;
                let waiting = this.update(cx, |view, cx| {
                    cx.notify();
                    matches!(view.state, State::Reconnecting { next: Some(_), .. })
                });
                if !matches!(waiting, Ok(true)) {
                    break;
                }
            }
        })
    }

    fn command(&self, command: Command) {
        if let Some(commands) = &self.commands {
            let _ = commands.send(command);
        }
    }

    fn apply(&mut self, effects: Vec<Effect>, cx: &mut Context<Self>) {
        for effect in effects {
            match effect {
                Effect::Reply(bytes) => self.send(bytes),
                Effect::SetClipboard(text) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(text))
                }
                Effect::SetTitle(title) => self.title = title.unwrap_or_else(|| self.name.clone()),
            }
        }
    }

    /// Shows an unfinished synchronized update once its deadline passes.
    fn watch_sync(&mut self, cx: &mut Context<Self>) {
        let deadline = self.screen.sync_deadline();
        if deadline == self.unfinished.as_ref().map(|(deadline, _)| *deadline) {
            return;
        }
        self.unfinished = deadline.map(|deadline| {
            let wait = deadline.saturating_duration_since(Instant::now());
            let showing = tasks::after(wait, cx, |view, cx| {
                let effects = view.screen.end_sync();
                view.apply(effects, cx);
                cx.notify();
            });
            (deadline, showing)
        });
    }

    fn print(&mut self, text: &str) {
        // Local text never contains queries, so there are no effects to handle.
        self.screen.feed(text.as_bytes());
    }

    fn send(&self, bytes: Vec<u8>) {
        if let (State::Connected, Some(commands)) = (&self.state, &self.commands) {
            let _ = commands.send(Command::Input(bytes));
        }
    }

    fn pty_size(&self) -> PtySize {
        let GridSize { cols, rows } = self.screen.size();
        PtySize {
            cols: cols as u32,
            rows: rows as u32,
            width_px: (cols as f32 * f32::from(self.cell.width)) as u32,
            height_px: (rows as f32 * f32::from(self.cell.height)) as u32,
        }
    }
}

impl TerminalView {
    /// What the user should know or decide, below the text.
    fn message(&self, cx: &mut Context<Self>) -> Option<Div> {
        let again = |label: &'static str| {
            button("again", label)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.focus.focus(window, cx);
                    match this.state {
                        State::Reconnecting { .. } => this.command(Command::Retry),
                        _ => this.connect(window, cx),
                    }
                }))
                .into_any_element()
        };
        let close = |label: &'static str| {
            button("close", label)
                .on_click(cx.listener(|_, _, _, cx| cx.emit(TerminalEvent::Close)))
                .into_any_element()
        };
        if let Some(Busy { wanted, used, rivals }) = &self.busy {
            let names = match &rivals[..] {
                [] => "another connection".to_string(),
                [one] => one.to_string(),
                [one, rest @ ..] => format!("{one} and {} more", rest.len()),
            };
            let verb = if rivals.len() > 1 { "are" } else { "is" };
            let more = format!(
                "{} needs {wanted}, but {names} {verb} connected through {used}. This computer \
                 can use only one at a time.",
                self.name
            );
            let act = if rivals.is_empty() {
                again("Try again ↵")
            } else {
                button("take-over", format!("Close {names} and connect"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.focus.focus(window, cx);
                        cx.emit(TerminalEvent::CloseRivals)
                    }))
                    .into_any_element()
            };
            let title = "Another exit node is in use";
            return Some(pane_message(theme::attention(), title, more, [act, close("Cancel")]));
        }
        if !self.was_connected {
            return None;
        }
        Some(match &self.state {
            State::Connected => return None,
            State::Connecting => pane_message(
                theme::attention(),
                "Connecting again ...",
                "Nothing in this window is lost.",
                [close("Close")],
            ),
            State::Reconnecting { reason, next } => {
                let when = next.map(|next| {
                    let left = next.saturating_duration_since(Instant::now()).as_secs() + 1;
                    format!("in {left} second{}", if left == 1 { "" } else { "s" })
                });
                let when = when.unwrap_or("now".into());
                let reason = match reason.as_str() {
                    "connection lost" => "The server may be restarting".to_string(),
                    reason => capitalize(reason),
                };
                let stop = button("stop", "Stop trying")
                    .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
                    .into_any_element();
                pane_message(
                    theme::attention(),
                    format!("Connection lost. Trying again {when}."),
                    format!(
                        "{reason}. Milliways keeps trying for 15 minutes; nothing in this window \
                         is lost."
                    ),
                    [again("Try now ↵"), stop],
                )
            }
            State::Closed(None) => pane_message(
                theme::text_quiet(),
                "Disconnected",
                "The text stays here until you close it.",
                [again("Connect again ↵"), close("Close")],
            ),
            State::Closed(Some(reason)) => pane_message(
                theme::danger(),
                "Not connected",
                capitalize(reason),
                [again("Connect again ↵"), close("Close")],
            ),
        })
    }
}

impl Render for TerminalView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = div().size_full().track_focus(&self.area);
        if self.shows_login(cx) {
            return root.child(self.login.clone());
        }
        let view = cx.entity();
        let paint_view = view.clone();
        let focus = self.focus.clone();
        let mut text = div()
            .flex_1()
            .min_h_0()
            .px_4()
            .pt(px(6.))
            .pb_4()
            .cursor_text()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_scroll(cx.listener(Self::scroll));
        for button in [MouseButton::Left, MouseButton::Middle, MouseButton::Right] {
            text = text
                .on_mouse_down(button, cx.listener(Self::mouse_down))
                .on_mouse_up(button, cx.listener(Self::mouse_up))
                .on_mouse_up_out(button, cx.listener(Self::mouse_up));
        }
        let text = text.child(
            canvas(
                move |bounds, window, cx| {
                    view.update(cx, |view, cx| view.layout(bounds, window, cx))
                },
                move |bounds, frame, window, cx| {
                    let line_height = paint_view.read(cx).cell.height;
                    window.handle_input(&focus, ElementInputHandler::new(bounds, paint_view), cx);
                    paint(frame, line_height, window, cx);
                },
            )
            .size_full(),
        );
        let message = self.message(cx).map(|message| message.mx(px(8.)).mb(px(8.)));
        root.flex().flex_col().child(text).children(message)
    }
}
