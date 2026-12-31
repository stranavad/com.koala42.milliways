//! Text input, of one line or of several.

mod editor;

use std::ops::Range;

use gpui::{
    App, Bounds, ClipboardItem, ContentMask, Context, CursorStyle, ElementInputHandler,
    EntityInputHandler, EventEmitter, FocusHandle, Focusable, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, SharedString, TextAlign, TextRun,
    UTF16Selection, UnderlineStyle, Window, WrappedLine, canvas, div, fill, point, prelude::*, px,
    size,
};

use self::editor::Editor;
use crate::ui::icons::Icon;
use crate::ui::theme;
use crate::ui::widgets::{BODY, MONO};

const DOT: &str = "•";

/// Enter was pressed; in a field of several lines with ⌘ or Ctrl.
pub struct Submitted;
/// The user or the app changed the text.
pub struct Changed;

/// How it looks. All sizes in pixels.
#[derive(Clone, Copy, PartialEq)]
enum Look {
    Framed,
    /// Inside of something that has a frame of its own.
    Bare,
}

struct Drawn {
    lines: Vec<WrappedLine>,
    origin: Point<Pixels>,
    line_height: Pixels,
    height: Pixels,
}

pub struct TextField {
    focus: FocusHandle,
    editor: Editor,
    placeholder: SharedString,
    mono: bool,
    look: Look,
    icon: Option<Icon>,
    height: f32,
    text_size: (f32, f32),
    /// Draws the border in the color of an error.
    pub invalid: bool,
    selecting: bool,
    scroll: Point<Pixels>,
    /// As last drawn, for positions of the mouse and of the input method.
    drawn: Option<Drawn>,
}

impl EventEmitter<Submitted> for TextField {}
impl EventEmitter<Changed> for TextField {}

impl Focusable for TextField {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TextField {
    pub fn new(placeholder: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle().tab_stop(true).tab_index(0),
            editor: Editor::default(),
            placeholder: placeholder.into(),
            mono: false,
            look: Look::Framed,
            icon: None,
            height: 36.,
            text_size: BODY,
            invalid: false,
            selecting: false,
            scroll: Point::default(),
            drawn: None,
        }
    }

    pub fn with_text(
        placeholder: impl Into<SharedString>,
        text: impl Into<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut field = Self::new(placeholder, cx);
        field.editor.set_text(text.into());
        field
    }

    /// Shows dots instead of the text.
    pub fn secret(mut self) -> Self {
        self.editor.secret = true;
        self
    }

    pub fn several_lines(mut self, height: f32) -> Self {
        (self.editor.several_lines, self.height) = (true, height);
        self
    }

    pub fn mono(mut self) -> Self {
        self.mono = true;
        self
    }

    pub fn height(mut self, height: f32) -> Self {
        self.height = height;
        self
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Without a frame, in text of this size and line height.
    pub fn bare(mut self, text_size: (f32, f32)) -> Self {
        (self.look, self.text_size) = (Look::Bare, text_size);
        self
    }

    pub fn text(&self) -> &str {
        self.editor.text()
    }

    pub fn set_text(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.editor.set_text(text.into());
        self.scroll = Point::default();
        cx.emit(Changed);
        cx.notify();
    }

    pub fn set_placeholder(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        let text = text.into();
        if self.placeholder != text {
            self.placeholder = text;
            cx.notify();
        }
    }

    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        self.editor.select_all();
        cx.notify();
    }

    /// The place one drawn line above or below.
    fn vertical(&self, lines: f32) -> usize {
        let Some(drawn) = &self.drawn else { return self.editor.cursor() };
        let at = drawn.position(self.shown(self.editor.cursor()));
        let y = at.y + drawn.line_height * (lines + 0.5);
        if y < px(0.) {
            0
        } else if y > drawn.height {
            self.text().len()
        } else {
            self.hidden(drawn.index(point(at.x, y)))
        }
    }

    fn copy(&self, cx: &mut Context<Self>) -> bool {
        let range = self.editor.selection();
        if range.is_empty() || self.editor.secret {
            return false;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(self.text()[range].to_string()));
        true
    }

    fn paste(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return false;
        };
        self.editor.end_typing();
        let changed = self.editor.replace(None, &text).is_some();
        self.editor.end_typing();
        changed
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let m = &event.keystroke.modifiers;
        let mac = cfg!(target_os = "macos");
        let command = if mac { m.platform && !m.control } else { m.control && !m.alt };
        // Moves by words: Alt on macOS, Ctrl elsewhere.
        let word = if mac { m.alt } else { m.control };
        let several_lines = self.editor.several_lines;
        let key = event.keystroke.key.as_str();
        let changed = match key {
            "enter" if !several_lines || command => {
                cx.emit(Submitted);
                false
            }
            "enter" if !m.modified() || m.shift => self.editor.replace(None, "\n").is_some(),
            "a" if command && !m.shift => {
                self.editor.select_all();
                false
            }
            "c" if command && !m.shift => {
                self.copy(cx);
                false
            }
            "x" if command && !m.shift => {
                self.copy(cx) && self.editor.remove(self.editor.selection())
            }
            "v" if command => self.paste(cx),
            "z" if command && m.shift => self.editor.redo(),
            "z" if command => self.editor.undo(),
            "backspace" | "delete" => {
                let range = self.deleted_by(key, command && mac, word);
                self.editor.remove(range)
            }
            _ => match self.moved_by(key, command, word, m.control, m.shift) {
                Some(to) => {
                    self.editor.move_to(to, m.shift);
                    false
                }
                None => return,
            },
        };
        if changed {
            cx.emit(Changed);
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// What Backspace or Delete removes: the selection, or else a character, a word or the line.
    fn deleted_by(&self, key: &str, line: bool, word: bool) -> Range<usize> {
        let editor = &self.editor;
        let (selection, cursor) = (editor.selection(), editor.cursor());
        match key {
            _ if !selection.is_empty() => selection,
            "backspace" if line => editor.line_start()..cursor,
            "backspace" if word => editor.word_before()..cursor,
            "backspace" => editor.previous()..cursor,
            _ if word => cursor..editor.word_after(),
            _ => cursor..editor.next(),
        }
    }

    /// Where a key leads the cursor, if it does.
    fn moved_by(
        &self,
        key: &str,
        command: bool,
        word: bool,
        control: bool,
        select: bool,
    ) -> Option<usize> {
        let editor = &self.editor;
        let line = command && cfg!(target_os = "macos");
        let selection = editor.selection();
        // Without Shift the first press only ends the selection, at that side.
        let leaves = !selection.is_empty() && !select;
        Some(match key {
            "home" => editor.line_start(),
            "end" => editor.line_end(),
            "left" if line => editor.line_start(),
            "right" if line => editor.line_end(),
            "left" if word => editor.word_before(),
            "right" if word => editor.word_after(),
            "left" if leaves => selection.start,
            "right" if leaves => selection.end,
            "left" if !control => editor.previous(),
            "right" if !control => editor.next(),
            "up" if editor.several_lines && command => 0,
            "down" if editor.several_lines && command => self.text().len(),
            "up" if editor.several_lines => self.vertical(-1.),
            "down" if editor.several_lines => self.vertical(1.),
            _ => return None,
        })
    }

    fn index_at(&self, position: Point<Pixels>) -> usize {
        self.drawn.as_ref().map_or(0, |drawn| self.hidden(drawn.index(position - drawn.origin)))
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        window.prevent_default();
        // It may lie in a place that moves the window.
        cx.stop_propagation();
        let at = self.index_at(event.position);
        match event.click_count {
            1 => {
                self.editor.move_to(at, event.modifiers.shift);
                self.selecting = true;
            }
            2 if !self.editor.secret => self.editor.select_word(at),
            _ => self.select_all(cx),
        }
        cx.notify();
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if event.pressed_button != Some(MouseButton::Left) {
            self.selecting = false;
        } else {
            let at = self.index_at(event.position);
            if at != self.editor.cursor() {
                self.editor.move_to(at, true);
                cx.notify();
            }
        }
    }

    /// Offset in the displayed text for one in the real text.
    fn shown(&self, offset: usize) -> usize {
        if self.editor.secret { self.text()[..offset].chars().count() * DOT.len() } else { offset }
    }

    /// The reverse of `shown`.
    fn hidden(&self, offset: usize) -> usize {
        let text = self.text();
        if self.editor.secret {
            let index = offset / DOT.len();
            text.char_indices().nth(index).map_or(text.len(), |(i, _)| i)
        } else {
            let offset = offset.min(text.len());
            // Glyphs may cover several characters.
            (0..=offset).rev().find(|i| text.is_char_boundary(*i)).unwrap_or(0)
        }
    }

    fn shape(&self, width: Pixels, window: &Window) -> Vec<WrappedLine> {
        let style = window.text_style();
        let empty = self.text().is_empty();
        let color = if empty { theme::text_quiet() } else { theme::text() };
        let run = |len, underline| TextRun {
            len,
            font: style.font(),
            color: color.into(),
            background_color: None,
            underline,
            strikethrough: None,
        };
        let (text, runs): (SharedString, Vec<TextRun>) = if empty {
            (self.placeholder.clone(), vec![run(self.placeholder.len(), None)])
        } else {
            let marked = self.editor.marked().unwrap_or(0..0);
            let marked = self.shown(marked.start)..self.shown(marked.end);
            let text = if self.editor.secret {
                DOT.repeat(self.text().chars().count())
            } else {
                self.text().to_string()
            };
            let underline = UnderlineStyle { thickness: px(1.), ..Default::default() };
            let runs = vec![
                run(marked.start, None),
                run(marked.len(), Some(underline)),
                run(text.len() - marked.end, None),
            ];
            (text.into(), runs)
        };
        let wrap = self.editor.several_lines.then_some(width);
        let shaped = window.text_system().shape_text(text, px(self.text_size.0), &runs, wrap, None);
        shaped.map_or(vec![], |lines| lines.into_vec())
    }

    /// Lays out the text and scrolls so that the cursor stays visible.
    fn layout(&mut self, bounds: Bounds<Pixels>, focused: bool, window: &Window) {
        let lines = self.shape(bounds.size.width, window);
        let line_height = px(self.text_size.1);
        let height = lines.iter().fold(px(0.), |sum, line| sum + line.size(line_height).height);
        let mut drawn = Drawn { lines, origin: bounds.origin, line_height, height };
        let cursor = drawn.position(self.shown(self.editor.cursor()));
        if !focused || self.text().is_empty() {
            self.scroll = Point::default();
        } else if self.editor.several_lines {
            let most = (height - bounds.size.height).max(px(0.));
            let least = cursor.y + line_height - bounds.size.height;
            self.scroll.y = self.scroll.y.max(least).min(cursor.y).clamp(px(0.), most);
        } else {
            let room = bounds.size.width - px(2.);
            let width = drawn.lines.first().map_or(px(0.), |line| line.width());
            let most = (width - room).max(px(0.));
            self.scroll.x = self.scroll.x.max(cursor.x - room).min(cursor.x).clamp(px(0.), most);
        }
        drawn.origin -= self.scroll;
        self.drawn = Some(drawn);
    }

    fn paint(&self, bounds: Bounds<Pixels>, focused: bool, window: &mut Window, cx: &mut App) {
        let Some(drawn) = &self.drawn else { return };
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            let selection = self.editor.selection();
            if focused && !selection.is_empty() {
                let range = self.shown(selection.start)..self.shown(selection.end);
                for area in drawn.areas(range, bounds) {
                    window.paint_quad(fill(area, theme::text_selection()));
                }
            }
            let mut origin = drawn.origin;
            for line in &drawn.lines {
                let _ = line.paint(origin, drawn.line_height, TextAlign::Left, None, window, cx);
                origin.y += line.size(drawn.line_height).height;
            }
            if focused && window.is_window_active() {
                let at = drawn.position(self.shown(self.editor.cursor())) + drawn.origin;
                let area = size(px(1.5), drawn.line_height - px(2.));
                let at = point(at.x, at.y + px(1.));
                window.paint_quad(fill(Bounds::new(at, area), theme::accent()));
            }
        });
    }
}

impl Drawn {
    /// Lines with the offset of their first byte and their distance from the top.
    fn placed(&self) -> impl Iterator<Item = (usize, Pixels, &WrappedLine)> {
        let (mut offset, mut y) = (0, px(0.));
        self.lines.iter().map(move |line| {
            let placed = (offset, y, line);
            offset += line.len() + 1;
            y += line.size(self.line_height).height;
            placed
        })
    }

    fn position(&self, index: usize) -> Point<Pixels> {
        for (offset, y, line) in self.placed() {
            if index <= offset + line.len() {
                let at = line.position_for_index(index - offset, self.line_height);
                return at.unwrap_or_default() + point(px(0.), y);
            }
        }
        point(px(0.), px(0.))
    }

    fn index(&self, at: Point<Pixels>) -> usize {
        let mut last = 0;
        for (offset, y, line) in self.placed() {
            let height = line.size(self.line_height).height;
            if at.y < y + height || self.lines.len() == 1 {
                // Above and below the text the nearest line counts.
                let inside = (at.y - y).clamp(px(0.), height - px(1.));
                let found = line.closest_index_for_position(point(at.x, inside), self.line_height);
                return offset + found.unwrap_or_else(|index| index);
            }
            last = offset + line.len();
        }
        last
    }

    /// Rectangles that cover a range, one for each drawn row.
    fn areas(&self, range: Range<usize>, bounds: Bounds<Pixels>) -> Vec<Bounds<Pixels>> {
        let (start, end) = (self.position(range.start), self.position(range.end));
        let mut areas = Vec::new();
        let mut y = start.y;
        while y <= end.y {
            let left = if y == start.y { start.x } else { px(0.) };
            let right = if y == end.y { end.x } else { bounds.size.width };
            let at = point(self.origin.x + left, self.origin.y + y);
            areas.push(Bounds::new(at, size((right - left).max(px(2.)), self.line_height)));
            y += self.line_height;
        }
        areas
    }
}

impl Render for TextField {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus.is_focused(window);
        let border = match (self.invalid, focused) {
            (true, _) => theme::danger(),
            (_, true) => theme::accent(),
            _ => theme::field_border(),
        };
        let line_height = px(self.text_size.1);
        let (layout, view, focus) = (cx.entity(), cx.entity(), self.focus.clone());
        let selecting = self.selecting;
        let text = canvas(
            move |bounds, window, cx| {
                layout.update(cx, |field, _| field.layout(bounds, focused, window))
            },
            move |bounds, _, window, cx| {
                view.clone().update(cx, |field, cx| field.paint(bounds, focused, window, cx));
                if selecting {
                    let view = view.clone();
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                        if phase.bubble() {
                            view.update(cx, |field, cx| field.mouse_move(event, cx));
                        }
                    });
                }
                window.handle_input(&focus, ElementInputHandler::new(bounds, view), cx);
            },
        );
        let text =
            if self.editor.several_lines { text.size_full() } else { text.w_full().h(line_height) };
        let stop = |this: &mut Self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>| {
            this.selecting = false;
        };
        div()
            .w_full()
            .h(px(self.height))
            .flex()
            .gap_2()
            .overflow_hidden()
            .text_size(px(self.text_size.0))
            .line_height(line_height)
            .when(self.mono, |d| d.font_family(MONO))
            .when(!self.editor.several_lines, |d| d.items_center())
            .map(|d| match self.look {
                Look::Bare => d,
                Look::Framed => d
                    .px(px(if self.height < 34. { 9. } else { 11. }))
                    .when(self.editor.several_lines, |d| d.py(px(9.)))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(border)
                    .bg(theme::window()),
            })
            .cursor(CursorStyle::IBeam)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(stop))
            .on_mouse_up_out(MouseButton::Left, cx.listener(stop))
            .children(self.icon.map(|icon| icon.draw(16., theme::text_quiet())))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .when(self.editor.several_lines, |d| d.h_full())
                    .child(text),
            )
    }
}

impl EntityInputHandler for TextField {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let bytes = self.editor.bytes_of_utf16(range);
        *adjusted = Some(self.editor.utf16_of_bytes(bytes.clone()));
        Some(self.text()[bytes].to_string())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let range = self.editor.utf16_of_bytes(self.editor.selection());
        Some(UTF16Selection { range, reversed: self.editor.is_reversed() })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.editor.marked().map(|range| self.editor.utf16_of_bytes(range))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.editor.mark(None);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range.map(|range| self.editor.bytes_of_utf16(range));
        if self.editor.replace(range, text).is_some() {
            cx.emit(Changed);
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range.map(|range| self.editor.bytes_of_utf16(range));
        let new = self.editor.replace(range, text);
        if new.is_some() {
            cx.emit(Changed);
        }
        self.editor.mark(new);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let drawn = self.drawn.as_ref()?;
        let at = drawn.position(self.shown(self.editor.bytes_of_utf16(range).start)) + drawn.origin;
        Some(Bounds::new(at, size(px(1.), drawn.line_height)))
    }

    fn character_index_for_point(
        &mut self,
        position: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        self.drawn.as_ref()?;
        let at = self.index_at(position);
        Some(self.editor.utf16_of_bytes(at..at).start)
    }
}
