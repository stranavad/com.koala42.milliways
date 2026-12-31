//! Everything that can be done, whichever way it is chosen, with its name and keys.

use gpui::Keystroke;

use crate::core::hosts::Forward;
use crate::core::ssh::Target;
use crate::module::{ServerPage, Tool};
use crate::ui::icons::Icon;

/// What the app can do, apart from opening things.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Search,
    SplitRight,
    SplitDown,
    AnotherTerminal,
    /// Of the server that is shown.
    PageHere(ServerPage),
    SnippetsHere,
    Close,
    /// Id of a saved server.
    Edit(String),
    NewServer,
    Import,
    Tool(Tool),
    ShowList,
    LargerText,
    SmallerText,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Do {
    /// Id of a saved server, as in the next one.
    Terminal(String),
    Page(ServerPage, String),
    /// Key of the server, and the port to open.
    Container(String, Forward),
    /// The command.
    Snippet(String),
    Action(Action),
    Connect(Target),
}

/// An action as it is offered.
#[derive(Clone, Debug)]
pub struct Offer {
    pub action: Action,
    pub icon: Icon,
    pub label: String,
}

impl Offer {
    /// `name` is that of the server it concerns, if any.
    pub fn new(action: Action, name: &str) -> Self {
        use Action::*;
        let (icon, label) = match &action {
            Search => (Icon::Search, "Search".into()),
            SplitRight => (Icon::SplitRight, format!("Split {name} to the right")),
            SplitDown => (Icon::SplitDown, format!("Split {name} down")),
            AnotherTerminal => (Icon::Terminal, format!("Another terminal on {name}")),
            PageHere(page) => (page.icon(), format!("{} on {name}", page.name())),
            SnippetsHere => (Icon::Snippets, "Put a snippet at the prompt".into()),
            Close => (Icon::Close, format!("Close {name}")),
            Edit(_) => (Icon::Edit, format!("Edit {name}")),
            NewServer => (Icon::Plus, "New server".into()),
            Import => (Icon::File, "Import servers from ~/.ssh/config".into()),
            Tool(tool) => (tool.icon(), tool.action().into()),
            ShowList => (Icon::Server, "Show or hide the server list".into()),
            LargerText => (Icon::Plus, "Larger text in terminals".into()),
            SmallerText => (Icon::Close, "Smaller text in terminals".into()),
        };
        Self { action, icon, label }
    }
}

const MAC: bool = cfg!(target_os = "macos");

/// Keys of actions on macOS and elsewhere, where shells need Ctrl for themselves.
pub const KEYS: [(Action, &str, &str); 11] = [
    (Action::Search, "⌘K", "Ctrl+Shift+K"),
    (Action::SplitRight, "⌘D", "Ctrl+Shift+D"),
    (Action::SplitDown, "⇧⌘D", "Ctrl+Shift+E"),
    (Action::SnippetsHere, "⌘P", "Ctrl+Shift+P"),
    (Action::AnotherTerminal, "⌘T", "Ctrl+Shift+T"),
    (Action::Close, "⌘W", "Ctrl+Shift+W"),
    (Action::NewServer, "⌘N", "Ctrl+Shift+N"),
    (Action::Tool(Tool::Settings), "⌘,", "Ctrl+Shift+,"),
    (Action::ShowList, "⌘B", "Ctrl+Shift+B"),
    (Action::LargerText, "⌘+", "Ctrl+Shift++"),
    (Action::SmallerText, "⌘−", "Ctrl+Shift+−"),
];

impl Action {
    /// The keys for it as they are shown, or nothing.
    pub fn keys(&self) -> &'static str {
        let keys = KEYS.iter().find(|(action, ..)| action == self);
        keys.map_or("", |(_, mac, other)| if MAC { mac } else { other })
    }

    pub fn of_keys(pressed: &Keystroke) -> Option<Self> {
        find(pressed, MAC)
    }
}

fn find(pressed: &Keystroke, mac: bool) -> Option<Action> {
    let pressed = describe(pressed, mac)?;
    let found =
        KEYS.iter().find(|(_, on_mac, other)| pressed == if mac { *on_mac } else { *other });
    found.map(|(action, ..)| action.clone())
}

/// Keys written as in [`KEYS`], if they are meant for the app.
fn describe(pressed: &Keystroke, mac: bool) -> Option<String> {
    let held = &pressed.modifiers;
    // What a key gives with Shift depends on the system.
    let key = match pressed.key.as_str() {
        "=" => "+".into(),
        "-" | "_" => "−".into(),
        "<" => ",".into(),
        key => key.to_uppercase(),
    };
    if mac {
        let shift = held.shift && key.chars().all(char::is_alphabetic);
        let ours = held.platform && !held.control && !held.alt;
        ours.then(|| format!("{}⌘{key}", if shift { "⇧" } else { "" }))
    } else {
        (held.control && held.shift && !held.alt).then(|| format!("Ctrl+Shift+{key}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pressed(keys: &'static str, mac: bool) -> Option<Action> {
        find(&Keystroke::parse(keys).unwrap(), mac)
    }

    #[test]
    fn finds_actions_by_keys() {
        assert_eq!(pressed("cmd-d", true), Some(Action::SplitRight));
        assert_eq!(pressed("cmd-shift-d", true), Some(Action::SplitDown));
        assert_eq!(pressed("ctrl-shift-e", false), Some(Action::SplitDown));
        assert_eq!(pressed("cmd-,", true), Some(Action::Tool(Tool::Settings)));
        assert_eq!(pressed("ctrl-shift-<", false), Some(Action::Tool(Tool::Settings)));
        for larger in ["cmd-=", "cmd-shift-=", "cmd-+"] {
            assert_eq!(pressed(larger, true), Some(Action::LargerText), "{larger}");
        }
        assert_eq!(pressed("cmd--", true), Some(Action::SmallerText));
        assert_eq!(pressed("ctrl-shift-_", false), Some(Action::SmallerText));
    }

    #[test]
    fn leaves_keys_of_the_shell_alone() {
        for keys in ["ctrl-d", "ctrl-k", "ctrl-w", "alt-d", "d", "ctrl-shift-alt-d"] {
            assert_eq!(pressed(keys, false), None, "{keys}");
        }
        for keys in ["ctrl-d", "ctrl-cmd-d", "cmd-alt-d", "shift-d"] {
            assert_eq!(pressed(keys, true), None, "{keys}");
        }
    }

    #[test]
    fn no_keys_mean_two_things() {
        for (i, (action, mac, other)) in KEYS.iter().enumerate() {
            for (later, on_mac, elsewhere) in &KEYS[i + 1..] {
                assert!(mac != on_mac && other != elsewhere, "{action:?} and {later:?}");
            }
        }
    }
}
