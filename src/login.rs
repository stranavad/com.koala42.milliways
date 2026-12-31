//! What happens while connecting, step by step, with the questions that come up. Terminals, files
//! and ports show this in place of their contents.

mod steps;

use std::time::Duration;

use gpui::{
    AnyElement, App, ClipboardItem, Context, Div, Entity, EventEmitter, FocusHandle, Focusable,
    FontWeight, KeyDownEvent, SharedString, Task, Window, div, prelude::*, px,
};
use tokio::sync::oneshot;
use zeroize::Zeroizing;

use self::steps::{Kind, Progress, Steps};
use crate::connection::Link;
use crate::core::ssh::{LoginEvent as Event, Plan, Question};
use crate::tasks;
use crate::ui::icons::Icon;
use crate::ui::text_field::{Changed, Submitted, TextField};
use crate::ui::theme;
use crate::ui::widgets::{
    button, checkbox, code_box, detail, dialog_title, dot, label, main_button, page_title,
    quiet_text, ring, tile,
};
use crate::ui::words::capitalize;

/// Faster connections show nothing of this.
const PATIENCE: Duration = Duration::from_millis(400);

pub enum LoginEvent {
    Retry,
    /// The user does not want to connect any more.
    Cancel,
}

/// The typed password worked, and the user wants it saved.
#[derive(Clone)]
pub struct SavePassword {
    pub host_id: String,
    pub password: Zeroizing<String>,
}

struct Asked {
    question: Question,
    text: SharedString,
    field: Entity<TextField>,
    /// `None` once it is answered. Then it stays in sight until something follows.
    reply: Option<oneshot::Sender<String>>,
    /// Of an earlier answer.
    problem: Option<SharedString>,
}

pub struct Login {
    focus: FocusHandle,
    name: SharedString,
    plan: Plan,
    steps: Steps,
    /// About the current step.
    note: Option<SharedString>,
    asked: Option<Asked>,
    failed: Option<SharedString>,
    /// Enough time has passed to show the steps.
    visible: bool,
    waiting: Option<Task<()>>,
    save: bool,
    /// Passwords to save once they have worked.
    to_save: Vec<Zeroizing<String>>,
}

impl EventEmitter<LoginEvent> for Login {}

impl Focusable for Login {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.asked {
            Some(asked)
                if asked.reply.is_some() && !matches!(asked.question, Question::NewKey { .. }) =>
            {
                asked.field.focus_handle(cx)
            }
            _ => self.focus.clone(),
        }
    }
}

impl Login {
    pub fn new(name: impl Into<SharedString>, plan: Plan, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            focus: cx.focus_handle(),
            name: name.into(),
            steps: Steps::new(&plan),
            plan,
            note: None,
            asked: None,
            failed: None,
            visible: false,
            waiting: None,
            save: false,
            to_save: vec![],
        };
        this.start(cx);
        this
    }

    /// Forgets the last attempt.
    pub fn start(&mut self, cx: &mut Context<Self>) {
        self.steps = Steps::new(&self.plan);
        self.note = None;
        (self.asked, self.failed) = (None, None);
        // After a failure the steps are on the screen already and must not disappear.
        // Attempts in quick succession count as one.
        if self.waiting.is_none() {
            self.waiting = Some(tasks::after(PATIENCE, cx, |this, cx| {
                this.visible = true;
                cx.notify();
            }));
        }
        cx.notify();
    }

    pub fn has_question(&self) -> bool {
        self.asked.as_ref().is_some_and(|asked| asked.reply.is_some())
    }

    /// Also a question just answered.
    pub fn shows_question(&self) -> bool {
        self.asked.is_some()
    }

    pub fn has_failed(&self) -> bool {
        self.failed.is_some()
    }

    /// Whether there is anything to see yet.
    pub fn is_visible(&self) -> bool {
        self.visible || self.asked.is_some() || self.failed.is_some()
    }

    /// Takes an event of the connection. Returns whether a typed password that worked should be
    /// saved. Call [`Self::done`] after connecting.
    pub fn handle(
        &mut self,
        event: Event,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<SavePassword> {
        match event {
            Event::Step { step, through } => {
                self.note = None;
                if !self.has_question() && self.asked.take().is_some() {
                    // Nothing in between would only flash.
                    self.visible = true;
                }
                self.steps.go_to(step, through);
            }
            Event::Status(text) => self.note = Some(text.into()),
            Event::Prompt { question, text, secret, reply } => {
                self.ask(question, text, secret, reply, window, cx)
            }
            Event::OfferToSave { host_id, password } => {
                let wanted = self.to_save.iter().position(|p| *p == password)?;
                self.to_save.remove(wanted);
                return Some(SavePassword { host_id, password });
            }
            Event::ExitNodeBusy { .. } => {}
        }
        cx.notify();
        None
    }

    fn ask(
        &mut self,
        question: Question,
        text: String,
        secret: bool,
        reply: oneshot::Sender<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let changed_key = matches!(question, Question::ChangedKey { .. });
        let field = cx.new(|cx| {
            let field = TextField::new("", cx);
            match secret {
                true => field.secret(),
                false if changed_key => field.height(32.),
                false => field,
            }
        });
        cx.subscribe_in(&field, window, |this, _, _: &Submitted, window, cx| {
            this.answer(window, cx)
        })
        .detach();
        cx.subscribe(&field, |_, _, _: &Changed, cx| cx.notify()).detach();
        let was_here = self.focus.contains_focused(window, cx);
        let text = text.trim().trim_end_matches(':').to_string().into();
        let problem = self.note.take();
        self.asked = Some(Asked { question, text, field, reply: Some(reply), problem });
        if was_here {
            self.focus_handle(cx).focus(window, cx);
        }
    }

    fn answer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(asked) = self.asked.as_ref().filter(|asked| asked.reply.is_some()) else { return };
        let text = asked.field.read(cx).text().to_string();
        if matches!(asked.question, Question::ChangedKey { .. }) && text.trim() != Question::REPLACE
        {
            return;
        }
        if matches!(asked.question, Question::Password { .. }) && self.save {
            self.to_save.push(Zeroizing::new(text.clone()));
        }
        self.reply(text, window, cx);
    }

    fn reply(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(reply) = self.asked.as_mut().and_then(|asked| asked.reply.take()) {
            let _ = reply.send(text);
            self.focus.focus(window, cx);
            cx.notify();
        }
    }

    pub fn fail(&mut self, reason: impl AsRef<str>, cx: &mut Context<Self>) {
        self.asked = None;
        self.visible = true;
        self.failed = Some(capitalize(reason.as_ref()).into());
        cx.notify();
    }

    /// Connected, so nothing of this is needed until the next time.
    pub fn done(&mut self, cx: &mut Context<Self>) {
        (self.asked, self.failed, self.note, self.waiting) = (None, None, None, None);
        self.visible = false;
        cx.notify();
    }

    /// The attempt has ended. What went wrong stands here only if there is nothing else to show.
    pub fn ended(&mut self, link: &Link, has_contents: bool, cx: &mut Context<Self>) {
        match link {
            Link::Lost { reason, retrying: false } if !has_contents => self.fail(reason, cx),
            _ => self.done(cx),
        }
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        // Dropping the reply ends the attempt.
        self.asked = None;
        cx.emit(LoginEvent::Cancel);
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "enter" if self.failed.is_some() && self.focus.is_focused(window) => {
                cx.emit(LoginEvent::Retry)
            }
            "escape" if self.asked.is_some() => self.cancel(cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// The server that a question is about.
    fn about(&self) -> SharedString {
        self.steps.through().cloned().map_or(self.name.clone(), Into::into)
    }

    fn password(&self, asked: &Asked, can_save: bool, cx: &mut Context<Self>) -> Div {
        let title: SharedString = match &asked.question {
            Question::Password { login, .. } => format!("Password for {login}").into(),
            _ => asked.text.clone(),
        };
        let is_password = matches!(asked.question, Question::Password { .. });
        let ok = if is_password { "Log in" } else { "Continue" };
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .w(px(380.))
            .max_w_full()
            .child(dialog_title(title))
            .child(div().flex().flex_col().gap(px(6.)).child(asked.field.clone()).children(
                asked.problem.clone().map(|text| detail(text).text_color(theme::danger())),
            ))
            .when(can_save, |d| {
                d.child(checkbox(
                    "save",
                    self.save,
                    "Save in the keychain after it works",
                    cx.listener(|this, _, _, cx| {
                        this.save = !this.save;
                        cx.notify();
                    }),
                ))
            })
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        main_button("answer", ok)
                            .enabled(asked.reply.is_some())
                            .on_click(cx.listener(|this, _, window, cx| this.answer(window, cx))),
                    )
                    .child(
                        button("cancel", "Cancel")
                            .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                    ),
            )
    }

    fn changed_key(&self, asked: &Asked, before: &str, now: &str, cx: &mut Context<Self>) -> Div {
        let ready = asked.field.read(cx).text().trim() == Question::REPLACE;
        let row = |name: &'static str, key: &str| {
            div()
                .flex()
                .gap_2()
                .text_size(px(12.))
                .line_height(px(20.))
                .child(div().flex_none().w(px(50.)).text_color(theme::text_quiet()).child(name))
                .child(div().flex_1().min_w_0().child(SharedString::from(key.to_string())))
        };
        let more = format!(
            "Either {} was reinstalled, or something is pretending to be it. Nothing was sent to \
             it. Ask whoever runs the server before you continue.",
            self.about()
        );
        div()
            .flex()
            .flex_col()
            .gap_3()
            .w(px(520.))
            .max_w_full()
            .child(dialog_title("This server’s key has changed").text_color(theme::danger()))
            .child(quiet_text(more))
            .child(code_box().child(row("Before", before)).child(row("Now", now)))
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child("Type")
                    .child(div().font_weight(FontWeight::BOLD).child(Question::REPLACE))
                    .child("to accept the new key"),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(div().w(px(180.)).child(asked.field.clone()))
                    .child(
                        button("replace", "Replace key")
                            .enabled(ready && asked.reply.is_some())
                            .on_click(cx.listener(|this, _, window, cx| this.answer(window, cx))),
                    )
                    .child(
                        button("cancel", "Close")
                            .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                    ),
            )
    }

    fn new_key(&self, fingerprint: &str, familiar: bool, cx: &mut Context<Self>) -> Div {
        let more = if familiar {
            "Careful: until now this server was known by a key of another type. Compare this \
             fingerprint with the one the server’s owner gives you before you continue."
        } else {
            "Compare this fingerprint with the one the server’s owner gave you. If it matches, \
             Milliways remembers it and will not ask again."
        };
        let copied = fingerprint.to_string();
        div()
            .mt(px(12.))
            .p(px(18.))
            .rounded(px(10.))
            .bg(theme::raised())
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(more)
            .child(code_box().child(SharedString::from(fingerprint.to_string())))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        main_button("trust", "Trust and connect")
                            .enabled(self.has_question())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.reply(Question::TRUST.into(), window, cx)
                            })),
                    )
                    .child(button("copy", "Copy fingerprint").icon(Icon::Copy).on_click(
                        move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()))
                        },
                    ))
                    .child(
                        button("cancel", "Cancel")
                            .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                    ),
            )
    }

    fn all_steps(&self, cx: &mut Context<Self>) -> Div {
        let key = match &self.asked {
            Some(Asked {
                question: Question::NewKey { algorithm, fingerprint, familiar }, ..
            }) => Some((algorithm.clone(), fingerprint.clone(), *familiar)),
            _ => None,
        };
        let (title, about): (SharedString, SharedString) = if key.is_some() {
            let about = format!("This is the first connection to {}.", self.about());
            ("Do you know this server?".into(), about.into())
        } else if self.failed.is_some() {
            (format!("{} cannot be reached", self.name).into(), "".into())
        } else {
            (format!("Connecting to {}", self.name).into(), "".into())
        };
        let mut rows: Vec<AnyElement> = Vec::new();
        for (line, progress) in self.steps.all(self.failed.is_some()) {
            let sign = match progress {
                Progress::Done => Icon::Check.draw(16., theme::success()).into_any_element(),
                Progress::Failed => Icon::Warning.draw(16., theme::danger()).into_any_element(),
                Progress::Now => dot(theme::accent()).into_any_element(),
                Progress::Later => ring().into_any_element(),
            };
            let active = matches!(progress, Progress::Now | Progress::Failed);
            let mut about = line.about.clone();
            if line.kind == Kind::ExitNode && progress == Progress::Done {
                about = "All traffic of this computer goes through it until you disconnect.".into();
            }
            if let (true, Some((algorithm, ..))) = (active, &key) {
                let algorithm = algorithm.trim_start_matches("ssh-").to_uppercase();
                about = algorithm.into();
            }
            let more = match progress {
                Progress::Failed => self.failed.clone(),
                Progress::Now => self.note.clone(),
                _ => None,
            };
            let danger = progress == Progress::Failed;
            let color =
                if progress == Progress::Later { theme::text_soft() } else { theme::text() };
            let question = key.clone().filter(|_| active);
            let question = question.map(|(_, key, familiar)| self.new_key(&key, familiar, cx));
            rows.push(
                div()
                    .flex()
                    .gap(px(14.))
                    .py(px(10.))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .w(px(16.))
                            .h(px(18.))
                            .child(sign),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(label(line.title(progress)).text_color(color))
                            .when(!about.is_empty(), |d| d.child(quiet_text(about)))
                            .children(more.map(|text| {
                                quiet_text(text).when(danger, |d| d.text_color(theme::danger()))
                            }))
                            .children(question),
                    )
                    .into_any_element(),
            );
        }
        let failed = self.failed.is_some().then(|| {
            div()
                .flex()
                .gap_2()
                .pt(px(10.))
                .pl(px(30.))
                .child(
                    main_button("retry", "Try again ↵")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(LoginEvent::Retry))),
                )
                .child(
                    button("cancel", "Close")
                        .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                )
        });
        div()
            .w(px(560.))
            .max_w_full()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(14.))
                    .mb(px(18.))
                    .child(tile(&self.about(), 40.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(page_title(title).truncate())
                            .when(!about.is_empty(), |d| d.child(quiet_text(about).truncate())),
                    ),
            )
            .children(rows)
            .children(failed)
    }
}

impl Render for Login {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Questions stand in the middle, steps where they do not move when another one is added.
        let (content, middle) = match &self.asked {
            _ if !self.is_visible() => (div(), false),
            Some(asked) => match &asked.question {
                Question::NewKey { .. } => (self.all_steps(cx), false),
                Question::ChangedKey { before, now } => {
                    (self.changed_key(asked, before, now, cx), true)
                }
                Question::Password { known, .. } => (self.password(asked, *known, cx), true),
                Question::Text => (self.password(asked, false, cx), true),
            },
            None => (self.all_steps(cx), false),
        };
        div()
            .id("login")
            .size_full()
            .overflow_y_scroll()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .child(
                div()
                    .min_h_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .px_6()
                    .pb_6()
                    .when(middle, |d| d.justify_center())
                    .when(!middle, |d| d.pt(gpui::relative(0.1)))
                    .child(content),
            )
    }
}
