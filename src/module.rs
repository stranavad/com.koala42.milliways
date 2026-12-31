//! What the window has to know about a module to show it. A new one is a variant here, a view in
//! `pages/`, and an arm in `workspace/modules.rs`; the compiler asks for the rest.

use gpui::{
    AnyElement, App, Entity, EntityId, FocusHandle, Pixels, Render, SharedString, Size, Window,
    prelude::*,
};

use crate::connection::Status;
use crate::ui::icons::Icon;
use crate::ui::widgets::panel;

/// A page that belongs to no server, chosen below the list of servers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tool {
    Cloud,
    Ports,
    Snippets,
    Sync,
    Settings,
}

impl Tool {
    pub const ALL: [Self; 5] =
        [Self::Cloud, Self::Ports, Self::Snippets, Self::Sync, Self::Settings];

    pub fn name(self) -> &'static str {
        match self {
            Self::Cloud => "Google Cloud",
            Self::Ports => "Open ports",
            Self::Snippets => "Snippets",
            Self::Sync => "Sync",
            Self::Settings => "Settings",
        }
    }

    /// Its name among all actions, where nothing around explains it.
    pub fn action(self) -> &'static str {
        match self {
            Self::Snippets => "Manage snippets",
            Self::Sync => "Sync with another computer",
            Self::Cloud | Self::Ports | Self::Settings => self.name(),
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            Self::Cloud => Icon::Cloud,
            Self::Ports => Icon::Ports,
            Self::Snippets => Icon::Snippets,
            Self::Sync => Icon::Sync,
            Self::Settings => Icon::Settings,
        }
    }

    /// Kept while something else is shown, as it takes a while to load or has unsaved text.
    /// The others end with what they do when they are left.
    pub fn is_kept(self) -> bool {
        match self {
            Self::Cloud | Self::Snippets => true,
            Self::Ports | Self::Sync | Self::Settings => false,
        }
    }
}

/// A page about one server, which stays open under it in the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerPage {
    Files,
    Ports,
}

impl ServerPage {
    pub const ALL: [Self; 2] = [Self::Files, Self::Ports];

    pub fn name(self) -> &'static str {
        match self {
            Self::Files => "Files",
            Self::Ports => "Ports",
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            Self::Files => Icon::Folder,
            Self::Ports => Icon::Ports,
        }
    }
}

/// The space a view is drawn in.
#[derive(Clone, Copy)]
pub struct Room {
    pub size: Size<Pixels>,
    /// The window's buttons lie over its first header.
    pub lead: bool,
}

pub trait PageView {
    fn focus(&self, cx: &App) -> FocusHandle;

    fn draw(&self, room: Room, cx: &mut App) -> AnyElement;
}

pub trait ToolView: PageView {
    /// It was chosen, also when it was shown already.
    fn shown(&self, _: &mut Window, _: &mut App) {}

    fn left(&self, _: &mut App) {}
}

pub trait ServerView: PageView {
    fn id(&self) -> EntityId;

    fn state(&self, cx: &App) -> ServerState;

    /// What closing it now would lose, which the user is asked about first.
    fn loss(&self, _: &App) -> Option<Loss> {
        None
    }

    fn closed(&self, _: &mut App) {}
}

/// The later one is told if there are both.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Loss {
    /// Files are being copied or deleted.
    Work,
    /// Files edited here are not on their server yet.
    Edits,
}

impl Loss {
    /// What is going on, and what closing means for it.
    pub fn words(self) -> (&'static str, &'static str) {
        match self {
            Self::Work => (
                "Files are still being copied or deleted",
                "Closing stops this. What is done already stays.",
            ),
            Self::Edits => (
                "Edited files are not on the server yet",
                "You changed files on this computer and did not update them on their server.",
            ),
        }
    }

    /// After "Close" or "Quit".
    pub fn consequence(self) -> &'static str {
        match self {
            Self::Work => "and stop the work",
            Self::Edits => "and lose the changes",
        }
    }
}

/// What the list of servers says about an open page. Unless it is closed, the page keeps the
/// server's exit node on.
pub struct ServerState {
    pub status: Status,
    pub needs_you: bool,
    pub fact: Fact,
}

#[derive(Clone)]
pub enum Fact {
    Text(SharedString),
    /// Its end says more than its start.
    Path(SharedString),
}

/// For views that do not draw panels of their own.
pub fn in_panel<V: Render>(view: &Entity<V>) -> AnyElement {
    panel().size_full().child(view.clone()).into_any_element()
}
