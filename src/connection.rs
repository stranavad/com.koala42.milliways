//! The state of a connection as all pages and terminals show it.

use gpui::{App, ClickEvent, Div, ElementId, Rgba, SharedString, Window, prelude::*};

use crate::ui::theme;
use crate::ui::widgets::{button, pane_message};
use crate::ui::words::capitalize;

/// The later ones matter more where only one can be shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    Connected,
    Waiting,
    Closed,
}

impl Status {
    pub fn color(self) -> Rgba {
        match self {
            Self::Connected => theme::success(),
            Self::Waiting => theme::attention(),
            Self::Closed => theme::danger(),
        }
    }
}

/// A connection that comes back by itself after it was lost.
pub enum Link {
    /// Nobody needs it now.
    Idle,
    Connecting,
    Connected,
    /// It has given up unless `retrying`.
    Lost {
        reason: SharedString,
        retrying: bool,
    },
}

/// Whether the user ended an attempt, rather than something having gone wrong.
pub fn is_cancelled(reason: &str) -> bool {
    reason == "cancelled"
}

impl Link {
    pub fn lost(reason: &str, retrying: bool) -> Self {
        let reason = if is_cancelled(reason) {
            "You stopped connecting.".into()
        } else {
            capitalize(reason).into()
        };
        Self::Lost { reason, retrying }
    }

    pub fn is_connected(&self) -> bool {
        matches!(self, Self::Connected)
    }

    pub fn is_retrying(&self) -> bool {
        matches!(self, Self::Lost { retrying: true, .. })
    }

    pub fn has_given_up(&self) -> bool {
        matches!(self, Self::Lost { retrying: false, .. })
    }

    pub fn status(&self) -> Status {
        match self {
            Self::Connected => Status::Connected,
            Self::Connecting | Self::Lost { retrying: true, .. } => Status::Waiting,
            Self::Idle | Self::Lost { retrying: false, .. } => Status::Closed,
        }
    }
}

/// What to say about a lost connection.
pub struct LostWords {
    pub lost: SharedString,
    /// While it is tried again.
    pub meanwhile: SharedString,
    pub given_up: SharedString,
}

/// Says below the contents that their connection was lost, with a button to try at once.
pub fn lost_message(
    id: impl Into<ElementId>,
    link: &Link,
    words: LostWords,
    again: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Option<Div> {
    let Link::Lost { reason, retrying } = link else { return None };
    let button = |label: &'static str| button(id, label).on_click(again).into_any_element();
    let message = if *retrying {
        pane_message(theme::attention(), words.lost, words.meanwhile, [button("Try now")])
    } else {
        let again = button("Connect again");
        pane_message(theme::danger(), words.given_up, reason.clone(), [again])
    };
    Some(message.mx_2().mb_2())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_how_a_connection_is_doing() {
        assert_eq!(Link::Idle.status(), Status::Closed);
        assert_eq!(Link::Connecting.status(), Status::Waiting);
        assert_eq!(Link::lost("no route", true).status(), Status::Waiting);
        assert!(Link::lost("no route", false).has_given_up());
        assert!(Status::Connected < Status::Waiting && Status::Waiting < Status::Closed);
    }

    #[test]
    fn names_the_reason() {
        let reason = |text| match Link::lost(text, false) {
            Link::Lost { reason, .. } => reason,
            _ => unreachable!(),
        };
        assert_eq!(reason("no route"), "No route");
        assert_eq!(reason("cancelled"), "You stopped connecting.");
    }
}
