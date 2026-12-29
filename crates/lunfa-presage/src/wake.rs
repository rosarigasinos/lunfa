//! Reconnecting promptly after the computer wakes from sleep, or when asked.
//!
//! Tokio's timers run on the monotonic clock, which stops while the computer sleeps. So
//! after a night's suspend a receive loop could wait out the rest of a 60 s backoff, or
//! sit on a dead socket until two keepalives (30 s apart) fail. Instead it watches for the
//! wall clock jumping ahead of the monotonic one, which is what a resume looks like, and
//! reconnects at once. [`lunfa_core::Command::Reconnect`] does the same on demand, for
//! a network change the UI hears about.
//!
//! This needs a monotonic clock that stops during suspend: Linux's `CLOCK_MONOTONIC`
//! and macOS's `CLOCK_UPTIME_RAW` do. On Windows `Instant` keeps counting through sleep,
//! so a resume may never show here; the keepalives still notice a dead socket, only
//! later, and `Reconnect` works the same. An NTP step forward of more than [`JUMP`]
//! looks like a resume and costs one harmless reconnect.

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use tokio::sync::Notify;

/// How often the clocks are compared.
const CHECK_EVERY: Duration = Duration::from_secs(2);
/// How far the wall clock may run ahead of the monotonic one before it counts as a
/// resume: more than a busy machine's scheduling delay, far less than a nap.
const JUMP: Duration = Duration::from_secs(5);
/// A connection younger than this isn't dropped when a reconnect is asked for, so
/// repeated asks can't hammer Signal's servers. The ask is held until the connection is
/// this old, and any number of asks meanwhile make one reconnect.
pub(crate) const KEEP_FRESH: Duration = Duration::from_secs(10);

/// Why a receive loop should reconnect now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Woken {
    /// The computer slept and woke.
    Resumed,
    /// Someone asked ([`lunfa_core::Command::Reconnect`]).
    Asked,
}

/// Each account's reconnect bell: rung by [`lunfa_core::Command::Reconnect`].
pub(crate) type Bell = Arc<Notify>;

/// Resolves once the computer has woken from sleep or `bell` rang. Cancellation safe:
/// dropping it loses nothing but the current comparison window (and a ring waits as a
/// permit for the next call).
pub(crate) async fn woken(bell: &Notify) -> Woken {
    let mut tick = tokio::time::interval(CHECK_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut since = Clocks::now();
    loop {
        tokio::select! {
            () = bell.notified() => return Woken::Asked,
            _ = tick.tick() => {
                let now = Clocks::now();
                if now.jumped_since(since) {
                    return Woken::Resumed;
                }
                since = now;
            }
        }
    }
}

/// The two clocks, read together.
#[derive(Debug, Clone, Copy)]
struct Clocks {
    monotonic: Instant,
    wall: SystemTime,
}

impl Clocks {
    fn now() -> Self {
        Self {
            monotonic: Instant::now(),
            wall: SystemTime::now(),
        }
    }

    /// Whether the wall clock ran ahead of the monotonic one by more than [`JUMP`].
    fn jumped_since(self, before: Self) -> bool {
        let monotonic = self.monotonic.saturating_duration_since(before.monotonic);
        // A wall clock set back is no resume.
        let Ok(wall) = self.wall.duration_since(before.wall) else {
            return false;
        };
        wall > monotonic.saturating_add(JUMP)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wall_clock_far_ahead_of_the_monotonic_one_is_a_resume() {
        let before = Clocks::now();
        let slept = Clocks {
            monotonic: before.monotonic + Duration::from_secs(2),
            wall: before.wall + Duration::from_secs(8 * 3600),
        };
        assert!(slept.jumped_since(before));
        let busy = Clocks {
            monotonic: before.monotonic + Duration::from_secs(2),
            wall: before.wall + Duration::from_secs(4),
        };
        assert!(!busy.jumped_since(before), "a slow tick isn't a resume");
        let set_back = Clocks {
            monotonic: before.monotonic + Duration::from_secs(2),
            wall: before.wall - Duration::from_secs(3600),
        };
        assert!(!set_back.jumped_since(before));
    }

    #[test]
    fn a_ring_wakes_at_once_and_waits_if_nobody_listens() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .unwrap();
        rt.block_on(async {
            let bell = Notify::new();
            bell.notify_one();
            assert_eq!(woken(&bell).await, Woken::Asked);
            // Paused time: the clocks move together, so only the ring ends the wait.
            let waited = tokio::time::timeout(Duration::from_secs(30), woken(&bell)).await;
            assert!(waited.is_err());
        });
    }
}
