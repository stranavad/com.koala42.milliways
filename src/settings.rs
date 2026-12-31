//! Settings of this computer. Not synced: screens and habits differ between computers.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result};
use gpui::{App, Global, SharedString};
use serde::{Deserialize, Serialize};

use crate::core::storage::write_atomically;
use crate::ui::theme;
use crate::ui::widgets::MONO;

const FILE: &str = "settings.json";
const MAX_RECENT: usize = 5;

pub const TEXT_SIZES: std::ops::RangeInclusive<f32> = 10. ..=20.;
const DEFAULT_TEXT_SIZE: f32 = 13.;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// As `#rrggbb`.
    pub accent: String,
    /// Of terminals, in pixels.
    pub text_size: f32,
    /// Of terminals; the one that comes with the app if not set.
    pub font: Option<String>,
    /// Below the names of servers in the sidebar.
    pub show_addresses: bool,
    /// Whether the sidebar stays when there is room for it.
    pub keep_list: bool,
    /// Groups of the sidebar that show only their name.
    pub folded: Vec<String>,
    /// Servers opened last, the newest first.
    pub recent: Vec<Recent>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Recent {
    /// Id of a saved server, or else an address.
    pub server: String,
    /// Milliseconds since the Unix epoch.
    pub at: u64,
}

impl Recent {
    pub fn time(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_millis(self.at)
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            accent: hex(theme::ACCENTS[0].1),
            text_size: DEFAULT_TEXT_SIZE,
            font: None,
            show_addresses: true,
            keep_list: true,
            folded: vec![],
            recent: vec![],
        }
    }
}

fn hex(color: u32) -> String {
    format!("#{color:06x}")
}

impl Settings {
    /// One of the colors on offer, whatever the file says.
    pub fn accent_color(&self) -> u32 {
        let chosen = theme::ACCENTS.iter().find(|(_, color)| hex(*color) == self.accent);
        chosen.unwrap_or(&theme::ACCENTS[0]).1
    }

    pub fn set_accent(&mut self, color: u32) {
        self.accent = hex(color);
    }

    pub fn font_family(&self) -> SharedString {
        self.font.clone().map_or(MONO.into(), Into::into)
    }

    /// Values from a file edited by hand must not make the app unusable.
    fn checked(mut self) -> Self {
        if !self.text_size.is_finite() {
            self.text_size = DEFAULT_TEXT_SIZE;
        }
        self.text_size = self.text_size.clamp(*TEXT_SIZES.start(), *TEXT_SIZES.end());
        self.font = self.font.filter(|font| !font.trim().is_empty());
        self
    }

    /// A file that cannot be read is put aside, as the next change would overwrite it.
    fn load(path: &Path) -> Self {
        let read = std::fs::read(path).and_then(|text| Ok(serde_json::from_slice::<Self>(&text)?));
        read.unwrap_or_else(|e| {
            if e.kind() != ErrorKind::NotFound {
                eprintln!("milliways: {}: {e}", path.display());
                let _ = std::fs::rename(path, path.with_extension("json.bad"));
            }
            Self::default()
        })
        .checked()
    }

    fn save(&self, path: &Path) -> Result<()> {
        write_atomically(path, &serde_json::to_vec_pretty(self)?)
    }

    pub fn used(&mut self, server: &str) {
        self.recent.retain(|recent| recent.server != server);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let at = now.as_millis() as u64;
        self.recent.insert(0, Recent { server: server.into(), at });
        self.recent.truncate(MAX_RECENT);
    }
}

struct Current {
    settings: Settings,
    path: PathBuf,
}

impl Global for Current {}

/// Reads the settings. Call once, before the first window.
pub fn init(folder: &Path, cx: &mut App) {
    let path = folder.join(FILE);
    let settings = Settings::load(&path);
    theme::set_accent(settings.accent_color());
    cx.set_global(Current { settings, path });
}

pub fn get(cx: &App) -> &Settings {
    &cx.global::<Current>().settings
}

/// Changes and saves the settings, and shows the result everywhere at once.
pub fn change(cx: &mut App, change: impl FnOnce(&mut Settings)) -> Result<()> {
    let current = cx.global_mut::<Current>();
    let before = current.settings.clone();
    change(&mut current.settings);
    current.settings = current.settings.clone().checked();
    if current.settings == before {
        return Ok(());
    }
    let saved = current.settings.save(&current.path).context("the settings could not be saved");
    theme::set_accent(current.settings.accent_color());
    cx.refresh_windows();
    saved
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn survives_bad_files() {
        let folder = std::env::temp_dir().join(format!("milliways-{}", uuid::Uuid::new_v4()));
        let path = folder.join(FILE);
        assert_eq!(Settings::load(&path), Settings::default());
        let settings =
            Settings { text_size: 15., font: Some("Menlo".into()), ..Default::default() };
        settings.save(&path).unwrap();
        assert_eq!(Settings::load(&path), settings);
        std::fs::write(&path, r##"{"accent":"#123456","text_size":900,"font":" "}"##).unwrap();
        let read = Settings::load(&path);
        assert_eq!((read.accent_color(), read.text_size), (theme::ACCENTS[0].1, 20.));
        assert_eq!(read.font, None);
        std::fs::write(&path, "{").unwrap();
        assert_eq!(Settings::load(&path), Settings::default());
        assert_eq!(std::fs::read(folder.join("settings.json.bad")).unwrap(), b"{");
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn keeps_the_servers_used_last() {
        let mut settings = Settings::default();
        for server in ["a", "b", "c", "a", "d", "e", "f"] {
            settings.used(server);
        }
        let order: Vec<_> = settings.recent.iter().map(|r| r.server.as_str()).collect();
        assert_eq!(order, ["f", "e", "d", "a", "c"]);
    }
}
