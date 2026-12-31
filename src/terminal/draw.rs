//! Draws the grid: backgrounds, runs of text and the cursor.

use alacritty_terminal::index::Point as GridPoint;
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{RenderableContent, RenderableCursor, point_to_viewport};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Rgb};
use gpui::{
    App, BorderStyle, Bounds, Font, FontFeatures, FontStyle, FontWeight, Hsla, PaintQuad, Pixels,
    Point, Rgba, ShapedLine, StrikethroughStyle, TextAlign, TextRun, UnderlineStyle, Window, fill,
    font, outline, point, px, rgb, size,
};

use super::TerminalView;
use super::screen::{GridSize, default_color, dim};
use crate::core::ssh::Command;
use crate::settings;
use crate::ui::theme;

/// Of a line, for each pixel of the text size.
pub const LINE_HEIGHT: f32 = 1.55;

/// A color of the terminal's palette, unless a program has changed it.
pub fn palette(color: NamedColor) -> Rgba {
    rgba(default_color(color as usize))
}

/// Everything needed to draw one frame, computed before painting.
#[derive(Default)]
pub(super) struct Frame {
    backgrounds: Vec<PaintQuad>,
    text: Vec<(Point<Pixels>, ShapedLine)>,
    cursor: Option<PaintQuad>,
}

/// How a character looks, apart from its background. Compared for every cell, so it is small.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Style {
    color: Rgb,
    /// Only those in [`Style::FLAGS`].
    flags: Flags,
    underline: Option<Rgb>,
}

impl Style {
    const LINES: Flags = Flags::ALL_UNDERLINES.union(Flags::STRIKEOUT);
    const FLAGS: Flags = Self::LINES.union(Flags::BOLD).union(Flags::ITALIC);

    /// Without a line through or below them, spaces draw nothing.
    fn shows_spaces(self) -> bool {
        self.flags.intersects(Self::LINES)
    }

    fn run(self, len: usize, base: &Font) -> TextRun {
        let mut font = base.clone();
        if self.flags.contains(Flags::BOLD) {
            font.weight = FontWeight::BOLD;
        }
        if self.flags.contains(Flags::ITALIC) {
            font.style = FontStyle::Italic;
        }
        let underline = self.flags.intersects(Flags::ALL_UNDERLINES).then(|| UnderlineStyle {
            thickness: px(1.),
            color: self.underline.map(hsla),
            wavy: self.flags.contains(Flags::UNDERCURL),
        });
        let strikethrough = self
            .flags
            .contains(Flags::STRIKEOUT)
            .then(|| StrikethroughStyle { thickness: px(1.), color: None });
        let color = hsla(self.color);
        TextRun { len, font, color, background_color: None, underline, strikethrough }
    }
}

/// Consecutive cells of one row, shaped together.
#[derive(Default)]
struct Batch {
    row: usize,
    col: usize,
    next_col: usize,
    text: String,
    /// Styles, and how many bytes of the text have them.
    runs: Vec<(Style, usize)>,
}

impl Batch {
    fn at(row: usize, col: usize) -> Self {
        Self { row, col, next_col: col, ..Self::default() }
    }

    fn continues_at(&self, row: usize, col: usize) -> bool {
        (self.row, self.next_col) == (row, col)
    }

    fn push(&mut self, c: char, style: Style) {
        self.text.push(c);
        self.next_col += 1;
        match self.runs.last_mut() {
            Some((last, len)) if *last == style => *len += c.len_utf8(),
            _ => self.runs.push((style, c.len_utf8())),
        }
    }

    /// Adds a character that is drawn over the last one.
    fn combine(&mut self, c: char) {
        if let Some((_, len)) = self.runs.last_mut() {
            self.text.push(c);
            *len += c.len_utf8();
        }
    }

    /// Cuts off spaces at the end that draw nothing.
    fn trim(&mut self) {
        while let Some((_, len)) = self.runs.last_mut().filter(|(style, _)| !style.shows_spaces()) {
            let start = self.text.len() - *len;
            *len = self.text[start..].trim_end_matches(' ').len();
            self.text.truncate(start + *len);
            if *len > 0 {
                return;
            }
            self.runs.pop();
        }
    }
}

/// Cells of one row with the same background.
struct Strip {
    row: usize,
    start: usize,
    end: usize,
    color: Rgb,
}

impl TerminalView {
    /// Fits the grid to the window, then lays out all visible cells.
    pub(super) fn layout(
        &mut self,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &App,
    ) -> Frame {
        self.fit(bounds, window, cx);
        let content = self.screen.term.renderable_content();
        let focused = self.focus.is_focused(window) && window.is_window_active();
        let cursor = content.cursor;
        let cursor_at = point_to_viewport(content.display_offset, cursor.point)
            .filter(|p| p.line < self.screen.size().rows && cursor.shape != CursorShape::Hidden);
        let is_block = focused && cursor.shape == CursorShape::Block && self.marked.is_none();
        let mut frame = self.cells(content, cursor_at.filter(|_| is_block), window);
        if let Some(at) = cursor_at {
            frame.cursor = self.cursor(at, cursor, focused);
            frame.text.extend(self.composed(at, window));
        }
        frame
    }

    /// Takes over the size of the window and of the text.
    fn fit(&mut self, bounds: Bounds<Pixels>, window: &Window, cx: &App) {
        let settings = settings::get(cx);
        let font_size = px(settings.text_size);
        self.font_size = font_size;
        self.font =
            Font { features: FontFeatures::disable_ligatures(), ..font(settings.font_family()) };
        let text_system = window.text_system();
        let font_id = text_system.resolve_font(&self.font);
        let width =
            text_system.advance(font_id, font_size, 'm').map_or(font_size * 0.6, |s| s.width);
        self.cell = size(width, (font_size * LINE_HEIGHT).round());
        self.origin = bounds.origin;

        let grid = GridSize {
            cols: ((bounds.size.width / self.cell.width) as usize).max(2),
            rows: ((bounds.size.height / self.cell.height) as usize).max(1),
        };
        let cell_px = (f32::from(self.cell.width) as u16, f32::from(self.cell.height) as u16);
        if self.screen.resize(grid, cell_px) {
            self.command(Command::Resize(self.pty_size()));
        }
    }

    /// Backgrounds and text. The character at `block`, if any, is drawn as the cursor.
    fn cells(
        &self,
        content: RenderableContent,
        block: Option<GridPoint<usize>>,
        window: &Window,
    ) -> Frame {
        let default_background = self.screen.rgb(Color::Named(NamedColor::Background));
        let block_width = if self.is_wide(content.cursor.point) { 2 } else { 1 };
        let is_cursor = |row: usize, col: usize| {
            block.is_some_and(|at| {
                at.line == row && (at.column.0..at.column.0 + block_width).contains(&col)
            })
        };
        let mut frame = Frame::default();
        let mut batch = Batch::default();
        let mut strip: Option<Strip> = None;
        let mut fill_strip = |strip: Option<Strip>| {
            let strip = strip.filter(|strip| strip.color != default_background);
            frame.backgrounds.extend(strip.map(|strip| self.fill(strip)));
        };
        let mut flush =
            |batch: Batch, forced: bool| frame.text.extend(self.shape(batch, forced, window));
        for indexed in content.display_iter {
            let Some(at) = point_to_viewport(content.display_offset, indexed.point) else {
                continue;
            };
            let (row, col) = (at.line, at.column.0);
            let cell: &Cell = indexed.cell;
            let selected = content.selection.is_some_and(|s| s.contains(indexed.point));
            let (color, background) = self.cell_colors(cell, selected, is_cursor(row, col));

            match &mut strip {
                Some(s) if (s.row, s.end, s.color) == (row, col, background) => s.end += 1,
                _ => {
                    let next = Strip { row, start: col, end: col + 1, color: background };
                    fill_strip(strip.replace(next));
                }
            }

            if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            // Tabs are stored in the grid as cells; draw them as blanks.
            let is_blank = cell.flags.contains(Flags::HIDDEN) || cell.c.is_control();
            let c = if is_blank { ' ' } else { cell.c };
            let style = self.style(cell, color);
            // Anything not exactly one glyph per cell is placed on its own, by the font.
            if cell.flags.contains(Flags::WIDE_CHAR) || cell.zerowidth().is_some() {
                flush(std::mem::take(&mut batch), true);
                let mut alone = Batch::at(row, col);
                alone.push(c, style);
                cell.zerowidth().into_iter().flatten().for_each(|&c| alone.combine(c));
                flush(alone, false);
                continue;
            }
            if !batch.continues_at(row, col) {
                flush(std::mem::replace(&mut batch, Batch::at(row, col)), true);
            }
            batch.push(c, style);
        }
        fill_strip(strip);
        flush(batch, true);
        frame
    }

    fn is_wide(&self, point: GridPoint) -> bool {
        self.screen.term.grid()[point].flags.contains(Flags::WIDE_CHAR)
    }

    /// The cursor where it is not drawn as a part of its cell.
    fn cursor(
        &self,
        at: GridPoint<usize>,
        cursor: RenderableCursor,
        focused: bool,
    ) -> Option<PaintQuad> {
        let origin = self.cell_origin(at.line, at.column.0);
        let color = if focused { theme::accent() } else { theme::text_quiet() };
        let width = self.cell.width * if self.is_wide(cursor.point) { 2. } else { 1. };
        let height = self.cell.height;
        match cursor.shape {
            _ if !focused => {
                let area = Bounds::new(origin, size(width, height));
                Some(outline(area, color, BorderStyle::Solid))
            }
            CursorShape::Beam => Some(fill(Bounds::new(origin, size(px(2.), height)), color)),
            CursorShape::Underline => {
                let below = point(origin.x, origin.y + height - px(2.));
                Some(fill(Bounds::new(below, size(width, px(2.))), color))
            }
            _ => None,
        }
    }

    /// Text of an input method that is not sent yet.
    fn composed(
        &self,
        at: GridPoint<usize>,
        window: &Window,
    ) -> Option<(Point<Pixels>, ShapedLine)> {
        let text = self.marked.clone()?;
        let color = self.screen.rgb(Color::Named(NamedColor::Foreground));
        let style = Style { color, flags: Flags::UNDERLINE, underline: None };
        let background = self.screen.rgb(Color::Named(NamedColor::Background));
        let run = TextRun {
            background_color: Some(hsla(background)),
            ..style.run(text.len(), &self.font)
        };
        let line = window.text_system().shape_line(text.into(), self.font_size, &[run], None);
        Some((self.cell_origin(at.line, at.column.0), line))
    }

    /// Of the character and of what is behind it.
    fn cell_colors(&self, cell: &Cell, selected: bool, cursor: bool) -> (Rgb, Rgb) {
        let mut color = cell.fg;
        // Bold text in a basic color uses its bright variant, as most terminals do.
        if let (true, Color::Named(name)) = (cell.flags.contains(Flags::BOLD), color)
            && (name as usize) < 8
        {
            color = Color::Named(name.to_bright());
        }
        let mut fg = match color {
            Color::Named(NamedColor::Foreground) if self.dimmed => from_theme(theme::text_soft()),
            color => self.screen.rgb(color),
        };
        let mut bg = self.screen.rgb(cell.bg);
        if cell.flags.contains(Flags::DIM) {
            fg = dim(fg);
        }
        if cell.flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
        }
        if selected {
            bg = from_theme(theme::terminal_selection());
        }
        if cursor {
            fg = self.screen.rgb(Color::Named(NamedColor::Background));
            bg = from_theme(theme::accent());
        }
        (fg, bg)
    }

    fn style(&self, cell: &Cell, color: Rgb) -> Style {
        let flags = cell.flags.intersection(Style::FLAGS);
        let underline = if flags.intersects(Flags::ALL_UNDERLINES) {
            cell.underline_color().map(|color| self.screen.rgb(color))
        } else {
            None
        };
        Style { color, flags, underline }
    }

    pub(super) fn cell_origin(&self, row: usize, col: usize) -> Point<Pixels> {
        self.origin + point(self.cell.width * col as f32, self.cell.height * row as f32)
    }

    fn fill(&self, strip: Strip) -> PaintQuad {
        let area = size(self.cell.width * (strip.end - strip.start) as f32, self.cell.height);
        let origin = self.cell_origin(strip.row, strip.start);
        fill(Bounds::new(origin, area), rgba(strip.color))
    }

    /// `forced` puts each glyph into a cell of its own.
    fn shape(
        &self,
        mut batch: Batch,
        forced: bool,
        window: &Window,
    ) -> Option<(Point<Pixels>, ShapedLine)> {
        batch.trim();
        if batch.text.is_empty() {
            return None;
        }
        let runs: Vec<_> =
            batch.runs.iter().map(|(style, len)| style.run(*len, &self.font)).collect();
        let width = forced.then_some(self.cell.width);
        let line = window.text_system().shape_line(batch.text.into(), self.font_size, &runs, width);
        Some((self.cell_origin(batch.row, batch.col), line))
    }
}

fn from_theme(color: Rgba) -> Rgb {
    let part = |value: f32| (value * 255.).round() as u8;
    Rgb { r: part(color.r), g: part(color.g), b: part(color.b) }
}

fn rgba(c: Rgb) -> Rgba {
    rgb((c.r as u32) << 16 | (c.g as u32) << 8 | c.b as u32)
}

fn hsla(c: Rgb) -> Hsla {
    rgba(c).into()
}

pub(super) fn paint(frame: Frame, line_height: Pixels, window: &mut Window, cx: &mut App) {
    for quad in frame.backgrounds {
        window.paint_quad(quad);
    }
    for (origin, line) in frame.text {
        let _ = line.paint_background(origin, line_height, TextAlign::Left, None, window, cx);
        let _ = line.paint(origin, line_height, TextAlign::Left, None, window, cx);
    }
    if let Some(quad) = frame.cursor {
        window.paint_quad(quad);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAIN: Style =
        Style { color: Rgb { r: 1, g: 2, b: 3 }, flags: Flags::empty(), underline: None };
    const BOLD: Style = Style { flags: Flags::BOLD, ..PLAIN };
    const UNDERLINED: Style = Style { flags: Flags::UNDERLINE, ..PLAIN };

    fn batch(parts: &[(&str, Style)]) -> Batch {
        let mut batch = Batch::at(2, 5);
        for (text, style) in parts {
            text.chars().for_each(|c| batch.push(c, *style));
        }
        batch
    }

    #[test]
    fn joins_cells_of_the_same_style() {
        let mut batch = batch(&[("ls ", PLAIN), ("žlu", BOLD), ("x", PLAIN)]);
        assert_eq!(batch.text, "ls žlux");
        assert_eq!(batch.runs, [(PLAIN, 3), (BOLD, 4), (PLAIN, 1)]);
        assert!(batch.continues_at(2, 12) && !batch.continues_at(3, 12));
        batch.combine('\u{301}');
        assert_eq!((batch.runs[2], batch.next_col), ((PLAIN, 3), 12));
    }

    #[test]
    fn drops_only_spaces_that_draw_nothing() {
        let trimmed = |parts: &[(&str, Style)]| {
            let mut batch = batch(parts);
            batch.trim();
            (batch.text, batch.runs)
        };
        assert_eq!(trimmed(&[(" a  ", PLAIN)]), (" a".into(), vec![(PLAIN, 2)]));
        assert_eq!(trimmed(&[("a ", BOLD), ("  ", PLAIN)]), ("a".into(), vec![(BOLD, 1)]));
        assert_eq!(trimmed(&[("   ", PLAIN)]), (String::new(), vec![]));
        let lined = [("a", PLAIN), (" ", UNDERLINED)];
        assert_eq!(trimmed(&[lined[0], lined[1], (" ", PLAIN)]).0, "a ");
        assert_eq!(trimmed(&lined).1, [(PLAIN, 1), (UNDERLINED, 1)]);
    }

    #[test]
    fn colors_survive_the_way_through_the_theme() {
        assert_eq!(from_theme(rgba(PLAIN.color)), PLAIN.color);
    }
}
