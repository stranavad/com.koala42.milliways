//! SSH connections. They run in the background and talk to the UI over channels.

mod address;
mod auth;
mod config;
mod connect;
mod keep;
mod retry;
mod session;
#[cfg(test)]
pub(crate) mod tests;

use std::sync::Arc;

use tokio::sync::{mpsc, oneshot};
use zeroize::Zeroizing;

pub use super::runtime::runtime;
pub use address::Address;
pub use config::{Plan, Target, expand_home, expand_tokens};
pub use connect::{Connection, Lookup, Services};
pub use keep::{Keeper, Lost};
#[cfg(test)]
pub use session::Session;
pub use session::{Command, Event, PtySize, start};

/// How far a connection got. A step ends the one before.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// Switching this computer to a Tailscale exit node.
    ExitNode(String),
    /// Reaching a server at one of its addresses.
    Reach(String),
    /// It answered there; now its key is checked.
    Key(String),
    LogIn(String),
}

/// What a question is about, for more than its text.
#[derive(Clone, Debug, PartialEq)]
pub enum Question {
    /// Of the server, or for the passphrase of a key.
    Text,
    /// `known` if the server is saved, so that its password can be saved too.
    Password { login: String, known: bool },
    /// Answered with [`Question::TRUST`]. `familiar` if the server is known by a key of another
    /// type, which is suspicious.
    NewKey { algorithm: String, fingerprint: String, familiar: bool },
    /// Answered with [`Question::REPLACE`].
    ChangedKey { before: String, now: String },
}

impl Question {
    pub const TRUST: &str = "yes";
    pub const REPLACE: &str = "replace";
}

/// What happens on the way to a login.
pub enum LoginEvent {
    /// `through` names the server that is only passed on the way to the wanted one.
    Step { step: Step, through: Option<String> },
    /// More about the current step.
    Status(String),
    /// The wanted exit node cannot be used, as other connections need another one. Connecting
    /// fails next.
    ExitNodeBusy { wanted: String, used: String },
    /// Ask the user a question. Dropping `reply` cancels.
    Prompt { question: Question, text: String, secret: bool, reply: oneshot::Sender<String> },
    /// The typed password worked and is not saved yet.
    OfferToSave { host_id: String, password: Zeroizing<String> },
}

#[derive(Clone, Debug, thiserror::Error)]
pub enum Error {
    /// Network trouble; trying again may help.
    #[error("{0}")]
    Unreachable(String),
    /// The server refused the login.
    #[error("{0}")]
    Rejected(String),
    /// The server's key differs from the known one.
    #[error("{0}")]
    KeyMismatch(String),
    #[error("cancelled")]
    Cancelled,
    #[error("{0:#}")]
    Other(Arc<anyhow::Error>),
}

impl From<anyhow::Error> for Error {
    fn from(e: anyhow::Error) -> Self {
        Self::Other(Arc::new(e))
    }
}

impl From<russh::Error> for Error {
    fn from(e: russh::Error) -> Self {
        match e {
            // The connection task is gone, so the connection is too.
            russh::Error::SendError | russh::Error::Disconnect | russh::Error::HUP => {
                Self::Unreachable("connection lost".into())
            }
            e => Self::Unreachable(e.to_string()),
        }
    }
}

/// Where a connection reports to and asks questions.
#[derive(Clone)]
pub struct Ui {
    events: mpsc::Sender<LoginEvent>,
    through: Option<String>,
}

impl Ui {
    pub fn new(events: mpsc::Sender<LoginEvent>) -> Self {
        Self { events, through: None }
    }

    /// For a server on the way to another one.
    fn through(&self, name: String) -> Self {
        Self { events: self.events.clone(), through: Some(name) }
    }

    pub async fn send(&self, event: LoginEvent) {
        // Fails only when the tab is gone, which also cancels the connection.
        let _ = self.events.send(event).await;
    }

    pub async fn status(&self, text: impl AsRef<str>) {
        self.send(LoginEvent::Status(sanitize(text.as_ref()))).await;
    }

    async fn step(&self, step: Step) {
        self.send(LoginEvent::Step { step, through: self.through.clone() }).await;
    }

    pub async fn ask(
        &self,
        question: Question,
        text: &str,
        secret: bool,
    ) -> Result<Zeroizing<String>, Error> {
        let (reply, answer) = oneshot::channel();
        self.send(LoginEvent::Prompt { question, text: sanitize(text), secret, reply }).await;
        answer.await.map(Zeroizing::new).map_err(|_| Error::Cancelled)
    }
}

/// Removes control characters: this text may come from an untrusted server.
pub fn sanitize(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

/// Passes login events on during some work, and then what is left of them.
async fn relay<E: From<LoginEvent>, T>(
    login: &mut mpsc::Receiver<LoginEvent>,
    events: &mpsc::Sender<E>,
    work: impl Future<Output = T>,
) -> T {
    tokio::pin!(work);
    let result = loop {
        tokio::select! {
            Some(event) = login.recv() => drop(events.send(event.into()).await),
            result = &mut work => break result,
        }
    };
    while let Ok(event) = login.try_recv() {
        let _ = events.send(event.into()).await;
    }
    result
}
