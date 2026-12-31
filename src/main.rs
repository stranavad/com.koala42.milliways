mod actions;
mod app;
mod connection;
mod core;
#[cfg(test)]
mod link_tests;
mod login;
mod module;
mod pages;
mod servers;
mod settings;
mod tasks;
mod terminal;
mod ui;
mod workspace;

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::core::{sftp, ssh};
use anyhow::{Context as _, Result, bail};
use gpui::{
    App, AppContext as _, Bounds, TaskExt as _, TitlebarOptions, WindowBounds, WindowOptions,
    point, px, size,
};

/// Part of the app, so that it looks the same everywhere.
const FONTS: [&[u8]; 8] = [
    include_bytes!("../assets/fonts/Inter-Regular.ttf"),
    include_bytes!("../assets/fonts/Inter-Medium.ttf"),
    include_bytes!("../assets/fonts/Inter-SemiBold.ttf"),
    include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf"),
    include_bytes!("../assets/fonts/JetBrainsMono-Medium.ttf"),
    include_bytes!("../assets/fonts/JetBrainsMono-Bold.ttf"),
    include_bytes!("../assets/fonts/JetBrainsMono-Italic.ttf"),
    include_bytes!("../assets/fonts/JetBrainsMono-BoldItalic.ttf"),
];

/// How long quitting may take to remove unfinished files from servers.
const CLEANING_UP: Duration = Duration::from_secs(2);

const USAGE: &str = "Usage: milliways [-i KEY] [[user@]host[:port]]

Settings from ~/.ssh/config apply. Without a host, shows saved servers.";

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Option<ssh::Target>> {
    let mut target = None;
    let mut identity = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            "-i" => identity = Some(PathBuf::from(args.next().context("-i needs a key file")?)),
            _ if arg.starts_with('-') || target.is_some() => bail!("unexpected argument {arg:?}"),
            _ => target = Some(ssh::Target::parse(&arg)?),
        }
    }
    match (&mut target, identity) {
        (Some(target), identity) => target.identity = identity,
        (None, Some(_)) => bail!("-i needs a host"),
        (None, None) => {}
    }
    Ok(target)
}

fn main() {
    let target = parse_args(std::env::args().skip(1)).unwrap_or_else(|e| {
        eprintln!("milliways: {e:#}\n\n{USAGE}");
        std::process::exit(2);
    });
    let services = app::Services::open_default().unwrap_or_else(|e| {
        eprintln!("milliways: {e:#}");
        std::process::exit(1);
    });
    let services = Arc::new(services);
    gpui_platform::application().run(move |cx: &mut App| {
        let quitting = services.clone();
        cx.on_app_quit(move |_| {
            // Before the exit node goes, which the way to the server may need.
            sftp::close_all(CLEANING_UP);
            if let Err(e) = quitting.exit_nodes.restore_now() {
                eprintln!("milliways: {e:#}");
            }
            async {}
        })
        .detach();
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        settings::init(services.store.dir(), cx);
        if let Err(e) = cx.text_system().add_fonts(FONTS.map(Cow::Borrowed).to_vec()) {
            eprintln!("milliways: cannot use the fonts: {e:#}");
        }
        let bounds = Bounds::centered(None, size(px(1240.), px(800.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(900.), px(600.))),
            // The list of servers takes its place on macOS.
            titlebar: Some(TitlebarOptions {
                title: Some("Milliways".into()),
                appears_transparent: cfg!(target_os = "macos"),
                traffic_light_position: Some(point(px(18.), px(16.))),
            }),
            app_id: Some("milliways".into()),
            ..Default::default()
        };
        cx.open_window(options, |window, cx| {
            cx.new(|cx| {
                let mut workspace = workspace::Workspace::new(services, window, cx);
                if let Some(target) = target {
                    workspace.open_terminal(target.to_string(), target.into(), window, cx);
                }
                workspace
            })
        })
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
