//! A remote shell that comes back after the connection is lost.

use std::sync::Arc;
use std::time::Duration;

use russh::{ChannelMsg, client};
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::auth::Memory;
use super::config::Plan;
use super::connect::{Connection, NARROW, Services, open};
use super::retry::Retry;
use super::{Error, LoginEvent, Ui, relay, runtime, sanitize};

/// While a border is being dragged, sizes come faster than a slow line can redraw programs.
const RESIZE_DELAY: Duration = Duration::from_millis(60);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PtySize {
    pub cols: u32,
    pub rows: u32,
    pub width_px: u32,
    pub height_px: u32,
}

pub enum Command {
    Input(Vec<u8>),
    Resize(PtySize),
    /// Reconnect now instead of waiting.
    Retry,
    /// Give up reconnecting.
    Stop,
}

pub enum Event {
    Login(LoginEvent),
    Connected,
    Data(Vec<u8>),
    /// The connection was lost. Trying again at `next`, or right now if `None`.
    Reconnecting {
        reason: String,
        next: Option<std::time::Instant>,
    },
    Closed(Result<(), String>),
}

impl From<LoginEvent> for Event {
    fn from(event: LoginEvent) -> Self {
        Self::Login(event)
    }
}

pub struct Session {
    pub commands: mpsc::UnboundedSender<Command>,
    pub events: mpsc::Receiver<Event>,
}

/// Connects in the background. Dropping the commands ends the session.
pub fn start(plan: Plan, services: Arc<dyn Services>, size: PtySize) -> Session {
    // Bounded, so a chatty server is slowed down instead of filling memory.
    let (event_tx, events) = mpsc::channel(64);
    let (command_tx, commands) = mpsc::unbounded_channel();
    runtime().spawn(async move {
        let (login_tx, login) = mpsc::channel(64);
        let ui = Ui::new(login_tx);
        let mut shell = Shell {
            plan,
            services,
            events: event_tx,
            commands,
            size,
            ui,
            login,
            memory: Memory::default(),
        };
        let result = shell.run().await;
        shell.send(Event::Closed(result.map_err(|e| sanitize(&e.to_string())))).await;
    });
    Session { commands: command_tx, events }
}

struct Shell {
    plan: Plan,
    services: Arc<dyn Services>,
    events: mpsc::Sender<Event>,
    commands: mpsc::UnboundedReceiver<Command>,
    size: PtySize,
    ui: Ui,
    login: mpsc::Receiver<LoginEvent>,
    memory: Memory,
}

enum Ended {
    /// The shell exited, or the user closed the tab.
    Finished,
    Lost(String),
}

/// How the remote shell ended, as far as the server told.
enum Exit {
    Unknown,
    Normal,
    Killed(String),
}

type Channel = russh::Channel<client::Msg>;

impl Shell {
    /// Until the shell exits, the user stops it, or connecting again fails for good.
    async fn run(&mut self) -> Result<(), Error> {
        let mut retry = Retry::default();
        loop {
            let (delay, reason) = match self.connect().await {
                Ok(None) => return Ok(()),
                Ok(Some((connection, channel))) => {
                    self.memory.reconnecting = true;
                    let since = Instant::now();
                    match self.run_shell(connection, channel).await? {
                        Ended::Finished => return Ok(()),
                        Ended::Lost(reason) => retry.lost(since.elapsed(), reason)?,
                    }
                }
                Err(e) if self.memory.reconnecting => retry.after(e)?,
                Err(e) => return Err(e),
            };
            let next = Instant::now() + delay;
            let waiting = Some(next.into_std());
            self.send(Event::Reconnecting { reason: reason.clone(), next: waiting }).await;
            if !self.wait_until(next).await {
                return Ok(());
            }
            self.send(Event::Reconnecting { reason, next: None }).await;
        }
    }

    async fn send(&self, event: Event) {
        // Fails only when the tab is gone, which also ends the session.
        let _ = self.events.send(event).await;
    }

    /// Returns false if the user does not want to wait any longer.
    async fn wait_until(&mut self, next: Instant) -> bool {
        loop {
            tokio::select! {
                _ = tokio::time::sleep_until(next) => return true,
                command = self.commands.recv() => match command {
                    Some(Command::Retry) => return true,
                    Some(Command::Resize(size)) => self.size = size,
                    Some(Command::Input(_)) => {}
                    Some(Command::Stop) | None => return false,
                },
            }
        }
    }

    /// Opens a shell. `None` if the user closed the tab meanwhile.
    async fn connect(&mut self) -> Result<Option<(Connection, Channel)>, Error> {
        let Self { plan, services, events, commands, size, ui, login, memory } = self;
        let sent = *size;
        let opening = async {
            let connection = open(plan, &**services, memory, ui, NARROW).await?;
            let channel = connection.handle.channel_open_session().await?;
            let PtySize { cols, rows, width_px, height_px } = sent;
            let term = "xterm-256color";
            channel.request_pty(true, term, cols, rows, width_px, height_px, &[]).await?;
            channel.request_shell(true).await?;
            Ok::<_, Error>((connection, channel))
        };
        let work = async {
            tokio::pin!(opening);
            loop {
                tokio::select! {
                    result = &mut opening => return result.map(Some),
                    command = commands.recv() => match command {
                        Some(Command::Resize(new)) => *size = new,
                        Some(Command::Input(_) | Command::Retry) => {}
                        Some(Command::Stop) => return Err(Error::Cancelled),
                        None => return Ok(None),
                    },
                }
            }
        };
        let Some((connection, channel)) = relay(login, events, work).await? else {
            return Ok(None);
        };
        if self.size != sent {
            let PtySize { cols, rows, width_px, height_px } = self.size;
            channel.window_change(cols, rows, width_px, height_px).await?;
        }
        self.send(Event::Connected).await;
        Ok(Some((connection, channel)))
    }

    async fn run_shell(
        &mut self,
        connection: Connection,
        channel: Channel,
    ) -> Result<Ended, Error> {
        let mut sent_size = self.size;
        // Beside everything else: a server that does not read, as after Ctrl+S, holds up a long
        // paste, and must hold up neither its own output nor closing the tab.
        let (mut reader, writer) = channel.split();
        let (to_server, mut queue) = mpsc::unbounded_channel();
        let writing = async {
            while let Some(command) = queue.recv().await {
                let sent = match command {
                    Command::Input(bytes) => writer.data_bytes(bytes).await,
                    Command::Resize(PtySize { cols, rows, width_px, height_px }) => {
                        writer.window_change(cols, rows, width_px, height_px).await
                    }
                    Command::Retry | Command::Stop => Ok(()),
                };
                if sent.is_err() {
                    break;
                }
            }
        };
        tokio::pin!(writing);
        let mut can_write = true;
        let mut resize_at = None;
        let mut exit = Exit::Unknown;
        let ended = loop {
            tokio::select! {
                command = self.commands.recv() => {
                    match command {
                        Some(input @ Command::Input(_)) => {
                            let _ = to_server.send(input);
                        }
                        Some(Command::Resize(size)) => {
                            self.size = size;
                            resize_at.get_or_insert(Instant::now() + RESIZE_DELAY);
                        }
                        Some(Command::Retry | Command::Stop) => {}
                        None => break Ended::Finished,
                    }
                }
                Some(event) = self.login.recv() => self.send(event.into()).await,
                // The channel is closed. What was received before that is still to be read.
                () = &mut writing, if can_write => can_write = false,
                () = tokio::time::sleep_until(resize_at.unwrap_or_else(Instant::now)),
                    if resize_at.is_some() =>
                {
                    resize_at = None;
                    if sent_size != self.size {
                        sent_size = self.size;
                        let _ = to_server.send(Command::Resize(sent_size));
                    }
                }
                msg = reader.wait() => match msg {
                    Some(ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. }) => {
                        self.send(Event::Data(data.to_vec())).await
                    }
                    Some(ChannelMsg::Failure) => {
                        return Err(anyhow::anyhow!("server refused to open a terminal").into());
                    }
                    // A server shutting down hangs up on its shells before the connection drops.
                    Some(ChannelMsg::ExitSignal { signal_name, .. }) => {
                        exit = Exit::Killed(format!("the shell was ended by signal {signal_name:?}"));
                    }
                    // Some shells turn SIGHUP and SIGTERM into these statuses.
                    Some(ChannelMsg::ExitStatus { exit_status: 129 | 143 }) => {
                        exit = Exit::Killed("the shell was ended by the server".into());
                    }
                    Some(ChannelMsg::ExitStatus { .. }) => exit = Exit::Normal,
                    Some(ChannelMsg::Close) | None => break match exit {
                        Exit::Normal => Ended::Finished,
                        Exit::Killed(reason) => Ended::Lost(reason),
                        Exit::Unknown => Ended::Lost("connection lost".into()),
                    },
                    Some(_) => {}
                },
            }
        };
        if let Ended::Finished = ended {
            connection.disconnect().await;
        }
        Ok(ended)
    }
}
