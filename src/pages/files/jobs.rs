//! Transfers and deletions, with the bars at the bottom of the page.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui::{AnyElement, Context, Div, SharedString, div, prelude::*, px, relative};

use super::edits::Edit;
use super::{FilesView, other};
use crate::core::sftp::{Command, Outcome, Progress, Side, Summary, Work};
use crate::core::ssh;
use crate::tasks;
use crate::ui::icons::Icon;
use crate::ui::theme;
use crate::ui::widgets::{Shorten as _, bar, button, progress, quiet, quiet_text, strong, tooltip};
use crate::ui::words;
use crate::ui::words::capitalize;
use crate::ui::words::plural;

/// Bars shown at the bottom before the rest is folded.
const BARS: usize = 3;
/// A finished transfer stays in sight for so long.
const REST: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Verb {
    Upload,
    Download,
    Delete,
    /// Download to edit it here.
    Open,
}

impl Verb {
    fn icon(self) -> Icon {
        match self {
            Self::Upload => Icon::ArrowRight,
            Self::Download | Self::Open => Icon::Back,
            Self::Delete => Icon::Trash,
        }
    }

    fn doing(self) -> &'static str {
        match self {
            Self::Upload => "Uploading",
            Self::Download => "Downloading",
            Self::Delete => "Deleting",
            Self::Open => "Opening",
        }
    }

    fn done(self) -> &'static str {
        match self {
            Self::Upload => "Uploaded",
            Self::Download => "Downloaded",
            Self::Delete => "Deleted",
            Self::Open => "Opened",
        }
    }
}

pub(super) struct Job {
    pub(super) id: u64,
    pub(super) verb: Verb,
    pub(super) what: String,
    /// What to list again when it is done.
    pub(super) changes: Side,
    pub(super) progress: Progress,
    /// When the first bytes were on their way.
    pub(super) started: Option<Instant>,
    pub(super) done: Option<Summary>,
}

impl FilesView {
    /// Returns the id of the new job.
    pub(super) fn start(&mut self, verb: Verb, what: String, changes: Side, work: Work) -> u64 {
        self.next_job += 1;
        let id = self.next_job;
        let progress = Progress::default();
        self.jobs.push(Job { id, verb, what, changes, progress, started: None, done: None });
        let _ = self.commands.send(Command::Start { job: id, work });
        id
    }

    pub(super) fn transfer(&mut self, from: Side, cx: &mut Context<Self>) {
        let sources = self.pane(from).chosen_paths();
        self.copy(from, sources, None, cx);
    }

    /// Copies to the other side: into the folder shown there, unless another is given.
    pub(super) fn copy(
        &mut self,
        from: Side,
        sources: Vec<PathBuf>,
        target: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let to = other(from);
        let target = target.unwrap_or_else(|| self.pane(to).path.clone());
        if sources.is_empty() || target.as_os_str().is_empty() || !self.link.is_connected() {
            return;
        }
        let verb = if from == Side::Local { Verb::Upload } else { Verb::Download };
        self.start(verb, names(&sources), to, Work::Transfer { from, sources, target });
        cx.notify();
    }

    /// Whether files are being copied or deleted, or wait for that.
    pub(super) fn is_working(&self) -> bool {
        self.jobs.iter().any(|job| job.done.is_none())
    }

    pub(super) fn show_progress(&mut self, job: u64, progress: Progress) {
        if let Some(job) = self.jobs.iter_mut().find(|j| j.id == job) {
            if progress.bytes_done > 0 {
                job.started.get_or_insert_with(Instant::now);
            }
            job.progress = progress;
        }
    }

    pub(super) fn job_finished(&mut self, id: u64, summary: Summary, cx: &mut Context<Self>) {
        let Some(job) = self.jobs.iter_mut().find(|job| job.id == id) else { return };
        let is_news = summary.outcome == Outcome::ConnectionLost
            || !summary.errors.is_empty()
            || summary.links_skipped > 0;
        let side = job.changes;
        job.done = Some(summary);
        self.refresh(side, cx);
        if !is_news {
            tasks::after(REST, cx, move |this, cx| this.hide_job(id, cx)).detach();
        }
    }

    fn hide_job(&mut self, id: u64, cx: &mut Context<Self>) {
        self.jobs.retain(|job| job.id != id);
        cx.notify();
    }
}

impl FilesView {
    fn render_job(&self, job: &Job, cx: &Context<Self>) -> Div {
        let id = job.id;
        // The name gives way before the words around it do.
        let named = |before: &str| {
            div()
                .flex()
                .min_w_0()
                .child(div().flex_none().child(SharedString::from(format!("{before} "))))
                .child(strong(job.what.clone()).min_w_0().shorten())
        };
        let Some(summary) = &job.done else {
            let (fraction, text) = describe_progress(job);
            let doing = named(job.verb.doing()).max_w(relative(0.45));
            return bar(job.verb.icon(), theme::text_soft(), doing)
                .child(progress(fraction).flex_1().min_w(px(40.)))
                .child(quiet_text(text).flex_none().min_w(px(150.)).text_right())
                .child(quiet(("cancel", id), Icon::Close, "Cancel").on_click(cx.listener(
                    move |this, _, _, cx| {
                        // It disappears once it reports its end.
                        let _ = this.commands.send(Command::Cancel { job: id });
                        cx.notify();
                    },
                )));
        };
        let (text, is_good) = describe(summary);
        let (icon, color, title) = match summary.outcome {
            _ if !is_good => (Icon::Warning, theme::danger(), "Not all done:"),
            Outcome::Cancelled => (Icon::Close, theme::text_quiet(), "Cancelled:"),
            _ => (Icon::Check, theme::success(), job.verb.done()),
        };
        let more = quiet_text(text.clone()).flex_1().min_w_0().truncate();
        let more = more.when(!is_good, |d| d.text_color(theme::danger()));
        // The whole of a long error is in the tooltip.
        let more = div().id(("result", id)).flex().flex_1().min_w_0().child(more);
        let more = more.when(!is_good, |d| d.tooltip(tooltip(text)));
        bar(icon, color, named(title).max_w(relative(0.5))).child(more).child(
            quiet(("hide", id), Icon::Close, "Hide")
                .on_click(cx.listener(move |this, _, _, cx| this.hide_job(id, cx))),
        )
    }

    /// A file that was changed on this computer.
    fn changed_notice(&self, i: usize, edit: &Edit, cx: &Context<Self>) -> Div {
        let (save, discard) = (edit.copy.clone(), edit.copy.clone());
        let more = "on this computer. The server still has the old version.";
        let text = div()
            .flex()
            .flex_1()
            .min_w_0()
            .gap(px(4.))
            .child(div().flex_none().child("You changed"))
            .child(strong(name_of(&edit.path)).min_w_0().truncate())
            .child(div().flex_1().min_w_0().truncate().child(more));
        let ignore = quiet(("discard", i), Icon::Close, "Ignore")
            .on_click(cx.listener(move |this, _, _, cx| this.discard_edit(&discard, cx)));
        let update = button(("save", i), format!("Update on {}", self.name))
            .enabled(self.link.is_connected())
            .on_click(cx.listener(move |this, _, _, cx| this.save_edit(&save, cx)));
        bar(Icon::Edit, theme::attention(), text).child(ignore).child(update)
    }

    /// Files dropped on a terminal, which wait for a folder.
    fn waiting_notice(&self, cx: &Context<Self>) -> Option<Div> {
        if self.waiting.is_empty() {
            return None;
        }
        // Empty until the first folder is listed.
        let ready = self.link.is_connected() && self.remote.loaded;
        let text = format!("Go to the folder on {} for {}", self.name, names(&self.waiting));
        let cancel =
            quiet("forget", Icon::Close, "Cancel").on_click(cx.listener(|this, _, _, cx| {
                this.waiting.clear();
                cx.notify();
            }));
        let upload =
            button("here", "Upload here").enabled(ready).on_click(cx.listener(|this, _, _, cx| {
                let files = std::mem::take(&mut this.waiting);
                this.copy(Side::Local, files, None, cx);
            }));
        let text = div().flex_1().min_w_0().truncate().child(text);
        Some(bar(Icon::ArrowRight, theme::text_soft(), text).child(cancel).child(upload))
    }

    fn problem_notice(&self, cx: &Context<Self>) -> Option<Div> {
        let problem = capitalize(self.problem.as_ref()?);
        let hide =
            quiet("hide-problem", Icon::Close, "Hide").on_click(cx.listener(|this, _, _, cx| {
                this.problem = None;
                cx.notify();
            }));
        let text = div().flex_1().min_w_0().truncate().child(problem);
        Some(bar(Icon::Warning, theme::danger(), text).child(hide))
    }

    /// Transfers and notices below the files, the newest at the bottom.
    pub(super) fn bars(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let mut bars: Vec<Div> = self
            .jobs
            .iter()
            // Opening a file is over in a moment, unless it is large.
            .filter(|job| job.verb != Verb::Open || job.started.is_some() || job.done.is_some())
            .map(|job| self.render_job(job, cx))
            .collect();
        let changed =
            self.edits.iter().enumerate().filter(|(_, edit)| edit.changed && edit.job.is_none());
        bars.extend(changed.map(|(i, edit)| self.changed_notice(i, edit, cx)));
        bars.extend(self.waiting_notice(cx));
        bars.extend(self.problem_notice(cx));
        if bars.is_empty() {
            return None;
        }
        let hidden = bars.len().saturating_sub(BARS);
        let fold = (hidden > 0).then(|| {
            let text = if self.unfolded { "Show less".into() } else { format!("{hidden} more") };
            div().flex().flex_none().child(
                quiet("fold", if self.unfolded { Icon::Down } else { Icon::Up }, text).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.unfolded = !this.unfolded;
                        cx.notify();
                    }),
                ),
            )
        });
        if !self.unfolded {
            bars.drain(..hidden);
        }
        Some(
            div()
                .id("bars")
                .flex()
                .flex_none()
                .flex_col()
                .gap(px(6.))
                .max_h(px(280.))
                .overflow_y_scroll()
                .children(fold)
                .children(bars)
                .into_any_element(),
        )
    }
}

pub(super) fn name_of(path: &Path) -> String {
    let name = path.file_name().unwrap_or(Path::new("/").as_os_str());
    ssh::sanitize(&name.to_string_lossy())
}

/// The name of one, or how many there are.
pub(super) fn names(paths: &[PathBuf]) -> String {
    match paths {
        [path] => name_of(path),
        _ => format!("{} items", paths.len()),
    }
}

/// How much of a job is done, and that in words.
fn describe_progress(job: &Job) -> (f32, String) {
    let p = &job.progress;
    if p.files_total == 0 {
        return (0., "Waiting ...".into());
    }
    if p.bytes_total == 0 {
        let fraction = p.files_done as f32 / p.files_total as f32;
        return (fraction, format!("{} of {}", p.files_done, plural(p.files_total, "file")));
    }
    let fraction = p.bytes_done as f32 / p.bytes_total as f32;
    let percent = (fraction * 100.).min(99.) as u32;
    let mut text = format!("{percent}% of {}", words::size(p.bytes_total));
    // The first moments tell little about the speed, and the total may still grow.
    if let Some(elapsed) = job.started.map(|started| started.elapsed())
        && elapsed > Duration::from_secs(2)
        && !p.scanning
        && p.bytes_done > 0
    {
        let left = p.bytes_total.saturating_sub(p.bytes_done) as f64 / p.bytes_done as f64;
        text += &format!(", {} left", words::duration(elapsed.mul_f64(left)));
    }
    (fraction, text)
}

/// The result in words, and whether all is well.
pub(super) fn describe(summary: &Summary) -> (String, bool) {
    let mut parts = Vec::new();
    if summary.files != 1 && summary.outcome != Outcome::Completed || summary.files > 1 {
        parts.push(plural(summary.files, "file"));
    }
    if summary.bytes > 0 {
        parts.push(words::size(summary.bytes));
    }
    if summary.skipped > 0 {
        parts.push(format!("{} skipped", summary.skipped));
    }
    if summary.links_skipped > 0 {
        parts.push(format!("{} not copied", plural(summary.links_skipped, "link")));
    }
    let mut text = parts.join(", ");
    if summary.outcome == Outcome::ConnectionLost {
        text = "the connection was lost".into();
    }
    if let Some((path, error)) = summary.errors.first() {
        text = format!("{}: {error}", ssh::sanitize(&path.to_string_lossy()));
        if summary.errors.len() > 1 {
            text += &format!(" (and {})", plural(summary.errors.len() - 1, "more problem"));
        }
    }
    (text, summary.outcome != Outcome::ConnectionLost && summary.errors.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary() -> Summary {
        Summary {
            outcome: Outcome::Completed,
            files: 1,
            bytes: 1500,
            skipped: 0,
            links_skipped: 0,
            errors: vec![],
            saved: None,
        }
    }

    #[test]
    fn tells_how_a_job_ended() {
        assert_eq!(describe(&summary()), ("1.5 KB".into(), true));
        let some = Summary { files: 3, skipped: 1, links_skipped: 2, ..summary() };
        assert_eq!(
            describe(&some),
            ("3 files, 1.5 KB, 1 skipped, 2 links not copied".into(), true)
        );
        let cancelled = Summary { outcome: Outcome::Cancelled, files: 0, bytes: 0, ..summary() };
        assert_eq!(describe(&cancelled), ("0 files".into(), true));
        let lost = Summary { outcome: Outcome::ConnectionLost, ..summary() };
        assert_eq!(describe(&lost), ("the connection was lost".into(), false));
        let error = |name: &str| (PathBuf::from(name), "no space left".to_string());
        let failed = Summary { errors: vec![error("/a\n"), error("/b")], ..summary() };
        let text = "/a : no space left (and 1 more problem)";
        assert_eq!(describe(&failed), (text.into(), false));
    }

    #[test]
    fn tells_how_far_a_job_is() {
        let job = |progress, started| Job {
            id: 1,
            verb: Verb::Upload,
            what: "x".into(),
            changes: Side::Remote,
            progress,
            started,
            done: None,
        };
        let text =
            |progress: &Progress, started| describe_progress(&job(progress.clone(), started));
        let none = Progress::default();
        assert_eq!(text(&none, None), (0., "Waiting ...".into()));
        let deleting = Progress { files_done: 1, files_total: 4, ..none };
        assert_eq!(text(&deleting, None), (0.25, "1 of 4 files".into()));
        let copying = Progress { bytes_done: 500, bytes_total: 2000, ..deleting };
        assert_eq!(text(&copying, None), (0.25, "25% of 2.0 KB".into()));
        let started = Instant::now().checked_sub(Duration::from_secs(10));
        assert!(text(&copying, started).1.starts_with("25% of 2.0 KB, 3"));
        // The total may still grow.
        let scanning = Progress { scanning: true, ..copying };
        assert_eq!(text(&scanning, started).1, "25% of 2.0 KB");
    }

    #[test]
    fn names_what_is_copied() {
        assert_eq!(names(&["/srv/a b".into()]), "a b");
        assert_eq!(names(&["/a".into(), "/b".into()]), "2 items");
        assert_eq!(name_of(Path::new("/")), "/");
    }
}
