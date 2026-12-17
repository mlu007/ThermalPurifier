//! Independent, rate-limited control of verified appliance state.
use std::time::{Duration, Instant};

pub(crate) type Snapshot = (bool, &'static str, Option<u8>);
pub(crate) const CHECK_INTERVAL: Duration = Duration::from_secs(10);
const POWER_COOLDOWN: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Observe,
    Set(u8),
    PowerOn(Option<u8>),
}

pub(crate) struct Guard {
    next: Instant,
    failures: u8,
    startup: bool,
    armed: bool,
    off_votes: u8,
    last_applied: Option<u8>,
    power_not_before: Option<Instant>,
}

impl Guard {
    pub(crate) fn new(open_on_start: bool, now: Instant) -> Self {
        Self {
            next: now,
            failures: 0,
            startup: open_on_start,
            armed: false,
            off_votes: 0,
            last_applied: None,
            power_not_before: None,
        }
    }
    pub(crate) fn next(&self) -> Instant {
        self.next
    }
    pub(crate) fn wake(&mut self, now: Instant) {
        if self.failures == 0 && self.off_votes == 0 {
            self.next = now;
        }
    }
    pub(crate) fn request_changed(&mut self) {
        self.last_applied = None;
    }
    pub(crate) fn paused(&mut self) {
        self.armed = false;
        self.off_votes = 0;
        self.last_applied = None;
    }
    pub(crate) fn plan(
        &mut self,
        now: Instant,
        (on, mode, level): Snapshot,
        target: Option<u8>,
        active: bool,
        protection: bool,
    ) -> Action {
        if !active {
            self.paused();
            return Action::Observe;
        }
        if on {
            self.startup = false;
            self.armed = true;
            self.off_votes = 0;
            if let Some(target) = target {
                if mode == "favorite" && level == Some(target) {
                    self.last_applied = Some(target);
                } else if protection || self.last_applied != Some(target) {
                    return Action::Set(target);
                }
            }
        } else if self.startup {
            return Action::PowerOn(target);
        } else if self.armed && protection {
            self.off_votes = self.off_votes.saturating_add(1);
            if self.off_votes >= 2 && self.power_not_before.is_none_or(|t| now >= t) {
                return Action::PowerOn(target);
            }
        } else {
            self.off_votes = 0;
        }
        Action::Observe
    }
    pub(crate) fn success(&mut self, now: Instant, action: Action) {
        self.failures = 0;
        self.next = now + CHECK_INTERVAL;
        match action {
            Action::Observe => {}
            Action::Set(target) => self.last_applied = Some(target),
            Action::PowerOn(target) => {
                self.startup = false;
                self.armed = true;
                self.off_votes = 0;
                self.last_applied = target;
                self.power_not_before = Some(now + POWER_COOLDOWN);
            }
        }
    }
    pub(crate) fn fail(&mut self, now: Instant) {
        // A network error is not a second observation of power off.
        // Keep the last verified active state when a connection is lost.
        self.off_votes = 0;
        self.failures = self.failures.saturating_add(1);
        let seconds = (CHECK_INTERVAL.as_secs() << self.failures.min(4)).min(30);
        self.next = now + Duration::from_secs(seconds);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const ON: Snapshot = (true, "favorite", Some(2));
    const OFF: Snapshot = (false, "favorite", Some(2));
    #[test]
    fn the_regular_device_check_is_ten_seconds() {
        assert_eq!(CHECK_INTERVAL, Duration::from_secs(10));
    }
    #[test]
    fn confirmed_fault_restores_the_current_target_and_is_limited() {
        let now = Instant::now();
        let mut g = Guard::new(false, now);
        assert_eq!(g.plan(now, ON, Some(2), true, true), Action::Observe);
        g.success(now, Action::Observe);
        assert_eq!(g.next(), now + CHECK_INTERVAL);
        assert_eq!(g.plan(now, OFF, Some(2), true, true), Action::Observe);
        assert_eq!(
            g.plan(now, OFF, Some(0), true, true),
            Action::PowerOn(Some(0))
        );
        g.success(now, Action::PowerOn(Some(0)));
        assert_eq!(
            g.plan(now, (true, "favorite", Some(0)), Some(0), true, true),
            Action::Observe
        );
        assert_eq!(g.plan(now, ON, Some(0), true, true), Action::Set(0));
    }
    #[test]
    fn repeated_power_loss_has_a_cooldown() {
        let now = Instant::now();
        let mut g = Guard::new(false, now);
        g.success(now, Action::PowerOn(Some(2)));
        for sec in [10, 20, 29] {
            assert_eq!(
                g.plan(now + Duration::from_secs(sec), OFF, Some(2), true, true),
                Action::Observe
            );
        }
        assert_eq!(
            g.plan(now + POWER_COOLDOWN, OFF, Some(2), true, true),
            Action::PowerOn(Some(2))
        );
    }
    #[test]
    fn intentional_pause_and_an_off_device_at_launch_do_not_wake() {
        let now = Instant::now();
        let mut g = Guard::new(false, now);
        for _ in 0..5 {
            assert_eq!(g.plan(now, OFF, Some(4), true, true), Action::Observe);
        }
        assert_eq!(g.plan(now, ON, Some(2), true, true), Action::Observe);
        g.paused();
        for _ in 0..5 {
            assert_eq!(g.plan(now, OFF, Some(2), false, true), Action::Observe);
            assert_eq!(g.plan(now, OFF, Some(2), true, true), Action::Observe);
        }
        let mut startup = Guard::new(true, now);
        assert_eq!(startup.plan(now, OFF, None, false, true), Action::Observe);
        assert_eq!(
            startup.plan(now, OFF, None, true, false),
            Action::PowerOn(None)
        );
    }
    #[test]
    fn reconnect_requires_real_off_reads_and_keeps_bounded_backoff() {
        let now = Instant::now();
        let mut g = Guard::new(false, now);
        assert_eq!(g.plan(now, ON, Some(2), true, true), Action::Observe);
        assert_eq!(g.plan(now, OFF, Some(2), true, true), Action::Observe);
        for sec in [20, 30, 30, 30, 30] {
            g.fail(now);
            g.wake(now);
            assert_eq!(g.next(), now + Duration::from_secs(sec));
        }
        assert_eq!(g.plan(now, OFF, Some(2), true, true), Action::Observe);
        g.success(now, Action::Observe);
        assert_eq!(
            g.plan(now, OFF, Some(4), true, true),
            Action::PowerOn(Some(4))
        );
    }
    #[test]
    fn protection_off_honors_manual_and_new_temperature_only() {
        let now = Instant::now();
        let mut g = Guard::new(false, now);
        assert_eq!(g.plan(now, ON, Some(2), true, false), Action::Observe);
        for _ in 0..5 {
            assert_eq!(g.plan(now, OFF, Some(2), true, false), Action::Observe);
        }
        assert_eq!(
            g.plan(now, (true, "silent", Some(2)), Some(2), true, false),
            Action::Observe
        );
        assert_eq!(g.plan(now, ON, Some(4), true, false), Action::Set(4));
        g.success(now, Action::Set(4));
        assert_eq!(g.plan(now, ON, Some(4), true, false), Action::Observe);
    }
}
