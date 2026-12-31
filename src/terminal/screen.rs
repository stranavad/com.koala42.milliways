//! Terminal emulation state, independent of the UI toolkit.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use alacritty_terminal::Term;
use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::{ClipboardType, Config, TermMode};
use alacritty_terminal::vte::ansi::{Color, NamedColor, Processor, Rgb};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridSize {
    pub cols: usize,
    pub rows: usize,
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

#[derive(Clone, Default)]
pub struct Listener(Rc<RefCell<Vec<Event>>>);

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        self.0.borrow_mut().push(event);
    }
}

/// Something the remote program asked the terminal to do.
#[derive(Debug, PartialEq)]
pub enum Effect {
    Reply(Vec<u8>),
    SetClipboard(String),
    SetTitle(Option<String>),
}

pub struct Screen {
    pub term: Term<Listener>,
    parser: Processor,
    listener: Listener,
    size: GridSize,
    cell_px: (u16, u16),
}

impl Screen {
    pub fn new(size: GridSize) -> Self {
        let listener = Listener::default();
        Self {
            term: Term::new(Config::default(), &size, listener.clone()),
            parser: Processor::new(),
            listener,
            size,
            cell_px: (0, 0),
        }
    }

    pub fn mode(&self) -> TermMode {
        *self.term.mode()
    }

    pub fn size(&self) -> GridSize {
        self.size
    }

    /// `cell_px` is the size of a cell, which programs that draw pictures ask for. Returns
    /// whether anything has changed.
    pub fn resize(&mut self, size: GridSize, cell_px: (u16, u16)) -> bool {
        if (self.size, self.cell_px) == (size, cell_px) {
            return false;
        }
        (self.size, self.cell_px) = (size, cell_px);
        self.term.resize(size);
        true
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Effect> {
        self.parser.advance(&mut self.term, bytes);
        self.effects()
    }

    /// When a synchronized update (DEC 2026) must be shown even if unfinished.
    pub fn sync_deadline(&self) -> Option<Instant> {
        self.parser.sync_timeout().sync_timeout()
    }

    pub fn end_sync(&mut self) -> Vec<Effect> {
        self.parser.stop_sync(&mut self.term);
        self.effects()
    }

    fn effects(&mut self) -> Vec<Effect> {
        let events = std::mem::take(&mut *self.listener.0.borrow_mut());
        events
            .into_iter()
            .filter_map(|event| match event {
                Event::PtyWrite(text) => Some(Effect::Reply(text.into_bytes())),
                Event::ColorRequest(index, format) => {
                    let color = self.term.colors()[index].unwrap_or_else(|| default_color(index));
                    Some(Effect::Reply(format(color).into_bytes()))
                }
                Event::TextAreaSizeRequest(format) => {
                    let size = WindowSize {
                        num_lines: self.size.rows as u16,
                        num_cols: self.size.cols as u16,
                        cell_width: self.cell_px.0,
                        cell_height: self.cell_px.1,
                    };
                    Some(Effect::Reply(format(size).into_bytes()))
                }
                Event::ClipboardStore(ClipboardType::Clipboard, text) => {
                    Some(Effect::SetClipboard(text))
                }
                Event::Title(title) => Some(Effect::SetTitle(Some(title))),
                Event::ResetTitle => Some(Effect::SetTitle(None)),
                // ClipboardLoad is ignored on purpose: a server must not read the clipboard.
                _ => None,
            })
            .collect()
    }

    pub fn rgb(&self, color: Color) -> Rgb {
        let index = match color {
            Color::Spec(rgb) => return rgb,
            Color::Named(name) => name as usize,
            Color::Indexed(index) => index as usize,
        };
        self.term.colors()[index].unwrap_or_else(|| default_color(index))
    }

    #[cfg(test)]
    pub fn text(&self) -> String {
        use alacritty_terminal::index::{Column, Point};
        let grid = self.term.grid();
        self.term.bounds_to_string(
            Point::new(grid.topmost_line(), Column(0)),
            Point::new(grid.bottommost_line(), grid.last_column()),
        )
    }
}

const fn hex(v: u32) -> Rgb {
    Rgb { r: (v >> 16) as u8, g: (v >> 8) as u8, b: v as u8 }
}

const ANSI: [Rgb; 16] = [
    hex(0x282c34),
    hex(0xe06c75),
    hex(0x98c379),
    hex(0xe5c07b),
    hex(0x61afef),
    hex(0xc678dd),
    hex(0x56b6c2),
    hex(0xabb2bf),
    hex(0x6b7280),
    hex(0xf28b93),
    hex(0xb5dc97),
    hex(0xf2d49b),
    hex(0x8cc6ff),
    hex(0xdc9bee),
    hex(0x7fd1db),
    hex(0xffffff),
];
const FOREGROUND: Rgb = hex(0xe4e6ea);
/// The same as `theme::panel`.
const BACKGROUND: Rgb = hex(0x17171d);

pub(super) fn default_color(index: usize) -> Rgb {
    const DIM_START: usize = NamedColor::DimBlack as usize;
    const DIM_END: usize = NamedColor::DimWhite as usize;
    match index {
        0..=15 => ANSI[index],
        // 6x6x6 color cube.
        16..=231 => {
            let i = index - 16;
            let level = |n: usize| if n == 0 { 0 } else { (55 + 40 * n) as u8 };
            Rgb { r: level(i / 36), g: level(i / 6 % 6), b: level(i % 6) }
        }
        232..=255 => {
            let v = (8 + 10 * (index - 232)) as u8;
            Rgb { r: v, g: v, b: v }
        }
        DIM_START..=DIM_END => dim(ANSI[index - DIM_START]),
        i if i == NamedColor::Background as usize => BACKGROUND,
        i if i == NamedColor::DimForeground as usize => dim(FOREGROUND),
        _ => FOREGROUND,
    }
}

pub fn dim(c: Rgb) -> Rgb {
    let scale = |v: u8| (v as u16 * 2 / 3) as u8;
    Rgb { r: scale(c.r), g: scale(c.g), b: scale(c.b) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_and_replies() {
        let mut s = Screen::new(GridSize { cols: 20, rows: 5 });
        assert_eq!(s.feed(b"hello\r\nworld\x1b[6n"), [Effect::Reply(b"\x1b[2;6R".to_vec())]);
        assert!(s.text().starts_with("hello\nworld"));
        assert_eq!(s.feed(b"\x1b]0;hi\x07"), [Effect::SetTitle(Some("hi".into()))]);
        assert_eq!(s.feed(b"\x1b]52;c;aGV5\x07"), [Effect::SetClipboard("hey".into())]);
        assert_eq!(s.feed(b"\x1b]52;c;?\x07"), []);
    }

    #[test]
    fn unfinished_synchronized_update_can_be_forced_out() {
        let mut s = Screen::new(GridSize { cols: 20, rows: 5 });
        s.feed(b"\x1b[?2026hpending");
        assert!(s.sync_deadline().is_some());
        assert!(!s.text().contains("pending"));
        s.end_sync();
        assert!(s.text().contains("pending"));
    }

    #[test]
    fn knows_the_size_of_cells_also_in_the_same_grid() {
        let grid = GridSize { cols: 80, rows: 24 };
        let mut s = Screen::new(grid);
        assert!(s.resize(grid, (8, 16)));
        assert!(!s.resize(grid, (8, 16)));
        assert_eq!(s.feed(b"\x1b[14t"), [Effect::Reply(b"\x1b[4;384;640t".to_vec())]);
    }

    #[test]
    fn all_palette_entries_exist() {
        for i in 0..269 {
            default_color(i);
        }
        assert_eq!(default_color(196), hex(0xff0000));
        assert_eq!(default_color(255), hex(0xeeeeee));
    }
}
