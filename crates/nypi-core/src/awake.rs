//! The machine's awake time (decision D143): what a process can tell of a laptop's sleep from two
//! clocks. The wall clock (`Utc::now()`) runs on while the machine sleeps; the monotonic one
//! (`Instant`: `CLOCK_UPTIME_RAW` on macOS, `CLOCK_MONOTONIC` on Linux) stands still, and so do
//! the timers built on it. Read both at each look: what the wall clock ran ahead of the monotonic
//! one since the last look is a sleep (or the wall clock set forward). Whatever judges another
//! process by how long ago it last wrote a wall-clock time (the supervisor its hub's `beat`, the
//! watchdog a task's heartbeat) counts that time awake through an `AwakeClock`, so a machine that
//! slept, or woke for a moment (a Power Nap, a `DarkWake`), is never taken for a process that hung.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};

/// A difference between the two clocks above this, between two looks, is a jump. Below it is the
/// jitter of reading two clocks one after the other, and NTP's slewing (at most 0.5 ms a second).
pub const JUMP_TOLERANCE: Duration = Duration::from_secs(5);

/// How many sleeps are remembered: a day of a laptop's Power Naps, and the oldest go first.
const GAPS_KEPT: usize = 256;

/// What the clocks did between two looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Jump {
    /// The wall clock ran this much further than the monotonic one: the machine slept, or its
    /// clock was set forward.
    Forward(Duration),
    /// The wall clock went back this much against the monotonic one: it was set.
    Back(Duration),
}

/// A span of wall-clock time the machine was not awake for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Gap {
    start: DateTime<Utc>,
    end: DateTime<Utc>,
}

/// Both clocks as last read, and the sleeps seen between reads. Each process that judges by
/// wall-clock times keeps one and looks (`observe`) before it judges.
#[derive(Clone, Debug, Default)]
pub struct AwakeClock {
    /// The last look: the wall clock and the monotonic one, read together.
    last: Option<(DateTime<Utc>, Instant)>,
    /// The monotonic time of the last look that saw a jump.
    jumped_at: Option<Instant>,
    /// The sleeps seen, oldest first.
    gaps: VecDeque<Gap>,
}

impl AwakeClock {
    /// Look at both clocks (read together, `wall` first or last alike): the jump since the last
    /// look, if there was one. The first look has nothing to compare with.
    pub fn observe(&mut self, wall: DateTime<Utc>, mono: Instant) -> Option<Jump> {
        let (was_wall, was_mono) = self.last.replace((wall, mono))?;
        let awake =
            chrono::Duration::from_std(mono.saturating_duration_since(was_mono)).unwrap_or(chrono::TimeDelta::MAX);
        let drift = (wall - was_wall) - awake;
        let tolerance = chrono::Duration::from_std(JUMP_TOLERANCE).unwrap_or_default();
        let jump = if drift > tolerance {
            // Where in the span the sleep fell is not known: it is put last, which counts as
            // much of it as can be as asleep for anything written inside the span. A process
            // taken for hung costs more than one found hung a look later.
            self.gaps.push_back(Gap { start: wall - drift, end: wall });
            if self.gaps.len() > GAPS_KEPT {
                self.gaps.pop_front();
            }
            Jump::Forward(drift.to_std().unwrap_or_default())
        } else if drift < -tolerance {
            Jump::Back((-drift).to_std().unwrap_or_default())
        } else {
            return None;
        };
        self.jumped_at = Some(mono);
        Some(jump)
    }

    /// The wall-clock time between `from` and `to` that the machine slept, as these looks saw it.
    pub fn slept_between(&self, from: DateTime<Utc>, to: DateTime<Utc>) -> chrono::Duration {
        self.gaps.iter().map(|gap| (gap.end.min(to) - gap.start.max(from)).max(chrono::Duration::zero())).sum()
    }

    /// How long the machine was awake between `from` (a wall-clock time, such as one another
    /// process wrote) and `now`: never below zero.
    pub fn awake_between(&self, from: DateTime<Utc>, now: DateTime<Utc>) -> chrono::Duration {
        ((now - from) - self.slept_between(from, now)).max(chrono::Duration::zero())
    }

    /// How long the machine has been awake from the last jump to the last look; None when this
    /// clock has seen none, as a process that has just started has not.
    pub fn since_jump(&self) -> Option<Duration> {
        let (_, last) = self.last?;
        Some(last.saturating_duration_since(self.jumped_at?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(n: i64) -> chrono::Duration {
        chrono::Duration::seconds(n)
    }

    /// Both clocks move together while awake; a sleep moves only the wall clock, and it is
    /// counted out of what was awake. The clocks are made up, so nothing here waits.
    #[test]
    fn a_sleep_is_seen_between_two_looks_and_counted_out() {
        let (wall, mono) = (Utc::now(), Instant::now());
        let mut clock = AwakeClock::default();
        assert_eq!(clock.observe(wall, mono), None, "the first look has nothing to compare with");
        assert_eq!(clock.since_jump(), None);
        assert_eq!(clock.observe(wall + secs(30), mono + Duration::from_secs(30)), None, "awake");
        assert_eq!(
            clock.observe(wall + secs(32), mono + Duration::from_secs(31)),
            None,
            "a second of jitter is no jump"
        );
        // Ten minutes asleep, then a look 20 s after the wake.
        let woke = clock.observe(wall + secs(652), mono + Duration::from_secs(51));
        assert_eq!(woke, Some(Jump::Forward(Duration::from_secs(600))));
        assert_eq!(clock.since_jump(), Some(Duration::ZERO));
        let now = wall + secs(652);
        // Something written 25 s before the first look and seen now: awake for 77 s of it.
        let written = wall - secs(25);
        assert_eq!(clock.awake_between(written, now), secs(77));
        assert_eq!(clock.slept_between(written, now), secs(600));
        // Where in the span it slept is not known, so something written inside it is taken as
        // asleep for as much as can be: never found older than it is.
        assert_eq!(clock.awake_between(now - secs(3), now), secs(0));
        assert_eq!(clock.awake_between(now + secs(3), now), secs(0), "a time ahead of now is no time");
        clock.observe(wall + secs(682), mono + Duration::from_secs(81));
        assert_eq!(clock.since_jump(), Some(Duration::from_secs(30)), "awake since the wake");
        assert_eq!(clock.awake_between(now, wall + secs(682)), secs(30), "after the look, all awake");
    }

    /// A clock set back is a jump too (what waits on it starts again), but no sleep.
    #[test]
    fn a_clock_set_back_is_a_jump_and_no_sleep() {
        let (wall, mono) = (Utc::now(), Instant::now());
        let mut clock = AwakeClock::default();
        clock.observe(wall, mono);
        let back = clock.observe(wall - secs(60), mono + Duration::from_secs(30));
        assert_eq!(back, Some(Jump::Back(Duration::from_secs(90))));
        assert_eq!(clock.since_jump(), Some(Duration::ZERO));
        assert_eq!(clock.slept_between(wall - secs(3600), wall + secs(3600)), secs(0));
    }

    /// Repeated short wakes (Power Naps): each is a jump, and every sleep is counted out.
    #[test]
    fn every_nap_of_a_night_is_counted_out() {
        let (wall, mono) = (Utc::now(), Instant::now());
        let mut clock = AwakeClock::default();
        clock.observe(wall, mono);
        let (mut w, mut m) = (wall, mono);
        for _ in 0..20 {
            // Fifteen minutes asleep, then ten seconds awake.
            w += secs(900 + 10);
            m += Duration::from_secs(10);
            assert!(matches!(clock.observe(w, m), Some(Jump::Forward(_))));
        }
        assert_eq!(clock.awake_between(wall, w), secs(200), "twenty naps of ten seconds");
        assert_eq!(clock.since_jump(), Some(Duration::ZERO));
    }
}
