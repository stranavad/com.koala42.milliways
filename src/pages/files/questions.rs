//! Questions over the files: names, deleting, and files that exist already.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use gpui::{
    ClickEvent, Context, Div, Entity, Focusable, SharedString, Window, div, prelude::*, px,
};
use tokio::sync::oneshot;

use super::FilesView;
use super::jobs::{Verb, name_of, names};
use crate::core::sftp::{Answer, Choice, Command, Meta, Side, Work, check_name};
use crate::core::ssh;
use crate::ui::text_field::{Submitted, TextField};
use crate::ui::theme;
use crate::ui::widgets::{
    button, checkbox, detail, dialog, dialog_box, dialog_title, main_button, quiet_text, strong,
};
use crate::ui::words;
use crate::ui::words::capitalize;

pub(super) struct Conflict {
    pub(super) job: u64,
    pub(super) target: PathBuf,
    pub(super) existing: Meta,
    pub(super) incoming: Meta,
    pub(super) reply: oneshot::Sender<Answer>,
}

pub(super) enum Dialog {
    NewFolder(Side, Entity<TextField>),
    Rename(Side, PathBuf, Entity<TextField>),
    Delete(Side, Vec<PathBuf>),
}

impl FilesView {
    pub(super) fn ask(
        &mut self,
        dialog: impl FnOnce(Entity<TextField>) -> Dialog,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let field = cx.new(|cx| TextField::with_text("Name", text, cx));
        cx.subscribe_in(&field, window, |this, _, _: &Submitted, window, cx| {
            this.confirm(window, cx)
        })
        .detach();
        self.show(dialog(field), window, cx);
    }

    fn show(&mut self, dialog: Dialog, window: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        self.dialogs += 1;
        self.working = false;
        self.dialog = Some(dialog);
        self.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    pub(super) fn ask_delete(&mut self, side: Side, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_usable(side) {
            return;
        }
        let paths = self.pane(side).chosen_paths();
        if !paths.is_empty() {
            self.show(Dialog::Delete(side, paths), window, cx);
        }
    }

    pub(super) fn ask_rename(&mut self, side: Side, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_usable(side) {
            return;
        }
        if let [path] = &self.pane(side).chosen_paths()[..]
            && let Some(name) = path.file_name()
        {
            let (path, name) = (path.clone(), name.to_string_lossy().into_owned());
            self.ask(|field| Dialog::Rename(side, path, field), name, window, cx);
        }
    }

    pub(super) fn close_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dialog = None;
        self.error = None;
        self.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Does what the open dialog is about.
    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.working {
            return;
        }
        let (reply, answer) = oneshot::channel();
        let name = |field: &Entity<TextField>| {
            let name = field.read(cx).text().to_string();
            check_name(name.as_ref()).map(|()| name)
        };
        let (side, command) = match &self.dialog {
            None => return,
            Some(Dialog::Delete(side, paths)) => {
                let (side, paths) = (*side, paths.clone());
                self.start(Verb::Delete, names(&paths), side, Work::Delete { side, paths });
                return self.close_dialog(window, cx);
            }
            Some(Dialog::NewFolder(side, field)) => {
                let folder = &self.pane(*side).path;
                let command = name(field).map(|name| Command::MakeDir {
                    side: *side,
                    path: folder.join(name),
                    reply,
                });
                (*side, command)
            }
            Some(Dialog::Rename(side, from, field)) => {
                let command = name(field).map(|name| Command::Rename {
                    side: *side,
                    from: from.clone(),
                    to: from.with_file_name(name),
                    reply,
                });
                (*side, command)
            }
        };
        match command {
            Ok(command) => {
                self.working = true;
                let _ = self.commands.send(command);
            }
            Err(e) => {
                self.error = Some(capitalize(&e).into());
                return cx.notify();
            }
        }
        let dialog = self.dialogs;
        cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = answer.await else { return };
            let _ = this.update_in(cx, |this, window, cx| {
                if result.is_ok() {
                    this.refresh(side, cx);
                }
                if this.dialogs != dialog || this.dialog.is_none() {
                    return;
                }
                this.working = false;
                match result {
                    Ok(()) => this.close_dialog(window, cx),
                    Err(e) => {
                        this.error = Some(capitalize(&e).into());
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// Gives a dialog that was hidden by a question its field back.
    pub(super) fn after_conflict(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.conflicts.is_empty() && self.contains_focus(window, cx) {
            self.focus_handle(cx).focus(window, cx);
        }
    }

    pub(super) fn resolve(
        &mut self,
        choice: Choice,
        apply_to_all: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(conflict) = self.conflicts.pop_front() {
            let _ = conflict.reply.send(Answer { choice, apply_to_all });
            self.after_conflict(window, cx);
        }
        cx.notify();
    }
}

impl FilesView {
    fn conflict(&self, conflict: &Conflict, cx: &Context<Self>) -> Div {
        let answer = |choice: Choice| {
            cx.listener(move |this: &mut Self, _: &ClickEvent, window, cx| {
                let all = std::mem::take(&mut this.for_all);
                this.resolve(choice, all, window, cx)
            })
        };
        let upload = self
            .jobs
            .iter()
            .find(|job| job.id == conflict.job)
            .is_none_or(|job| job.verb == Verb::Upload);
        let edited = self.edits.iter().any(|e| e.job.is_some_and(|(id, _)| id == conflict.job));
        let name = name_of(&conflict.target);
        let folder = conflict.target.parent().unwrap_or(Path::new("/"));
        let folder = ssh::sanitize(&folder.to_string_lossy());
        let server = &self.name;
        let title = match (edited, upload) {
            (true, _) => format!("{name} was changed on {server} meanwhile"),
            (false, true) => format!("{server} already has {name}"),
            (false, false) => format!("This computer already has {name}"),
        };
        let (age, other_age) = ages(conflict.incoming.modified, conflict.existing.modified);
        let here = SharedString::from("This computer");
        let (from, to) = if upload { (here, server.clone()) } else { (server.clone(), here) };
        let words = if upload {
            ("Yours", "Replace with yours", "Keep the server’s", "Cancel upload")
        } else {
            ("The server’s", "Replace with the server’s", "Keep yours", "Cancel download")
        };
        dialog_box(&self.dialog_focus)
            .child(
                div()
                    .child(dialog_title(title))
                    .child(quiet_text(format!("In {folder}")).truncate()),
            )
            .child(
                div()
                    .flex()
                    .gap(px(10.))
                    .child(version(words.0, from, &conflict.incoming, age))
                    .child(version("There now", to, &conflict.existing, other_age)),
            )
            .when(!edited, |d| {
                d.child(div().flex().child(checkbox(
                    "all",
                    self.for_all,
                    "Do the same for all other files",
                    cx.listener(|this, _, _, cx| {
                        this.for_all = !this.for_all;
                        cx.notify();
                    }),
                )))
            })
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(main_button("replace", words.1).on_click(answer(Choice::Overwrite)))
                    .child(button("skip", words.2).on_click(answer(Choice::Skip)))
                    .child(div().flex_1())
                    .child(button("cancel", words.3).on_click(answer(Choice::Cancel))),
            )
    }

    /// The question to answer first, if any.
    pub(super) fn render_question(&self, cx: &Context<Self>) -> Option<Div> {
        if self.login.read(cx).has_question() {
            return None;
        }
        if let Some(conflict) = self.conflicts.front() {
            return Some(dialog(222., self.conflict(conflict, cx)));
        }
        let place = |side: Side| match side {
            Side::Local => "this computer".to_string(),
            Side::Remote => self.name.to_string(),
        };
        let confirm = cx.listener(|this, _: &ClickEvent, window, cx| this.confirm(window, cx));
        let (title, more, field, act) = match self.dialog.as_ref()? {
            Dialog::NewFolder(side, field) => {
                let path = ssh::sanitize(&self.pane(*side).path.to_string_lossy());
                let act = main_button("confirm", "Create folder").on_click(confirm);
                ("New folder".into(), format!("In {path} on {}", place(*side)), Some(field), act)
            }
            Dialog::Rename(_, from, field) => {
                let folder = from.parent().unwrap_or(Path::new("/"));
                let folder = ssh::sanitize(&folder.to_string_lossy());
                let name = name_of(from);
                let act = main_button("confirm", "Rename").on_click(confirm);
                (format!("Rename {name}"), format!("In {folder}"), Some(field), act)
            }
            Dialog::Delete(side, paths) => {
                let what = names(paths);
                let act = button("confirm", format!("Delete {what}")).danger().on_click(confirm);
                let title = format!("Delete {what} from {}?", place(*side));
                let more = "There is no trash, so it cannot be brought back.";
                (title, more.to_string(), None, act)
            }
        };
        let content =
            dialog_box(&self.dialog_focus)
                .child(div().child(dialog_title(title)).child(quiet_text(more)))
                .children(field.map(|field| {
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(field.clone())
                        .children(self.error.clone().map(|e| detail(e).text_color(theme::danger())))
                }))
                .child(
                    div().flex().gap_2().justify_between().child(act).child(
                        button("cancel", "Cancel").on_click(
                            cx.listener(|this, _, window, cx| this.close_dialog(window, cx)),
                        ),
                    ),
                );
        Some(dialog(222., content))
    }
}

/// Of the file that comes and of the one that is there.
fn ages(
    incoming: Option<SystemTime>,
    existing: Option<SystemTime>,
) -> (&'static str, &'static str) {
    match (incoming, existing) {
        (Some(incoming), Some(existing)) if incoming > existing => ("Newer", "Older"),
        (Some(incoming), Some(existing)) if incoming < existing => ("Older", "Newer"),
        _ => ("Same time", "Same time"),
    }
}

/// One of two files to choose from.
fn version(title: &'static str, place: SharedString, meta: &Meta, age: &'static str) -> Div {
    let modified = meta.modified.map_or(String::new(), |time| format!(", {}", words::date(time)));
    let color = if age == "Newer" { theme::success() } else { theme::text_quiet() };
    div()
        .flex_1()
        .min_w_0()
        .p(px(14.))
        .rounded(px(9.))
        .bg(theme::panel())
        .child(strong(title))
        .child(quiet_text(place).truncate())
        .child(format!("{}{modified}", words::size(meta.size)))
        .child(detail(age).mt(px(6.)).text_color(color))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_ages_only_if_both_are_known() {
        let (old, new) = (SystemTime::UNIX_EPOCH, SystemTime::now());
        assert_eq!(ages(Some(new), Some(old)), ("Newer", "Older"));
        assert_eq!(ages(Some(old), Some(new)), ("Older", "Newer"));
        assert_eq!(ages(Some(old), Some(old)), ("Same time", "Same time"));
        assert_eq!(ages(None, Some(old)), ("Same time", "Same time"));
    }
}
