//! Wrong-password throttling for remote logins (SPEC-B-13).
//!
//! - **Per address:** after [`PER_ADDRESS`] wrong passwords in a row an
//!   address waits [`FIRST_LOCKOUT`], doubling with every further lockout
//!   up to [`MAX_LOCKOUT`]. A right password clears its record.
//! - **Overall:** more than [`GLOBAL_BUDGET`] wrong passwords from all
//!   addresses together within [`GLOBAL_WINDOW`] make every remote login
//!   wait until the window has room again, so guessing from many addresses
//!   gains little. The Host never logs in, so it is never locked out.
//! - **Bounded:** records whose lockout is over and whose last wrong
//!   password is older than [`FORGET_AFTER`] are pruned, and at most
//!   [`MAX_TRACKED`] addresses are kept (the oldest go first).
//!
//! Pure: every call takes `now`, so the rules are unit-tested without
//! waiting.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::time::{Duration, Instant};

pub const PER_ADDRESS: u32 = 5;
pub const FIRST_LOCKOUT: Duration = Duration::from_secs(30);
pub const MAX_LOCKOUT: Duration = Duration::from_secs(3600);
pub const GLOBAL_BUDGET: usize = 30;
pub const GLOBAL_WINDOW: Duration = Duration::from_secs(600);
pub const FORGET_AFTER: Duration = Duration::from_secs(24 * 3600);
pub const MAX_TRACKED: usize = 4096;

#[derive(Debug, Default)]
pub struct Throttle {
    addresses: HashMap<IpAddr, Record>,
    /// When each recent wrong password came, oldest first (all addresses).
    recent: VecDeque<Instant>,
}

#[derive(Debug, Clone, Copy)]
struct Record {
    failures: u32,
    lockouts: u32,
    locked_until: Option<Instant>,
    last_failure: Instant,
}

impl Throttle {
    /// `Err(wait)` when a login from `ip` must not even be tried now.
    pub fn check(&mut self, ip: IpAddr, now: Instant) -> Result<(), Duration> {
        if let Some(until) = self.addresses.get(&ip).and_then(|r| r.locked_until)
            && now < until
        {
            return Err(until - now);
        }
        self.expire(now);
        if self.recent.len() >= GLOBAL_BUDGET {
            let oldest = self.recent[0];
            return Err((oldest + GLOBAL_WINDOW).saturating_duration_since(now));
        }
        Ok(())
    }

    /// A wrong password from `ip`.
    pub fn failed(&mut self, ip: IpAddr, now: Instant) {
        self.expire(now);
        self.recent.push_back(now);
        let r = self.addresses.entry(ip).or_insert(Record {
            failures: 0,
            lockouts: 0,
            locked_until: None,
            last_failure: now,
        });
        r.failures += 1;
        r.last_failure = now;
        if r.failures >= PER_ADDRESS {
            r.failures = 0;
            let factor = 1u32 << r.lockouts.min(16);
            r.locked_until = Some(now + (FIRST_LOCKOUT * factor).min(MAX_LOCKOUT));
            r.lockouts += 1;
        }
        self.prune(now);
    }

    /// The right password from `ip`.
    pub fn succeeded(&mut self, ip: IpAddr) {
        self.addresses.remove(&ip);
    }

    pub fn tracked(&self) -> usize {
        self.addresses.len()
    }

    fn expire(&mut self, now: Instant) {
        while self
            .recent
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= GLOBAL_WINDOW)
        {
            self.recent.pop_front();
        }
    }

    fn prune(&mut self, now: Instant) {
        self.addresses.retain(|_, r| {
            r.locked_until.is_some_and(|t| now < t)
                || now.saturating_duration_since(r.last_failure) < FORGET_AFTER
        });
        if self.addresses.len() > MAX_TRACKED {
            let mut by_age: Vec<(IpAddr, Instant)> = self
                .addresses
                .iter()
                .map(|(ip, r)| (*ip, r.last_failure))
                .collect();
            by_age.sort_by_key(|(_, t)| *t);
            let extra = self.addresses.len() - MAX_TRACKED;
            for (ip, _) in by_age.into_iter().take(extra) {
                self.addresses.remove(&ip);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(n: u32) -> IpAddr {
        IpAddr::V4(std::net::Ipv4Addr::from(0x0a00_0000 + n))
    }

    #[test]
    fn lockouts_double_and_a_right_password_clears_them() {
        let mut t = Throttle::default();
        let start = Instant::now();
        let mut now = start;
        let mut waits = Vec::new();
        for _ in 0..3 {
            for _ in 0..PER_ADDRESS {
                assert!(t.check(ip(1), now).is_ok());
                t.failed(ip(1), now);
            }
            let wait = t.check(ip(1), now).unwrap_err();
            waits.push(wait);
            now += wait;
            // Spread out so the overall budget isn't what stops it.
            now += GLOBAL_WINDOW;
        }
        assert_eq!(waits, [FIRST_LOCKOUT, FIRST_LOCKOUT * 2, FIRST_LOCKOUT * 4]);
        t.succeeded(ip(1));
        for _ in 0..PER_ADDRESS {
            t.failed(ip(1), now);
        }
        assert_eq!(
            t.check(ip(1), now),
            Err(FIRST_LOCKOUT),
            "back to the first step"
        );
    }

    #[test]
    fn a_lockout_never_exceeds_the_cap() {
        let mut t = Throttle::default();
        let mut now = Instant::now();
        let mut last = Duration::ZERO;
        for _ in 0..12 {
            for _ in 0..PER_ADDRESS {
                t.failed(ip(1), now);
            }
            last = t.check(ip(1), now).unwrap_err();
            assert!(last <= MAX_LOCKOUT);
            now += last + GLOBAL_WINDOW;
        }
        assert_eq!(last, MAX_LOCKOUT);
    }

    #[test]
    fn many_addresses_share_one_overall_budget() {
        let mut t = Throttle::default();
        let now = Instant::now();
        for n in 0..GLOBAL_BUDGET as u32 {
            assert!(t.check(ip(n), now).is_ok());
            t.failed(ip(n), now);
        }
        // A fresh address is refused too, until the window has room.
        assert_eq!(t.check(ip(9999), now), Err(GLOBAL_WINDOW));
        assert!(t.check(ip(9999), now + GLOBAL_WINDOW).is_ok());
    }

    #[test]
    fn old_records_are_pruned_and_the_table_is_bounded() {
        let mut t = Throttle::default();
        let start = Instant::now();
        t.failed(ip(1), start);
        t.failed(ip(2), start + FORGET_AFTER + Duration::from_secs(1));
        assert_eq!(t.tracked(), 1, "the day-old record is gone");

        let mut t = Throttle::default();
        let mut now = start;
        for n in 0..(MAX_TRACKED as u32 + 50) {
            // Past the overall window each time: only the table bound acts.
            now += GLOBAL_WINDOW / 100;
            t.failed(ip(n), now);
        }
        assert_eq!(t.tracked(), MAX_TRACKED);
    }
}
