//! When to try again after a connection was lost.

use std::time::Duration;

use tokio::time::Instant;

use super::Error;

const GIVE_UP_AFTER: Duration = Duration::from_secs(15 * 60);
const DELAYS: [u64; 4] = [1, 2, 4, 5];
/// Slow and few, so that fail2ban does not lock the user out.
const REJECTED_DELAY: Duration = Duration::from_secs(15);
const MAX_REJECTIONS: u32 = 3;
/// A connection that ends sooner is a failed attempt, or some servers would be logged in to
/// every second for ever.
const STEADY: Duration = Duration::from_secs(30);

#[derive(Default)]
pub struct Retry {
    /// When it began to fail.
    since: Option<Instant>,
    attempts: usize,
    rejections: u32,
}

impl Retry {
    /// How long to wait after a connection was lost that had lasted this long.
    pub fn lost(&mut self, lasted: Duration, reason: String) -> Result<(Duration, String), Error> {
        if lasted >= STEADY {
            *self = Self::default();
        }
        self.after(Error::Unreachable(reason))
    }

    /// How long to wait after a failed attempt, or the error to give up with.
    pub fn after(&mut self, error: Error) -> Result<(Duration, String), Error> {
        let (delay, reason) = match error {
            Error::Unreachable(reason) => {
                let delay = DELAYS[self.attempts.min(DELAYS.len() - 1)];
                self.attempts += 1;
                (Duration::from_secs(delay), reason)
            }
            Error::Rejected(reason) if self.rejections < MAX_REJECTIONS => {
                self.rejections += 1;
                (REJECTED_DELAY, reason)
            }
            error => return Err(error),
        };
        if self.since.get_or_insert_with(Instant::now).elapsed() > GIVE_UP_AFTER {
            return Err(Error::Unreachable(format!("gave up reconnecting: {reason}")));
        }
        Ok((delay, reason))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_longer_unless_the_connection_had_lasted() {
        let mut retry = Retry::default();
        let mut lost = |lasted| {
            let (delay, _) = retry.lost(Duration::from_secs(lasted), String::new()).unwrap();
            delay.as_secs()
        };
        assert_eq!([0, 1, 2, 3, 4].map(|_| lost(1)), [1, 2, 4, 5, 5]);
        assert_eq!([lost(60), lost(1)], [1, 2]);
    }

    #[test]
    fn stops_after_a_few_refusals() {
        let mut retry = Retry::default();
        let mut refused = || retry.after(Error::Rejected(String::new()));
        assert!((0..MAX_REJECTIONS).all(|_| refused().is_ok_and(|(d, _)| d == REJECTED_DELAY)));
        assert!(matches!(refused(), Err(Error::Rejected(_))));
    }
}
