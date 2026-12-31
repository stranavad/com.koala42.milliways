//! One side: a folder of this computer or of the server.

use std::collections::{BTreeSet, HashSet};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use gpui::{
    AnyElement, ClickEvent, Context, Div, DragMoveEvent, Entity, ExternalPaths, Focusable,
    ScrollStrategy, SharedString, Task, TextRun, UniformListScrollHandle, Window, div, prelude::*,
    px, uniform_list,
};
use tokio::sync::oneshot;

use super::drag::DraggedRows;
use super::edits::Edit;
use super::questions::Dialog;
use super::{FilesView, other};
use crate::core::sftp::{Command, Entry, Kind, Side};
use crate::core::ssh;
use crate::tasks;
use crate::ui::icons::Icon;
use crate::ui::text_field::{Submitted, TextField};
use crate::ui::theme;
use crate::ui::widgets::{
    DragLabel, GAP, LEAD, Mark, Shorten as _, button, cell, detail, error_text, icon_button,
    main_button, panel, quiet, quiet_text, strong, table_header, table_row, tile,
};
use crate::ui::words::{self, capitalize, plural};

pub(super) struct Pane {
    pub(super) path: PathBuf,
    /// In place of the path while the user types one.
    location: Option<Entity<TextField>>,
    pub(super) entries: Vec<Entry>,
    pub(super) selected: BTreeSet<usize>,
    /// Row that arrow keys move from.
    cursor: usize,
    /// Where a range chosen with Shift starts.
    anchor: usize,
    error: Option<SharedString>,
    /// The answer that is waited for, and when to say so. Dropped for a newer one.
    listing: Vec<Task<()>>,
    /// Listing takes long enough to say so.
    slow: bool,
    /// A folder has been listed.
    pub(super) loaded: bool,
    pub(super) scroll: UniformListScrollHandle,
}

/// What a click on a row does to the selection.
#[derive(Clone, Copy)]
enum Pick {
    Only,
    Toggle,
    /// All rows up to it.
    Range,
}

impl Pane {
    pub(super) fn new() -> Self {
        Self {
            path: PathBuf::new(),
            location: None,
            entries: vec![],
            selected: BTreeSet::new(),
            cursor: 0,
            anchor: 0,
            error: None,
            listing: vec![],
            slow: false,
            loaded: false,
            scroll: UniformListScrollHandle::new(),
        }
    }

    /// Entries that are selected.
    fn chosen(&self) -> impl Iterator<Item = &Entry> {
        self.selected.iter().filter_map(|&i| self.entries.get(i))
    }

    pub(super) fn chosen_paths(&self) -> Vec<PathBuf> {
        self.chosen().map(|entry| self.path.join(&entry.name)).collect()
    }

    /// Paths of the selected rows if this one is among them, or else its own, and which of them
    /// are folders.
    pub(super) fn dragged(&self, index: usize) -> Vec<(PathBuf, bool)> {
        let row = |i: usize| {
            let entry = self.entries.get(i)?;
            Some((self.path.join(&entry.name), entry.meta.kind.is_dir()))
        };
        if self.selected.contains(&index) {
            self.selected.iter().filter_map(|&i| row(i)).collect()
        } else {
            row(index).into_iter().collect()
        }
    }

    /// Shows a folder. Rows stay selected if it is the same one; after going up, the folder that
    /// was left is.
    fn listed(&mut self, path: PathBuf, entries: Vec<Entry>) {
        let names: HashSet<OsString> = if self.path == path {
            self.chosen().map(|entry| entry.name.clone()).collect()
        } else if self.path.parent() == Some(&path) {
            self.path.file_name().map(Into::into).into_iter().collect()
        } else {
            HashSet::new()
        };
        let rows = entries.iter().enumerate();
        self.selected = rows.filter(|(_, e)| names.contains(&e.name)).map(|(i, _)| i).collect();
        self.cursor = self.selected.first().copied().unwrap_or(0);
        self.anchor = self.cursor;
        (self.path, self.entries) = (path, entries);
        (self.loaded, self.error) = (true, None);
        self.scroll.scroll_to_item(self.cursor, ScrollStrategy::Nearest);
    }

    fn pick(&mut self, index: usize, pick: Pick) {
        self.cursor = index;
        match pick {
            Pick::Range => return self.select_range(),
            Pick::Toggle => {
                if !self.selected.remove(&index) {
                    self.selected.insert(index);
                }
            }
            Pick::Only => self.selected = [index].into(),
        }
        self.anchor = index;
    }

    pub(super) fn select_all(&mut self) {
        self.selected = (0..self.entries.len()).collect();
    }

    /// Everything between the start of the range and the cursor.
    fn select_range(&mut self) {
        let (first, last) = (self.anchor.min(self.cursor), self.anchor.max(self.cursor));
        self.selected = (first..=last).collect();
    }

    /// Moves the cursor with a key, and the selection with it or, with `extend`, up to it.
    pub(super) fn step(&mut self, key: &str, extend: bool) {
        const PAGE: usize = 15;
        let Some(last) = self.entries.len().checked_sub(1) else { return };
        let nothing = self.selected.is_empty();
        if nothing {
            self.anchor = self.cursor;
        }
        self.cursor = match key {
            "up" => self.cursor.saturating_sub(1),
            // The first press only shows where the cursor is.
            "down" if nothing => self.cursor,
            "down" => (self.cursor + 1).min(last),
            "home" => 0,
            "end" => last,
            "pageup" => self.cursor.saturating_sub(PAGE),
            _ => (self.cursor + PAGE).min(last),
        };
        if extend {
            self.select_range();
        } else {
            self.pick(self.cursor, Pick::Only);
        }
        self.scroll.scroll_to_item(self.cursor, ScrollStrategy::Nearest);
    }

    /// The row that Enter opens: the one with the cursor, if the user can see that.
    pub(super) fn at_cursor(&self) -> Option<usize> {
        Some(self.cursor).filter(|cursor| self.selected.contains(cursor))
    }

    /// How much is there or selected.
    fn info(&self) -> String {
        let count = self.chosen().count();
        if self.slow {
            "Loading ...".to_string()
        } else if !self.loaded {
            String::new()
        } else if count == 0 {
            plural(self.entries.len(), "item")
        } else if self.chosen().any(|entry| entry.meta.kind.is_dir()) {
            format!("{count} selected")
        } else {
            let bytes = self.chosen().map(|entry| entry.meta.size).sum();
            format!("{count} selected, {}", words::size(bytes))
        }
    }

    /// What the button that copies says.
    fn copy_label(&self, side: Side) -> SharedString {
        let verb = if side == Side::Local { "Upload" } else { "Download" };
        let has_folders = self.chosen().any(|entry| entry.meta.kind.is_dir());
        match self.chosen().count() {
            0 => verb.into(),
            count => {
                let what = if has_folders { "item" } else { "file" };
                format!("{verb} {}", plural(count, what)).into()
            }
        }
    }
}

impl FilesView {
    /// Opens a field to type a path.
    fn type_path(&mut self, side: Side, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_usable(side) {
            return;
        }
        let text = self.pane(side).path.to_string_lossy().into_owned();
        let field = cx.new(|cx| TextField::with_text("Folder", text, cx));
        cx.subscribe_in(&field, window, move |this, field, _: &Submitted, window, cx| {
            let path = field.read(cx).text().trim().to_string();
            let home = (side == Side::Local).then_some(&*this.services.home);
            let path = typed_path(&path, &this.pane(side).path, home);
            this.go(side, path, cx);
            this.pane_mut(side).location = None;
            this.focus.focus(window, cx);
        })
        .detach();
        let handle = field.focus_handle(cx);
        cx.on_blur(&handle, window, move |this, window, cx| {
            // Such as to copy a path in another program.
            if !window.is_window_active() {
                return;
            }
            this.pane_mut(side).location = None;
            cx.notify();
        })
        .detach();
        handle.focus(window, cx);
        field.update(cx, |field, cx| field.select_all(cx));
        self.pane_mut(side).location = Some(field);
        self.active = side;
        cx.notify();
    }

    pub(super) fn refresh(&mut self, side: Side, cx: &mut Context<Self>) {
        let path = self.pane(side).path.clone();
        self.go(side, path, cx);
    }

    /// Shows a folder. Keeps showing the old one if that fails.
    pub(super) fn go(&mut self, side: Side, path: PathBuf, cx: &mut Context<Self>) {
        let (reply, answer) = oneshot::channel();
        let _ = self.commands.send(Command::List { side, path: path.clone(), reply });
        let slow = tasks::after(tasks::SLOW, cx, move |this, cx| {
            this.pane_mut(side).slow = true;
            cx.notify();
        });
        let listed = tasks::when_done(answer, cx, move |this, result, cx| {
            let pane = this.pane_mut(side);
            pane.listing.clear();
            pane.slow = false;
            match result {
                Ok(entries) => pane.listed(path, entries),
                Err(e) => pane.error = Some(capitalize(&e).into()),
            }
            cx.notify();
        });
        let pane = self.pane_mut(side);
        pane.slow = false;
        pane.listing = vec![slow, listed];
    }

    pub(super) fn go_up(&mut self, side: Side, cx: &mut Context<Self>) {
        if self.is_usable(side)
            && let Some(parent) = self.pane(side).path.parent()
        {
            self.go(side, parent.to_path_buf(), cx);
        }
    }

    fn click(
        &mut self,
        side: Side,
        index: usize,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active = side;
        self.focus.focus(window, cx);
        if event.click_count() == 2 {
            return self.open(side, index, cx);
        }
        let held = event.modifiers();
        let pick = if held.secondary(cx) {
            Pick::Toggle
        } else if held.shift {
            Pick::Range
        } else {
            Pick::Only
        };
        self.pane_mut(side).pick(index, pick);
        cx.notify();
    }
}

/// Drawing.
impl FilesView {
    fn row(&self, side: Side, index: usize, cx: &Context<Self>) -> AnyElement {
        let pane = self.pane(side);
        let Some(Entry { name, meta }) = pane.entries.get(index) else {
            return div().into_any_element();
        };
        let folder = meta.kind.is_dir();
        let path = pane.path.join(name);
        let label = SharedString::from(ssh::sanitize(&name.to_string_lossy()));
        let color = match meta.kind {
            Kind::Link | Kind::Other => theme::text_quiet(),
            _ => theme::text(),
        };
        let (icon, icon_color) = if folder {
            (Icon::Folder, theme::folder())
        } else {
            (Icon::File, theme::text_quiet())
        };
        let selected = pane.selected.contains(&index);
        let active = self.active == side;
        let target = cx.has_active_drag() && self.landing == Some((side, Some(index)));
        let is_edited = |edit: &Edit| edit.changed && edit.path == path;
        let changed = side == Side::Remote && self.edits.iter().any(is_edited);
        let dragged = DraggedRows { view: cx.entity(), side, files: Default::default() };
        let this = cx.entity();
        let several = if selected { pane.selected.len() } else { 1 };
        let drag_label = if several > 1 { plural(several, "item").into() } else { label.clone() };
        let last = index + 1 == pane.entries.len();
        let fill = match (selected || target, active || target) {
            (true, true) => Some(theme::accent_soft()),
            (true, false) => Some(theme::selected()),
            _ => None,
        };
        let size = if folder { String::new() } else { words::size(meta.size) };
        let modified = meta.modified.map_or(String::new(), words::date);
        table_row(index, last, fill)
            .w_full()
            .child(
                cell(0.56)
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(icon.draw(16., icon_color))
                    .child(div().min_w_0().shorten().text_color(color).child(label))
                    .when(changed, |d| {
                        d.child(detail("changed here").flex_none().text_color(theme::attention()))
                    }),
            )
            .child(cell(0.18).text_color(theme::text_quiet()).child(SharedString::from(size)))
            .child(cell(0.26).text_color(theme::text_quiet()).child(SharedString::from(modified)))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.click(side, index, event, window, cx)
            }))
            .on_drag(dragged, move |rows, offset, _, cx| {
                *rows.files.borrow_mut() = this.read(cx).pane(side).dragged(index);
                let (mark, text) = (Mark::Icon(icon), drag_label.clone());
                cx.new(|_| DragLabel { mark, text, offset })
            })
            .external_drag_payload(|rows: &DraggedRows, window, cx| {
                rows.view.clone().update(cx, |this, cx| this.drag_out(rows, window, cx))
            })
            .into_any_element()
    }

    /// Folders of the path to click. A click beside them turns it into a text field.
    fn path_bar(&self, side: Side, window: &Window, cx: &Context<Self>) -> Div {
        let pane = self.pane(side);
        let id = |name: &'static str| (name, side as usize);
        let usable = self.is_usable(side);
        let bar =
            div().flex().flex_none().items_center().gap(px(6.)).h(px(36.)).mx_3().rounded(px(8.));
        if let Some(field) = &pane.location {
            return bar.child(field.clone());
        }
        bar.px(px(4.))
            .bg(theme::window())
            .child(
                icon_button(id("up"), Icon::Up, "Up one folder")
                    .enabled(usable && pane.path.parent().is_some())
                    .on_click(cx.listener(move |this, _, _, cx| this.go_up(side, cx))),
            )
            .child(
                div()
                    .id(id("path"))
                    .flex()
                    .flex_1()
                    .items_center()
                    .min_w_0()
                    .h_full()
                    .overflow_hidden()
                    .cursor_text()
                    .children(self.folders(side, window, cx))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.type_path(side, window, cx)),
                    ),
            )
            .child(
                icon_button(id("refresh"), Icon::Sync, "Refresh")
                    .enabled(usable)
                    .on_click(cx.listener(move |this, _, _, cx| this.refresh(side, cx))),
            )
    }

    fn folders(&self, side: Side, window: &Window, cx: &Context<Self>) -> Vec<AnyElement> {
        let home = (side == Side::Local).then_some(&*self.services.home);
        let parts = path_parts(&self.pane(side).path, home);
        // Without margins and buttons, and the space for the dots of a shortened path.
        let room = (self.room - GAP) / 2. - 24. - 12. - 2. * 34. - 30.;
        let widths: Vec<f32> =
            parts.iter().map(|(name, _)| text_width(name, window) + 18.).collect();
        let crumbs = crumbs(parts, first_shown(&widths, room));
        let last = crumbs.len().saturating_sub(1);
        let mut row = Vec::new();
        for (i, crumb) in crumbs.into_iter().enumerate() {
            if crumb.slash {
                let slash = div().flex_none().text_color(theme::text_quiet()).child("/");
                row.push(slash.into_any_element());
            }
            row.push(self.folder(side, i, crumb, i == last, cx));
        }
        row
    }

    fn folder(
        &self,
        side: Side,
        i: usize,
        crumb: Crumb,
        is_last: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let path = crumb.path;
        div()
            .id((if side == Side::Local { "local" } else { "remote" }, i))
            .min_w_0()
            .when(!is_last, |d| d.flex_none())
            .truncate()
            .px(px(3.))
            .rounded(px(4.))
            .cursor_pointer()
            .hover(|d| d.bg(theme::control()))
            .child(crumb.name)
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                if this.is_usable(side) {
                    this.active = side;
                    this.focus.focus(window, cx);
                    this.go(side, path.clone(), cx)
                }
            }))
            .into_any_element()
    }

    pub(super) fn render_pane(&self, side: Side, window: &Window, cx: &Context<Self>) -> Div {
        let page =
            panel().relative().flex().flex_1().flex_col().min_w_0().child(self.header(side, cx));
        if side == Side::Remote && self.shows_login(cx) {
            return page.child(div().flex_1().min_h_0().child(self.login.clone()));
        }
        let accepts = other(side);
        page.child(self.path_bar(side, window, cx))
            .child(self.tools(side, cx))
            .child(self.list(side, cx))
            .children((side == Side::Remote).then(|| self.lost(cx)).flatten())
            .children(self.target(side, cx))
            .on_drag_move(cx.listener(move |this, event: &DragMoveEvent<DraggedRows>, _, cx| {
                let rows = event.drag(cx);
                let accepts = rows.side == accepts && rows.view == cx.entity();
                this.drag_over(side, event.bounds, event.event.position, accepts, cx)
            }))
            .on_drag_move(cx.listener(move |this, event: &DragMoveEvent<ExternalPaths>, _, cx| {
                let accepts = side == Side::Remote;
                this.drag_over(side, event.bounds, event.event.position, accepts, cx)
            }))
            .on_drop(cx.listener(move |this, rows: &DraggedRows, _, cx| {
                let target = this.landed(cx);
                if rows.side == accepts && rows.view == cx.entity() && target.is_some() {
                    this.dropped(rows, target, cx)
                }
            }))
            .on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| {
                let target = this.landed(cx);
                if side == Side::Remote && target.is_some() {
                    this.copy(Side::Local, paths.paths().to_vec(), target, cx)
                }
            }))
    }

    fn header(&self, side: Side, cx: &Context<Self>) -> Div {
        let pane = self.pane(side);
        let can_copy = self.link.is_connected() && !pane.selected.is_empty();
        // One main button: on the side with a selection, or the one used last if both have one.
        let is_main =
            can_copy && (self.active == side || self.pane(other(side)).selected.is_empty());
        let (id, label) = (("copy", side as usize), pane.copy_label(side));
        let copy = if is_main { main_button(id, label) } else { button(id, label) };
        let copy = match side {
            Side::Local => copy.icon_after(Icon::ArrowRight),
            Side::Remote => copy.icon(Icon::Back),
        };
        let copy = copy
            .enabled(can_copy)
            .on_click(cx.listener(move |this, _, _, cx| this.transfer(side, cx)));
        let (mark, title) = match side {
            Side::Local => {
                let icon = Icon::Laptop.draw(16., theme::text_quiet());
                (icon.into_any_element(), "This computer".into())
            }
            Side::Remote => (tile(&self.name, 24.).into_any_element(), self.name.clone()),
        };
        let title = strong(title).flex_1().min_w_0().shorten();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .h(px(52.))
            .pl(px(if self.lead && side == Side::Local { LEAD } else { 16. }))
            .pr_3()
            .child(mark)
            .child(title.text_size(px(15.)).line_height(px(20.)))
            .child(copy)
    }

    fn tools(&self, side: Side, cx: &Context<Self>) -> Div {
        let pane = self.pane(side);
        let id = |name: &'static str| (name, side as usize);
        let usable = self.is_usable(side);
        let folder = quiet(id("folder"), Icon::FolderPlus, "New folder").enabled(usable).on_click(
            cx.listener(move |this, _, window, cx| {
                this.ask(|field| Dialog::NewFolder(side, field), String::new(), window, cx)
            }),
        );
        let rename = quiet(id("rename"), Icon::Edit, "Rename")
            .enabled(usable && pane.selected.len() == 1)
            .on_click(cx.listener(move |this, _, window, cx| this.ask_rename(side, window, cx)));
        let delete = quiet(id("delete"), Icon::Trash, "Delete")
            .enabled(usable && !pane.selected.is_empty())
            .on_click(cx.listener(move |this, _, window, cx| this.ask_delete(side, window, cx)));
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.))
            .px_3()
            .pt(px(6.))
            .pb(px(2.))
            .children([folder, rename, delete])
            .child(detail(pane.info()).flex_1().min_w_0().truncate().pl_2().text_right())
    }

    fn list(&self, side: Side, cx: &Context<Self>) -> Div {
        let pane = self.pane(side);
        let rows = uniform_list(
            ("entries", side as usize),
            pane.entries.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                range.map(|i| this.row(side, i, cx)).collect::<Vec<_>>()
            }),
        );
        let note = match &pane.error {
            Some(e) => Some(error_text(e.clone())),
            None if pane.loaded && pane.entries.is_empty() => {
                Some(quiet_text("This folder is empty."))
            }
            None => None,
        };
        let columns = [(0.56, "Name"), (0.18, "Size"), (0.26, "Changed")];
        let columns = columns.map(|(share, name)| cell(share).child(name));
        div()
            .flex()
            .flex_1()
            .flex_col()
            .min_h_0()
            .px_2()
            .pb_2()
            .when(pane.loaded, |d| d.child(table_header(columns)))
            .children(note.map(|note| note.px_3().py(px(11.))))
            .child(rows.track_scroll(&pane.scroll).flex_1().min_h_0())
    }
}

/// In the text of a page.
fn text_width(text: &str, window: &Window) -> f32 {
    let style = window.text_style();
    let run =
        TextRun { len: text.len(), font: style.font(), color: style.color, ..TextRun::default() };
    let text = SharedString::from(text.to_string());
    f32::from(window.text_system().shape_line(text, px(13.), &[run], None).width())
}

/// Folders at the start give way in a long path, never the last one.
fn first_shown(widths: &[f32], room: f32) -> usize {
    let mut width: f32 = widths.iter().sum();
    let mut first = 0;
    while first + 1 < widths.len() && width > room {
        width -= widths[first];
        first += 1;
    }
    first
}

/// A folder of a path to click.
#[derive(Debug, PartialEq)]
struct Crumb {
    name: String,
    path: PathBuf,
    /// Between it and the one before.
    slash: bool,
}

/// Instead of the folders before `first`, the last of them stands as dots.
fn crumbs(parts: Vec<(String, PathBuf)>, first: usize) -> Vec<Crumb> {
    let mut crumbs: Vec<Crumb> = Vec::new();
    for (i, (name, path)) in parts.into_iter().enumerate().skip(first.saturating_sub(1)) {
        let name = if i < first { "…".into() } else { name };
        // The root is a slash itself.
        let slash = crumbs.last().is_some_and(|before| before.name != "/");
        crumbs.push(Crumb { name, path, slash });
    }
    crumbs
}

/// Names of the folders of a path, from the first one, with the path to each. The home folder
/// is written as `~`.
fn path_parts(path: &Path, home: Option<&Path>) -> Vec<(String, PathBuf)> {
    let mut parts = Vec::new();
    let mut whole = PathBuf::new();
    let rest = match home.and_then(|home| Some((home, path.strip_prefix(home).ok()?))) {
        Some((home, rest)) => {
            whole.push(home);
            parts.push(("~".into(), whole.clone()));
            rest
        }
        None => path,
    };
    for part in rest.components() {
        whole.push(part);
        parts.push((ssh::sanitize(&part.as_os_str().to_string_lossy()), whole.clone()));
    }
    parts
}

/// Starts at the current folder, unless it is absolute or starts with `~`.
fn typed_path(text: &str, current: &Path, home: Option<&Path>) -> PathBuf {
    let path = Path::new(text);
    normalize(&match (home, path.strip_prefix("~")) {
        (Some(home), Ok(rest)) => home.join(rest),
        _ => current.join(path),
    })
}

/// Resolves `.` and `..` in an absolute path by its text.
fn normalize(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                result.pop();
            }
            Component::CurDir => {}
            part => result.push(part),
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::sftp::Meta;

    fn entry(name: &str) -> Entry {
        let kind = if name.ends_with('/') { Kind::Dir } else { Kind::File };
        let meta = Meta { kind, size: 1000, modified: None, mode: 0o644, owner: None };
        Entry { name: name.trim_end_matches('/').into(), meta }
    }

    fn pane(path: &str, names: &[&str]) -> Pane {
        let mut pane = Pane::new();
        pane.listed(path.into(), names.iter().map(|name| entry(name)).collect());
        pane
    }

    fn selected(pane: &Pane) -> Vec<usize> {
        pane.selected.iter().copied().collect()
    }

    #[test]
    fn keeps_the_selection_in_the_same_folder() {
        let mut pane = pane("/srv", &["a/", "b", "c"]);
        assert_eq!((selected(&pane), pane.at_cursor()), (vec![], None));
        pane.pick(1, Pick::Only);
        pane.pick(2, Pick::Toggle);
        pane.listed("/srv".into(), ["c", "d", "b"].map(entry).into());
        assert_eq!((selected(&pane), pane.cursor), (vec![0, 2], 0));
        pane.listed("/other".into(), ["b", "c"].map(entry).into());
        assert!(pane.selected.is_empty());
    }

    #[test]
    fn selects_the_folder_that_was_left() {
        let mut pane = pane("/srv/www", &["x"]);
        pane.pick(0, Pick::Only);
        pane.listed("/srv".into(), ["logs/", "www/", "x"].map(entry).into());
        assert_eq!((selected(&pane), pane.at_cursor()), (vec![1], Some(1)));
    }

    #[test]
    fn clicks_select_ranges_from_the_last_plain_click() {
        let mut pane = pane("/", &["a", "b", "c", "d", "e"]);
        pane.pick(2, Pick::Only);
        pane.pick(4, Pick::Range);
        assert_eq!(selected(&pane), [2, 3, 4]);
        pane.pick(1, Pick::Range);
        assert_eq!(selected(&pane), [1, 2]);
        pane.pick(1, Pick::Toggle);
        assert_eq!((selected(&pane), pane.at_cursor()), (vec![2], None));
    }

    #[test]
    fn shift_and_arrows_grow_and_shrink_a_range() {
        let mut pane = pane("/", &["a", "b", "c", "d"]);
        pane.step("down", false);
        assert_eq!(selected(&pane), [0]);
        pane.step("down", true);
        pane.step("down", true);
        assert_eq!(selected(&pane), [0, 1, 2]);
        pane.step("up", true);
        assert_eq!(selected(&pane), [0, 1]);
        pane.step("end", false);
        assert_eq!(selected(&pane), [3]);
        pane.step("home", true);
        assert_eq!(selected(&pane), [0, 1, 2, 3]);
        pane.step("pagedown", false);
        assert_eq!(pane.at_cursor(), Some(3));
        Pane::new().step("down", false);
    }

    #[test]
    fn drags_the_selection_or_another_row_alone() {
        let mut pane = pane("/srv", &["a/", "b", "c"]);
        pane.pick(0, Pick::Only);
        pane.pick(1, Pick::Range);
        let (a, b) = (("/srv/a".into(), true), ("/srv/b".into(), false));
        assert_eq!(pane.dragged(1), [a, b]);
        assert_eq!(pane.dragged(2), [("/srv/c".into(), false)]);
    }

    #[test]
    fn describes_what_is_selected() {
        let mut pane = pane("/", &["a/", "b", "c"]);
        assert_eq!((pane.info().as_str(), &*pane.copy_label(Side::Local)), ("3 items", "Upload"));
        pane.pick(1, Pick::Only);
        pane.pick(2, Pick::Range);
        assert_eq!(pane.info(), "2 selected, 2.0 KB");
        assert_eq!(pane.copy_label(Side::Remote), "Download 2 files");
        pane.select_all();
        assert_eq!(pane.info(), "3 selected");
        assert_eq!(pane.copy_label(Side::Local), "Upload 3 items");
        assert_eq!(Pane::new().info(), "");
    }

    #[test]
    fn understands_typed_paths() {
        let typed = |text| typed_path(text, Path::new("/srv/www"), Some(Path::new("/home/me")));
        assert_eq!(typed("../logs"), Path::new("/srv/logs"));
        assert_eq!(typed("/etc"), Path::new("/etc"));
        assert_eq!((typed("~"), typed("~/a")), ("/home/me".into(), "/home/me/a".into()));
        assert_eq!(typed_path("~", Path::new("/srv"), None), Path::new("/srv/~"));
    }

    #[test]
    fn normalizes_paths() {
        assert_eq!(normalize(Path::new("/a/b/../c/./d/")), Path::new("/a/c/d"));
        assert_eq!(normalize(Path::new("/..")), Path::new("/"));
    }

    #[test]
    fn long_paths_lose_their_start() {
        assert_eq!(first_shown(&[10., 20., 30.], 60.), 0);
        assert_eq!(first_shown(&[10., 20., 30.], 50.), 1);
        assert_eq!(first_shown(&[10., 20., 30.], 1.), 2);
        assert_eq!(first_shown(&[], 1.), 0);
    }

    #[test]
    fn leads_to_all_folders_that_are_shown() {
        let shown = |path: &str, first| -> String {
            let crumbs = crumbs(path_parts(Path::new(path), None), first);
            let part = |c: &Crumb| format!("{}{}", if c.slash { "/" } else { "" }, c.name);
            crumbs.iter().map(part).collect()
        };
        assert_eq!(shown("/srv/www/a", 0), "/srv/www/a");
        assert_eq!(shown("/srv/www/a", 1), "…/srv/www/a");
        assert_eq!(shown("/srv/www/a", 3), "…/a");
        assert_eq!((shown("/", 0), shown("", 0)), ("/".into(), "".into()));
        let crumbs = crumbs(path_parts(Path::new("/srv/www/a"), None), 3);
        assert_eq!(crumbs[0].path, Path::new("/srv/www"));
    }

    #[test]
    fn splits_paths_into_folders() {
        let names = |path: &str, home: Option<&str>| -> Vec<String> {
            let parts = path_parts(Path::new(path), home.map(Path::new));
            parts.into_iter().map(|(name, _)| name).collect()
        };
        assert_eq!(names("/srv/www", None), ["/", "srv", "www"]);
        assert_eq!(names("/", None), ["/"]);
        assert_eq!(names("/home/me/a", Some("/home/me")), ["~", "a"]);
        assert_eq!(names("/home/you", Some("/home/me")), ["/", "home", "you"]);
        let parts = path_parts(Path::new("/home/me/a/b"), Some(Path::new("/home/me")));
        assert_eq!(parts[1].1, Path::new("/home/me/a"));
    }
}
