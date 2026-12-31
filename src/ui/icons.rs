//! Icons. Most shapes are from Lucide (lucide.dev, ISC license).

use gpui::{Div, ParentElement as _, Rgba, Styled as _, Svg, div, px, rgb, svg};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Icon {
    Server,
    Terminal,
    Folder,
    FolderPlus,
    File,
    Laptop,
    Ports,
    Snippets,
    Sync,
    Plus,
    Close,
    Edit,
    Trash,
    Down,
    Up,
    SplitRight,
    SplitDown,
    External,
    Copy,
    Cloud,
    Back,
    Search,
    Settings,
    ArrowRight,
    Check,
    Warning,
    More,
    ChevronRight,
}

impl Icon {
    fn shape(self) -> &'static str {
        match self {
            Self::Server => {
                r#"<rect width="20" height="8" x="2" y="2" rx="2"/><rect width="20" height="8" x="2" y="14" rx="2"/><path d="M6 6h.01M6 18h.01"/>"#
            }
            Self::Terminal => r#"<path d="m4 17 6-6-6-6M12 19h8"/>"#,
            Self::Folder => {
                r#"<path d="M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z"/>"#
            }
            Self::FolderPlus => {
                r#"<path d="M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2ZM12 10v6M9 13h6"/>"#
            }
            Self::File => {
                r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7ZM14 2v4a2 2 0 0 0 2 2h4"/>"#
            }
            Self::Laptop => {
                r#"<path d="M20 16V7a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v9m16 0H4m16 0 1.28 2.55a1 1 0 0 1-.9 1.45H3.62a1 1 0 0 1-.9-1.45L4 16"/>"#
            }
            Self::Ports => r#"<path d="m16 3 4 4-4 4M20 7H4M8 21l-4-4 4-4M4 17h16"/>"#,
            Self::Snippets => {
                r#"<path d="M8 3H7a2 2 0 0 0-2 2v5a2 2 0 0 1-2 2 2 2 0 0 1 2 2v5c0 1.1.9 2 2 2h1M16 21h1a2 2 0 0 0 2-2v-5c0-1.1.9-2 2-2a2 2 0 0 1-2-2V5a2 2 0 0 0-2-2h-1"/>"#
            }
            Self::Sync => {
                r#"<path d="M3 12a9 9 0 0 1 9-9 9.75 9.75 0 0 1 6.74 2.74L21 8M21 3v5h-5M21 12a9 9 0 0 1-9 9 9.75 9.75 0 0 1-6.74-2.74L3 16M8 16H3v5"/>"#
            }
            Self::Cloud => r#"<path d="M17.5 19H9a7 7 0 1 1 6.71-9h1.79a4.5 4.5 0 1 1 0 9Z"/>"#,
            Self::Back => r#"<path d="m12 19-7-7 7-7M19 12H5"/>"#,
            Self::Search => r#"<circle cx="11" cy="11" r="7"/><path d="m21 21-4.3-4.3"/>"#,
            Self::Settings => {
                r#"<path d="M4 7h10M18 7h2M4 17h2M10 17h10"/><circle cx="16" cy="7" r="2"/><circle cx="8" cy="17" r="2"/>"#
            }
            Self::ArrowRight => r#"<path d="M5 12h14M12 5l7 7-7 7"/>"#,
            Self::Check => r#"<path d="M20 6 9 17l-5-5"/>"#,
            Self::Warning => {
                r#"<path d="M12 9v4M12 17h.01M10.3 3.9 1.8 18a2 2 0 0 0 1.7 3h17a2 2 0 0 0 1.7-3L13.7 3.9a2 2 0 0 0-3.4 0Z"/>"#
            }
            Self::More => {
                r#"<circle cx="5" cy="12" r=".6"/><circle cx="12" cy="12" r=".6"/><circle cx="19" cy="12" r=".6"/>"#
            }
            Self::ChevronRight => r#"<path d="m9 6 6 6-6 6"/>"#,
            Self::Plus => r#"<path d="M5 12h14M12 5v14"/>"#,
            Self::Close => r#"<path d="M18 6 6 18M6 6l12 12"/>"#,
            Self::Edit => {
                r#"<path d="M21.17 6.81a1 1 0 0 0-3.99-3.98L3.84 16.17a2 2 0 0 0-.5.83l-1.32 4.35a.5.5 0 0 0 .62.62l4.35-1.32a2 2 0 0 0 .83-.5zM15 5l4 4"/>"#
            }
            Self::Trash => {
                r#"<path d="M3 6h18M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6M8 6V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2"/>"#
            }
            Self::Down => r#"<path d="m6 9 6 6 6-6"/>"#,
            Self::Up => r#"<path d="m5 12 7-7 7 7M12 19V5"/>"#,
            Self::SplitRight => {
                r#"<rect width="18" height="18" x="3" y="3" rx="2"/><path d="M12 3v18"/>"#
            }
            Self::SplitDown => {
                r#"<rect width="18" height="18" x="3" y="3" rx="2"/><path d="M3 12h18"/>"#
            }
            Self::External => {
                r#"<path d="M15 3h6v6M10 14 21 3M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6"/>"#
            }
            Self::Copy => {
                r#"<rect width="14" height="14" x="8" y="8" rx="2"/><path d="M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2"/>"#
            }
        }
    }

    /// `size` in pixels.
    pub fn draw(self, size: f32, color: Rgba) -> Svg {
        let image = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="black" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round">{}</svg>"#,
            self.shape()
        );
        svg().data(image.as_bytes()).size(px(size)).flex_none().text_color(color)
    }
}

/// The mark of Koala42, in its own colors whatever the accent is.
pub fn koala(size: f32) -> Div {
    const SHAPE: &str = "M65.712,243.752a1.623,1.623,0,1,1-1.573-1.887A1.709,1.709,0,0,1,65.712,243.752Zm4.011-.236a1.78,1.78,0,0,0-1.809,1.809v2.91a1.809,1.809,0,1,0,3.618,0v-2.91A1.78,1.78,0,0,0,69.723,243.516Zm15.65-10.145c1.651,7.471-2.674,10.381-2.674,10.381a12.729,12.729,0,0,1-3.853,7.628,12.725,12.725,0,0,1-18.245,0,12.729,12.729,0,0,1-3.853-7.628s-4.325-2.91-2.674-10.381l-1.573-.079h0a9.92,9.92,0,0,1,5.9-5.741,9.377,9.377,0,0,1,8.808,1.337,12.713,12.713,0,0,1,4.876,0,9.317,9.317,0,0,1,8.808-1.337,9.651,9.651,0,0,1,5.9,5.741h0Zm-25.008-.708a13.688,13.688,0,0,1,4.089-2.831c-.315-.315-5.584-1.494-8.179,2.2h1.809s-3.146,2.2-1.416,7.628A13.768,13.768,0,0,1,60.364,232.664Zm20.211,9.28a10.853,10.853,0,1,0-10.853,10.931A10.891,10.891,0,0,0,80.575,241.944Zm.786-9.909H83.17c-2.6-3.7-7.864-2.517-8.179-2.2a13.594,13.594,0,0,1,7.786,9.83C84.507,234.237,81.362,232.035,81.362,232.035Zm-6.055,9.83a1.709,1.709,0,0,0-1.573,1.887,1.623,1.623,0,1,0,1.573-1.887Z";
    let image = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 54 54"><path d="{SHAPE}" transform="translate(-42.644 -213.12)" fill="black"/></svg>"#
    );
    div()
        .flex_none()
        .size(px(size))
        .rounded_full()
        .bg(rgb(0x00e2ac))
        .child(svg().data(image.as_bytes()).size(px(size)).text_color(rgb(0x191a23)))
}
