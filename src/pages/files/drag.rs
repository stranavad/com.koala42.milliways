//! Dragging files from one side to the other, and into other programs.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{
    Context, Div, Entity, ExternalDragPayload, FileDragPaths, Pixels, Point, Window, div,
    prelude::*, px,
};

use super::FilesView;
use crate::core::sftp::Side;
use crate::core::ssh;
use crate::ui::widgets::{ROW, drop_frame, drop_label};

/// Rows being dragged: the selected ones, or another one alone.
#[derive(Clone)]
pub(super) struct DraggedRows {
    pub(super) view: Entity<FilesView>,
    pub(super) side: Side,
    /// Paths, and which of them are folders. Filled when the drag starts.
    pub(super) files: Rc<RefCell<Vec<(PathBuf, bool)>>>,
}

impl FilesView {
    pub(super) fn dropped(
        &mut self,
        rows: &DraggedRows,
        target: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let sources = rows.files.borrow().iter().map(|(path, _)| path.clone()).collect();
        self.copy(rows.side, sources, target, cx);
    }

    /// The drag leaves the window.
    pub(super) fn drag_out(
        &mut self,
        rows: &DraggedRows,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<ExternalDragPayload> {
        let files = rows.files.borrow().clone();
        if rows.side == Side::Local {
            return Some(ExternalDragPayload::Files(FileDragPaths::new(files)));
        }
        #[cfg(target_os = "macos")]
        self.hand_over(files, false, window, cx);
        #[cfg(not(target_os = "macos"))]
        let _ = (window, cx);
        None
    }

    /// Follows something dragged over one side.
    pub(super) fn drag_over(
        &mut self,
        side: Side,
        bounds: gpui::Bounds<Pixels>,
        at: Point<Pixels>,
        accepts: bool,
        cx: &mut Context<Self>,
    ) {
        let pane = self.pane(side);
        let landing = (accepts && self.is_usable(side) && bounds.contains(&at)).then(|| {
            let list = pane.scroll.0.borrow();
            let area = list.base_handle.bounds();
            let row = (at.y - area.origin.y - list.base_handle.offset().y) / px(ROW);
            let row = (area.contains(&at) && row >= 0.).then_some(row as usize);
            let is_folder =
                |row: &usize| pane.entries.get(*row).is_some_and(|e| e.meta.kind.is_dir());
            (side, row.filter(is_folder))
        });
        let is_here = self.landing.is_some_and(|(there, _)| there == side);
        // The other side may have it already.
        if (landing.is_some() || is_here) && self.landing != landing {
            self.landing = landing;
            cx.notify();
        }
    }

    /// The folder something was dropped on.
    pub(super) fn landed(&mut self, cx: &mut Context<Self>) -> Option<PathBuf> {
        cx.notify();
        let (side, row) = self.landing.take()?;
        Some(self.folder_at(side, row))
    }

    /// The one in a row, or else the one that is shown.
    fn folder_at(&self, side: Side, row: Option<usize>) -> PathBuf {
        let pane = self.pane(side);
        let entry = row.and_then(|row| pane.entries.get(row));
        entry.map_or_else(|| pane.path.clone(), |entry| pane.path.join(&entry.name))
    }
}

impl FilesView {
    /// Where something dragged will land. The rows stay readable, as a folder among them can be
    /// the target too.
    pub(super) fn target(&self, side: Side, cx: &Context<Self>) -> Option<Div> {
        let (there, row) = self.landing.filter(|_| cx.has_active_drag())?;
        if there != side {
            return None;
        }
        let path = self.folder_at(side, row);
        let verb = if side == Side::Local { "Download" } else { "Upload" };
        let path = ssh::sanitize(&path.to_string_lossy());
        let place = div().absolute().inset_0().p(px(6.)).flex().items_end().justify_center();
        let place = place.when(row.is_none(), |d| d.child(drop_frame().absolute().inset(px(3.))));
        Some(place.child(drop_label(format!("{verb} to {path}")).max_w_full().mb(px(12.))))
    }
}
