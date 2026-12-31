//! Keeps a server connected for something that runs beside the terminals.

use std::time::Duration;

use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, timeout};
use tokio_util::sync::CancellationToken;

use super::auth::Memory;
use super::config::Plan;
use super::connect::{Connection, Services, WIDE, open};
use super::retry::Retry;
use super::{Error, LoginEvent, Ui, relay, sanitize};

/// There is no connection. It is tried again by itself while `retrying`, or else only when asked.
pub struct Lost {
    pub reason: String,
    pub retrying: bool,
}

/// Connects again and again. After [`Self::connect`], call either [`Self::until_lost`] or
/// [`Self::failed`], and start over.
pub struct Keeper<'a, E> {
    plan: &'a Plan,
    services: &'a dyn Services,
    events: &'a mpsc::Sender<E>,
    /// Connect now instead of waiting, or again after giving up.
    retry_now: watch::Receiver<()>,
    ui: Ui,
    login: mpsc::Receiver<LoginEvent>,
    memory: Memory,
    retry: Retry,
    /// How long to wait before the next attempt and why, or the error to give up with.
    next: Option<Result<(Duration, String), Error>>,
}

impl<'a, E: From<LoginEvent> + From<Lost>> Keeper<'a, E> {
    pub fn new(
        plan: &'a Plan,
        services: &'a dyn Services,
        events: &'a mpsc::Sender<E>,
        retry_now: watch::Receiver<()>,
    ) -> Self {
        let (login_tx, login) = mpsc::channel(64);
        Self {
            plan,
            services,
            events,
            retry_now,
            ui: Ui::new(login_tx),
            login,
            memory: Memory::default(),
            retry: Retry::default(),
            next: None,
        }
    }

    /// Tries until connected. `None` if nobody can ask to try again any more.
    pub async fn connect(&mut self) -> Option<Connection> {
        loop {
            if let Some(next) = self.next.take()
                && !self.wait(next).await
            {
                return None;
            }
            let opening = open(self.plan, self.services, &mut self.memory, &self.ui, WIDE);
            match relay(&mut self.login, self.events, opening).await {
                Ok(connection) => return Some(connection),
                Err(e) => self.failed(e),
            }
        }
    }

    /// Waits until a connection that works has ended.
    pub async fn until_lost(&mut self, closed: &CancellationToken) {
        self.memory.reconnecting = true;
        let since = Instant::now();
        relay(&mut self.login, self.events, closed.cancelled()).await;
        self.next = Some(self.retry.lost(since.elapsed(), "connection lost".into()));
    }

    /// The new connection is of no use.
    pub fn failed(&mut self, error: Error) {
        self.next = Some(match self.memory.reconnecting {
            true => self.retry.after(error),
            // The first login failed: that is for the user to solve.
            false => Err(error),
        });
    }

    /// Returns false if nobody can ask to try again any more.
    async fn wait(&mut self, next: Result<(Duration, String), Error>) -> bool {
        self.retry_now.mark_unchanged();
        let (delay, reason) = match next {
            Ok((delay, reason)) => (Some(delay), reason),
            Err(e) => {
                // The user will try again, and can then be asked.
                self.memory.reconnecting = false;
                self.memory.release_exit_node();
                self.retry = Retry::default();
                (None, e.to_string())
            }
        };
        let lost = Lost { reason: sanitize(&reason), retrying: delay.is_some() };
        let _ = self.events.send(lost.into()).await;
        let asked = self.retry_now.changed();
        match delay {
            Some(delay) => timeout(delay, asked).await.unwrap_or(Ok(())).is_ok(),
            None => asked.await.is_ok(),
        }
    }
}
