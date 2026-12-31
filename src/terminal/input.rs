//! Turns keys, the mouse and input methods into what the server gets.

use std::ops::Range;

use alacritty_terminal::grid::Scroll;
use alacritty_terminal::index::{Column, Point as GridPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::{TermMode, point_to_viewport, viewport_to_point};
use gpui::{
    Bounds, ClipboardItem, Context, EntityInputHandler, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollEvent, UTF16Selection, Window,
};

use super::{State, TerminalView, keys};
use crate::core::ssh::Command;
use crate::settings;
use crate::terminal::screen::GridSize;

/// How a button is called in reports to programs that handle the mouse.
fn code(button: MouseButton) -> u8 {
    match button {
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
        _ => 0,
    }
}

/// Buttons whose press was reported to the program, the last one at the end.
#[derive(Default)]
pub(super) struct Pressed(Vec<u8>);

impl Pressed {
    fn press(&mut self, button: u8) {
        self.release(button);
        self.0.push(button);
    }

    /// Whether it was pressed.
    fn release(&mut self, button: u8) -> bool {
        let before = self.0.len();
        self.0.retain(|pressed| *pressed != button);
        self.0.len() < before
    }

    /// The one that a movement is reported with.
    fn last(&self) -> Option<u8> {
        self.0.last().copied()
    }
}

impl TerminalView {
    /// Puts text at the prompt as if pasted.
    pub fn insert(&mut self, text: &str, cx: &mut Context<Self>) {
        if let State::Connected = self.state {
            self.before_input(cx);
            self.send(keys::encode_paste(text, self.screen.mode()));
        }
    }

    fn type_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if let State::Connected = self.state {
            self.before_input(cx);
            self.send(text.as_bytes().to_vec());
        }
    }

    /// Goes back to the prompt. What is typed appears once the server sends it back.
    fn before_input(&mut self, cx: &mut Context<Self>) {
        let term = &mut self.screen.term;
        let is_away = term.grid().display_offset() != 0;
        if term.selection.take().is_some() || is_away {
            term.scroll_display(Scroll::Bottom);
            cx.notify();
        }
    }

    pub(super) fn key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        let m = &ks.modifiers;
        let shortcut = if cfg!(target_os = "macos") {
            m.platform && !m.control && !m.alt
        } else {
            m.control && m.shift && !m.alt
        };
        if shortcut {
            match ks.key.as_str() {
                "c" => self.copy(cx),
                "v" => self.paste(cx),
                "0" | ")" => {
                    let usual = settings::Settings::default().text_size;
                    // Only a convenience, so a failure to save it is not worth a message.
                    let _ = settings::change(cx, |settings| settings.text_size = usual);
                }
                _ => return,
            }
            cx.stop_propagation();
            return;
        }
        if event.prefer_character_input {
            return;
        }

        match &mut self.state {
            State::Connected => {
                let bytes = keys::encode(ks, self.screen.mode()).or_else(|| {
                    // macOS holds back repeats of letters to offer accents; a terminal wants them.
                    let plain = event.is_held && !m.platform && !m.alt;
                    plain.then(|| ks.key_char.clone().map(String::into_bytes)).flatten()
                });
                let Some(bytes) = bytes else { return };
                self.before_input(cx);
                self.send(bytes);
            }
            State::Reconnecting { .. } => match ks.key.as_str() {
                "enter" => self.command(Command::Retry),
                "escape" => self.command(Command::Stop),
                _ => return,
            },
            State::Closed(_) if ks.key == "enter" && !m.modified() => self.connect(window, cx),
            State::Closed(_) | State::Connecting => return,
        }
        cx.stop_propagation();
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.screen.term.selection_to_string().filter(|t| !t.is_empty()) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.insert(&text, cx);
        }
    }

    /// Viewport cell under the mouse and which half of it was hit.
    fn cell_at(&self, position: Point<Pixels>) -> (GridPoint<usize>, Side) {
        let GridSize { cols, rows } = self.screen.size();
        let x = ((position.x - self.origin.x) / self.cell.width).max(0.);
        let y = ((position.y - self.origin.y) / self.cell.height).max(0.);
        let side = if x >= cols as f32 || x.fract() >= 0.5 { Side::Right } else { Side::Left };
        (GridPoint::new((y as usize).min(rows - 1), Column((x as usize).min(cols - 1))), side)
    }

    fn grid_point(&self, cell: GridPoint<usize>) -> GridPoint {
        viewport_to_point(self.screen.term.grid().display_offset(), cell)
    }

    /// Whether mouse events belong to the remote program. Shift overrides.
    fn mouse_is_remote(&self, shift: bool) -> bool {
        let mode = self.screen.mode();
        !shift && mode.intersects(TermMode::MOUSE_MODE) && mode.contains(TermMode::SGR_MOUSE)
    }

    fn report_mouse(&self, button: u8, cell: GridPoint<usize>, pressed: bool) {
        let end = if pressed { 'M' } else { 'm' };
        let text = format!("\x1b[<{button};{};{}{end}", cell.column.0 + 1, cell.line + 1);
        self.send(text.into_bytes());
    }

    pub(super) fn mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus.focus(window, cx);
        let (cell, side) = self.cell_at(event.position);
        if self.mouse_is_remote(event.modifiers.shift) {
            let button = code(event.button);
            self.pressed.press(button);
            self.last_mouse_cell = Some(cell);
            return self.report_mouse(button, cell, true);
        }
        if event.button != MouseButton::Left {
            return;
        }
        let kind = match event.click_count {
            2 => SelectionType::Semantic,
            n if n > 2 => SelectionType::Lines,
            _ => SelectionType::Simple,
        };
        let point = self.grid_point(cell);
        self.screen.term.selection = Some(Selection::new(kind, point, side));
        self.selecting = Some((point, side));
        cx.notify();
    }

    pub(super) fn mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (cell, side) = self.cell_at(event.position);
        if let Some(last) = self.selecting {
            let end = (self.grid_point(cell), side);
            if let Some(selection) = &mut self.screen.term.selection
                && last != end
            {
                selection.update(end.0, end.1);
                self.selecting = Some(end);
                cx.notify();
            }
            return;
        }
        if !self.mouse_is_remote(event.modifiers.shift) || self.last_mouse_cell == Some(cell) {
            return;
        }
        let mode = self.screen.mode();
        self.last_mouse_cell = Some(cell);
        match self.pressed.last() {
            Some(b) if mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION) => {
                self.report_mouse(32 + b, cell, true)
            }
            None if mode.contains(TermMode::MOUSE_MOTION) => self.report_mouse(35, cell, true),
            _ => {}
        }
    }

    pub(super) fn mouse_up(&mut self, event: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        let button = code(event.button);
        if self.pressed.release(button) {
            let (cell, _) = self.cell_at(event.position);
            self.report_mouse(button, cell, false);
        }
        if event.button == MouseButton::Left && self.selecting.take().is_some() {
            // One without any text draws nothing, but would be copied.
            self.screen.term.selection.take_if(|selection| selection.is_empty());
        }
    }

    pub(super) fn scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(self.cell.height).y;
        self.scroll_rest += delta / self.cell.height;
        let lines = self.scroll_rest.trunc();
        self.scroll_rest -= lines;
        let lines = lines as i32;
        if lines == 0 {
            return;
        }
        let mode = self.screen.mode();
        if self.mouse_is_remote(event.modifiers.shift) {
            let (cell, _) = self.cell_at(event.position);
            for _ in 0..lines.abs() {
                self.report_mouse(if lines > 0 { 64 } else { 65 }, cell, true);
            }
        } else if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
            // Full-screen programs such as less have no scrollback: send arrows.
            let arrow = if lines > 0 { b"\x1bOA" } else { b"\x1bOB" };
            self.send(arrow.repeat(lines.unsigned_abs() as usize));
        } else {
            self.screen.term.scroll_display(Scroll::Delta(lines));
            cx.notify();
        }
    }
}

/// The terminal has no editable document; only composition is reported.
impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: 0..0, reversed: false })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|m| 0..m.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.marked.take().is_some() {
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.unmark_text(window, cx);
        self.type_text(text, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = Some(text.to_string()).filter(|t| !t.is_empty());
        cx.notify();
    }

    /// Where the input method should show its candidate window.
    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let cursor = self.screen.term.grid().cursor.point;
        let at = point_to_viewport(self.screen.term.grid().display_offset(), cursor)?;
        Some(Bounds::new(self.cell_origin(at.line, at.column.0), self.cell))
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn releases_only_buttons_that_were_pressed() {
        let mut pressed = Pressed::default();
        assert!(!pressed.release(0));
        pressed.press(0);
        pressed.press(2);
        assert_eq!(pressed.last(), Some(2));
        assert!(pressed.release(0) && !pressed.release(0));
        assert_eq!(pressed.last(), Some(2));
        assert!(pressed.release(2));
        assert_eq!(pressed.last(), None);
    }
}
