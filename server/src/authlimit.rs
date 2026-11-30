//! Failed-authentication limiting, for a server that may face the internet.
//!
//! Every credential check — password sign-in, API key, device token, pairing code,
//! first-run setup code — asks [`AuthLimiter::check`] before looking at the credential
//! and reports the outcome afterwards. Refusals are `429 rate_limited` with
//! `Retry-After`. State is in memory only (a restart forgets it) and bounded: a table at
//! [`MAX_RECORDS`] drops its least recently updated tenth, unlocked records first.
//!
//! **Per client address, per kind of credential** (an IPv6 client counts as its /64):
//! the first [`FREE_FAILURES`] failures within [`WINDOW`] cost nothing; after that each
//! attempt must wait 1 s, 2 s, 4 s … up to [`MAX_DELAY`] after the previous failure; at
//! [`LOCKOUT_AFTER`] failures within the window the address is locked out of that kind
//! for [`LOCKOUT`] (and again after each further failure while the window still holds
//! [`LOCKOUT_AFTER`]). A successful sign-in clears the address's sign-in record.
//!
//! **Per user name** (sign-in only), against guessing spread over many addresses: once a
//! name has [`USER_FAILURES`] failures within the window, from any mix of addresses,
//! each address *that has itself failed for that name* may try it only once per
//! [`USER_LOCKOUT`]. Addresses with no failures for the name are never held back, so an
//! attacker cannot lock the real admin out by hammering the user name — the admin signs
//! in from their own address as usual. A success clears that address's failures for
//! the name.
//!
//! **Pairing codes, globally:** at most [`PAIR_GLOBAL_FAILURES`] wrong codes per
//! [`PAIR_GLOBAL_WINDOW`] (one code's lifetime) from all addresses together, so even a
//! large botnet has a negligible chance at a live code. That can make code pairing wait
//! during an attack; pairing with the API key is not affected.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const WINDOW: Duration = Duration::from_secs(3600);
pub const FREE_FAILURES: usize = 5;
pub const MAX_DELAY: Duration = Duration::from_secs(60);
pub const LOCKOUT_AFTER: usize = 20;
pub const LOCKOUT: Duration = Duration::from_secs(15 * 60);
pub const USER_FAILURES: usize = 10;
pub const USER_LOCKOUT: Duration = Duration::from_secs(15 * 60);
pub const PAIR_GLOBAL_FAILURES: usize = 100;
pub const PAIR_GLOBAL_WINDOW: Duration = Duration::from_secs(10 * 60);
/// Records kept per table (addresses; user-name × address pairs) before the least
/// recently updated tenth is dropped: the memory bound under a flood.
const MAX_RECORDS: usize = 50_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Login,
    ApiKey,
    DeviceToken,
    PairingCode,
    SetupCode,
}

impl Kind {
    fn noun(self) -> &'static str {
        match self {
            Kind::Login => "sign-in",
            Kind::ApiKey => "API key",
            Kind::DeviceToken => "device token",
            Kind::PairingCode => "pairing",
            Kind::SetupCode => "setup",
        }
    }
}

/// A refusal: how long until the caller may try again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limited {
    pub retry_after: Duration,
    pub kind: Kind,
}

impl Limited {
    /// Whole seconds for `Retry-After`, at least 1.
    pub fn retry_secs(&self) -> u64 {
        let s = self.retry_after.as_secs() + u64::from(self.retry_after.subsec_nanos() > 0);
        s.max(1)
    }

    pub fn message(&self) -> String {
        let secs = self.retry_secs();
        let wait = if secs >= 90 { format!("{} minutes", secs.div_ceil(60)) } else { format!("{secs} seconds") };
        format!("Too many failed {} attempts; try again in {wait}", self.kind.noun())
    }
}

/// Addresses are tracked per IPv4 address and per IPv6 /64 (one subscriber's allocation).
type IpKey = Option<IpAddr>;

fn ip_key(ip: Option<IpAddr>) -> IpKey {
    ip.map(|ip| match ip.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6((u128::from(v6) & !((1u128 << 64) - 1)).into()),
        v4 => v4,
    })
}

#[derive(Default)]
struct Record {
    failures: VecDeque<Instant>,
    locked_until: Option<Instant>,
}

impl Record {
    fn prune(&mut self, now: Instant) {
        while self.failures.front().is_some_and(|t| now.saturating_duration_since(*t) >= WINDOW) {
            self.failures.pop_front();
        }
        if self.locked_until.is_some_and(|t| t <= now) {
            self.locked_until = None;
        }
    }

    fn is_empty(&self) -> bool {
        self.failures.is_empty() && self.locked_until.is_none()
    }

    /// Eviction order under memory pressure: unlocked before locked, then least recently
    /// failed first.
    fn eviction_rank(&self) -> (bool, Option<Instant>) {
        (self.locked_until.is_some(), self.failures.back().copied())
    }

    /// When the next attempt is allowed, if not now.
    fn wait(&self, now: Instant) -> Option<Duration> {
        if let Some(until) = self.locked_until.filter(|t| *t > now) {
            return Some(until - now);
        }
        let n = self.failures.len();
        if n < FREE_FAILURES {
            return None;
        }
        let shift = (n - FREE_FAILURES).min(16) as u32;
        let delay = Duration::from_secs(1u64 << shift).min(MAX_DELAY);
        let next = *self.failures.back()? + delay;
        (next > now).then(|| next - now)
    }

    /// Count a failure; true if it starts a lockout.
    fn fail(&mut self, now: Instant) -> bool {
        self.failures.push_back(now);
        while self.failures.len() > LOCKOUT_AFTER {
            self.failures.pop_front();
        }
        if self.failures.len() >= LOCKOUT_AFTER {
            self.locked_until = Some(now + LOCKOUT);
            return true;
        }
        false
    }
}

struct Tables {
    ips: HashMap<(Kind, IpKey), Record>,
    /// user name → address → failure times for that name from that address.
    users: HashMap<String, HashMap<IpKey, VecDeque<Instant>>>,
    pairing: VecDeque<Instant>,
    ops: u64,
    /// [`MAX_RECORDS`]; smaller in tests.
    max_records: usize,
}

impl Default for Tables {
    fn default() -> Self {
        Self { ips: HashMap::new(), users: HashMap::new(), pairing: VecDeque::new(), ops: 0, max_records: MAX_RECORDS }
    }
}

/// The keys of the `excess` lowest-ranked entries.
fn lowest<K, R: Ord + Copy>(entries: impl Iterator<Item = (K, R)>, excess: usize) -> Vec<K> {
    let mut v: Vec<(K, R)> = entries.collect();
    if excess == 0 || v.is_empty() {
        return Vec::new();
    }
    let excess = excess.min(v.len());
    v.select_nth_unstable_by_key(excess - 1, |(_, r)| *r);
    v.truncate(excess);
    v.into_iter().map(|(k, _)| k).collect()
}

impl Tables {
    /// How many entries to drop from a table holding `len`: none below the cap, else
    /// down to 90 % of it, so a flood pays for one eviction pass per tenth of the cap.
    fn excess(&self, len: usize) -> usize {
        if len < self.max_records {
            0
        } else {
            len - (self.max_records - self.max_records / 10)
        }
    }

    fn user_entries(&self) -> usize {
        self.users.values().map(HashMap::len).sum()
    }

    fn housekeeping(&mut self, now: Instant) {
        self.ops = self.ops.wrapping_add(1);
        if !self.ops.is_multiple_of(512) && self.ips.len() < self.max_records && self.users.len() < self.max_records {
            return;
        }
        self.ips.retain(|_, r| {
            r.prune(now);
            !r.is_empty()
        });
        self.users.retain(|_, by_ip| {
            by_ip.retain(|_, q| {
                prune_times(q, now, WINDOW);
                !q.is_empty()
            });
            !by_ip.is_empty()
        });
        // Still too many (a flood from countless addresses): drop the least recently
        // updated, unlocked ones first. Locked addresses go only if a whole tenth of the
        // table is locked, and then the stalest of them — never all at once, which would
        // hand every locked-out guesser a fresh start.
        let excess = self.excess(self.ips.len());
        for key in lowest(self.ips.iter().map(|(k, r)| (*k, r.eviction_rank())), excess) {
            self.ips.remove(&key);
        }
        let excess = self.excess(self.user_entries());
        let stale = lowest(
            self.users
                .iter()
                .flat_map(|(name, by_ip)| by_ip.iter().map(move |(ip, q)| ((name.clone(), *ip), q.back().copied()))),
            excess,
        );
        for (name, ip) in stale {
            if let Some(by_ip) = self.users.get_mut(&name) {
                by_ip.remove(&ip);
                if by_ip.is_empty() {
                    self.users.remove(&name);
                }
            }
        }
    }
}

fn prune_times(q: &mut VecDeque<Instant>, now: Instant, window: Duration) {
    while q.front().is_some_and(|t| now.saturating_duration_since(*t) >= window) {
        q.pop_front();
    }
}

/// User names are compared as sign-in compares them (trimmed); capped so a huge bogus
/// name can't bloat the table.
fn user_key(username: &str) -> String {
    username.trim().chars().take(64).collect::<String>().to_lowercase()
}

pub type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;

pub struct AuthLimiter {
    clock: Clock,
    tables: Mutex<Tables>,
}

impl Default for AuthLimiter {
    fn default() -> Self {
        Self::with_clock(Arc::new(Instant::now))
    }
}

impl AuthLimiter {
    pub fn with_clock(clock: Clock) -> Self {
        Self { clock, tables: Mutex::new(Tables::default()) }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Tables> {
        // A panic while holding the lock leaves consistent-enough counters.
        self.tables.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// May `ip` try a credential of this kind now?
    pub fn check(&self, kind: Kind, ip: Option<IpAddr>) -> Result<(), Limited> {
        let now = (self.clock)();
        let mut t = self.lock();
        t.housekeeping(now);
        if let Some(r) = t.ips.get_mut(&(kind, ip_key(ip))) {
            r.prune(now);
            if let Some(wait) = r.wait(now) {
                return Err(Limited { retry_after: wait, kind });
            }
        }
        if kind == Kind::PairingCode {
            prune_times(&mut t.pairing, now, PAIR_GLOBAL_WINDOW);
            if t.pairing.len() >= PAIR_GLOBAL_FAILURES {
                let oldest = t.pairing.front().copied().unwrap_or(now);
                let wait = (oldest + PAIR_GLOBAL_WINDOW).saturating_duration_since(now);
                return Err(Limited { retry_after: wait.max(Duration::from_secs(1)), kind });
            }
        }
        Ok(())
    }

    /// May `ip` try to sign in as `username` now?
    pub fn check_login(&self, ip: Option<IpAddr>, username: &str) -> Result<(), Limited> {
        self.check(Kind::Login, ip)?;
        let now = (self.clock)();
        let mut t = self.lock();
        let key = ip_key(ip);
        let Some(by_ip) = t.users.get_mut(&user_key(username)) else { return Ok(()) };
        by_ip.values_mut().for_each(|q| prune_times(q, now, WINDOW));
        let total: usize = by_ip.values().map(VecDeque::len).sum();
        if total < USER_FAILURES {
            return Ok(());
        }
        match by_ip.get(&key).and_then(|q| q.back()) {
            Some(last) if *last + USER_LOCKOUT > now => {
                Err(Limited { retry_after: *last + USER_LOCKOUT - now, kind: Kind::Login })
            }
            _ => Ok(()),
        }
    }

    /// Count a failed attempt. Returns true when it locks the address out.
    pub fn fail(&self, kind: Kind, ip: Option<IpAddr>) -> bool {
        let now = (self.clock)();
        let mut t = self.lock();
        t.housekeeping(now);
        if kind == Kind::PairingCode {
            t.pairing.push_back(now);
            while t.pairing.len() > PAIR_GLOBAL_FAILURES {
                t.pairing.pop_front();
            }
        }
        let r = t.ips.entry((kind, ip_key(ip))).or_default();
        r.prune(now);
        r.fail(now)
    }

    /// Count a failed sign-in. Returns true when it locks the address out.
    pub fn fail_login(&self, ip: Option<IpAddr>, username: &str) -> bool {
        let locked = self.fail(Kind::Login, ip);
        let now = (self.clock)();
        let mut t = self.lock();
        let q = t.users.entry(user_key(username)).or_default().entry(ip_key(ip)).or_default();
        q.push_back(now);
        while q.len() > LOCKOUT_AFTER {
            q.pop_front();
        }
        locked
    }

    /// A successful sign-in: forget this address's sign-in failures, overall and for
    /// this user name.
    pub fn succeed_login(&self, ip: Option<IpAddr>, username: &str) {
        let mut t = self.lock();
        let key = ip_key(ip);
        t.ips.remove(&(Kind::Login, key));
        let name = user_key(username);
        if let Some(by_ip) = t.users.get_mut(&name) {
            by_ip.remove(&key);
            if by_ip.is_empty() {
                t.users.remove(&name);
            }
        }
    }
}

/// A user name as it may appear in a log line: no control characters or quotes (which
/// could forge or confuse a fail2ban match), at most 64 characters.
pub fn loggable_username(u: &str) -> String {
    u.trim()
        .chars()
        .take(64)
        .map(|c| if c.is_control() || c == '\'' || c == '"' || c == '\\' { '?' } else { c })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestClock(Arc<Mutex<Instant>>);

    impl TestClock {
        fn new() -> (Self, AuthLimiter) {
            let now = Arc::new(Mutex::new(Instant::now()));
            let c = now.clone();
            (Self(now), AuthLimiter::with_clock(Arc::new(move || *c.lock().unwrap())))
        }
        fn advance(&self, d: Duration) {
            *self.0.lock().unwrap() += d;
        }
    }

    fn ip(s: &str) -> Option<IpAddr> {
        Some(s.parse().unwrap())
    }

    #[test]
    fn delays_grow_after_the_free_failures_then_lock_out() {
        let (clock, l) = TestClock::new();
        let a = ip("203.0.113.9");
        for _ in 0..FREE_FAILURES {
            assert!(l.check(Kind::ApiKey, a).is_ok());
            assert!(!l.fail(Kind::ApiKey, a));
        }
        // 5 failures: the next attempt waits 1 s, then 2 s, 4 s …
        let mut expected = Duration::from_secs(1);
        for n in FREE_FAILURES..LOCKOUT_AFTER - 1 {
            let wait = l.check(Kind::ApiKey, a).unwrap_err();
            assert_eq!(wait.retry_after, expected, "after {n} failures");
            assert_eq!(wait.kind, Kind::ApiKey);
            clock.advance(expected);
            assert!(l.check(Kind::ApiKey, a).is_ok());
            assert!(!l.fail(Kind::ApiKey, a));
            expected = (expected * 2).min(MAX_DELAY);
        }
        clock.advance(MAX_DELAY);
        assert!(l.fail(Kind::ApiKey, a), "the 20th failure locks out");
        let locked = l.check(Kind::ApiKey, a).unwrap_err();
        assert_eq!(locked.retry_after, LOCKOUT);
        assert_eq!(locked.retry_secs(), 900);
        assert!(locked.message().contains("15 minutes"), "{}", locked.message());

        // Other kinds and other addresses are unaffected.
        assert!(l.check(Kind::Login, a).is_ok());
        assert!(l.check(Kind::ApiKey, ip("203.0.113.10")).is_ok());

        // After the lockout one more try; failing it locks out again.
        clock.advance(LOCKOUT);
        assert!(l.check(Kind::ApiKey, a).is_ok());
        assert!(l.fail(Kind::ApiKey, a));
        assert!(l.check(Kind::ApiKey, a).is_err());

        // An hour without failures forgets everything.
        clock.advance(WINDOW);
        assert!(l.check(Kind::ApiKey, a).is_ok());
        l.fail(Kind::ApiKey, a);
        assert!(l.check(Kind::ApiKey, a).is_ok(), "one fresh failure is free again");
    }

    #[test]
    fn ipv6_clients_count_per_64() {
        let (_clock, l) = TestClock::new();
        for i in 0..FREE_FAILURES {
            l.fail(Kind::DeviceToken, ip(&format!("2001:db8:1:2::{i:x}")));
        }
        assert!(l.check(Kind::DeviceToken, ip("2001:db8:1:2::ffff")).is_err());
        assert!(l.check(Kind::DeviceToken, ip("2001:db8:1:3::1")).is_ok());
    }

    #[test]
    fn a_successful_sign_in_resets_the_address() {
        let (_clock, l) = TestClock::new();
        let a = ip("198.51.100.1");
        for _ in 0..FREE_FAILURES {
            l.fail_login(a, "admin");
        }
        assert!(l.check_login(a, "admin").is_err());
        l.succeed_login(a, "Admin ");
        assert!(l.check_login(a, "admin").is_ok());
    }

    #[test]
    fn a_distributed_guess_cannot_lock_the_admin_out() {
        let (clock, l) = TestClock::new();
        // A botnet: one wrong password each from many addresses.
        for i in 0..USER_FAILURES as u8 {
            let bot = ip(&format!("192.0.2.{i}"));
            assert!(l.check_login(bot, "admin").is_ok());
            l.fail_login(bot, "admin");
        }
        // Each bot that failed now waits; it may not simply try again.
        let bot = ip("192.0.2.0");
        let wait = l.check_login(bot, "admin").unwrap_err();
        assert!(wait.retry_after <= USER_LOCKOUT && wait.retry_after > USER_LOCKOUT - Duration::from_secs(1));
        // Other user names from the same bot are only subject to the per-address rules.
        assert!(l.check_login(bot, "someone").is_ok());
        // The admin, from an address that hasn't failed, is never held back …
        let home = ip("203.0.113.50");
        assert!(l.check_login(home, "admin").is_ok());
        // … and a typo there costs at most one user lockout period, not forever.
        l.fail_login(home, "admin");
        assert!(l.check_login(home, "admin").is_err());
        clock.advance(USER_LOCKOUT);
        assert!(l.check_login(home, "admin").is_ok());
        l.succeed_login(home, "admin");
        assert!(l.check_login(home, "admin").is_ok());
        // The window passes and the name is clear for everyone.
        clock.advance(WINDOW);
        assert!(l.check_login(bot, "admin").is_ok());
    }

    #[test]
    fn wrong_pairing_codes_are_capped_globally() {
        let (clock, l) = TestClock::new();
        // Many addresses, few failures each: the per-address rules never trigger.
        for i in 0..PAIR_GLOBAL_FAILURES {
            let a = ip(&format!("10.{}.{}.1", i / 250, i % 250));
            assert!(l.check(Kind::PairingCode, a).is_ok(), "attempt {i}");
            l.fail(Kind::PairingCode, a);
        }
        let fresh = ip("10.200.0.1");
        let w = l.check(Kind::PairingCode, fresh).unwrap_err();
        assert!(w.retry_after <= PAIR_GLOBAL_WINDOW);
        assert!(l.check(Kind::ApiKey, fresh).is_ok(), "API-key pairing is not affected");
        clock.advance(PAIR_GLOBAL_WINDOW);
        assert!(l.check(Kind::PairingCode, fresh).is_ok());
    }

    #[test]
    fn a_flood_evicts_the_stalest_unlocked_addresses_and_keeps_the_locked_ones() {
        let (clock, l) = TestClock::new();
        let cap = 1000;
        l.lock().max_records = cap;
        // Two addresses locked out at the start.
        let locked = [ip("198.51.100.1"), ip("198.51.100.2")];
        for a in locked {
            for _ in 0..LOCKOUT_AFTER {
                l.fail(Kind::ApiKey, a);
            }
            assert!(l.check(Kind::ApiKey, a).is_err());
        }
        // An address that is merely slowed, then a flood of one failure each from
        // countless others, newer than it.
        let slowed = ip("198.51.100.3");
        for _ in 0..FREE_FAILURES {
            l.fail(Kind::ApiKey, slowed);
        }
        clock.advance(Duration::from_millis(1));
        for i in 0..3 * cap as u32 {
            l.fail(Kind::ApiKey, Some(IpAddr::from((0x0A00_0000 + i).to_be_bytes())));
            clock.advance(Duration::from_micros(1));
            assert!(l.lock().ips.len() <= cap, "bounded after {i}");
        }
        // The locked addresses are still locked; the stalest unlocked one was forgotten.
        for a in locked {
            assert!(l.check(Kind::ApiKey, a).is_err(), "{a:?} still locked out");
        }
        assert!(l.check(Kind::ApiKey, slowed).is_ok(), "the stalest unlocked record went first");
        // The newest flood addresses are still remembered.
        let t = l.lock();
        let newest = Some(IpAddr::from((0x0A00_0000 + 3 * cap as u32 - 1).to_be_bytes()));
        assert!(t.ips.contains_key(&(Kind::ApiKey, newest)));
        assert!(t.ips.len() >= cap - cap / 10 - 1);
    }

    #[test]
    fn a_table_of_only_locked_addresses_still_stays_bounded() {
        let (clock, l) = TestClock::new();
        let cap = 100;
        l.lock().max_records = cap;
        for i in 0..3 * cap as u32 {
            let a = Some(IpAddr::from((0x0A00_0000 + i).to_be_bytes()));
            for _ in 0..LOCKOUT_AFTER {
                l.fail(Kind::Login, a);
            }
            clock.advance(Duration::from_micros(1));
            assert!(l.lock().ips.len() <= cap);
        }
        // Only the stalest went: the most recent lockouts hold.
        let newest = Some(IpAddr::from((0x0A00_0000 + 3 * cap as u32 - 1).to_be_bytes()));
        assert!(l.check(Kind::Login, newest).is_err());
        assert!(l.lock().ips.len() >= cap - cap / 10 - 1);
    }

    #[test]
    fn user_name_records_are_bounded_too() {
        let (clock, l) = TestClock::new();
        let cap = 200;
        l.lock().max_records = cap;
        // A botnet against one name: one record per address under that name.
        for i in 0..3 * cap as u32 {
            l.fail_login(Some(IpAddr::from((0x0A00_0000 + i).to_be_bytes())), "admin");
            clock.advance(Duration::from_micros(1));
            l.check(Kind::Login, None).ok();
            assert!(l.lock().user_entries() <= cap + 1, "bounded after {i}");
        }
        // The newest address is still held to the per-name rule.
        let newest = Some(IpAddr::from((0x0A00_0000 + 3 * cap as u32 - 1).to_be_bytes()));
        assert!(l.check_login(newest, "admin").is_err());
    }

    #[test]
    fn usernames_are_made_safe_for_log_lines() {
        assert_eq!(loggable_username("admin"), "admin");
        assert_eq!(loggable_username("x' from 9.9.9.9\nFailed"), "x? from 9.9.9.9?Failed");
        assert_eq!(loggable_username(&"a".repeat(100)).len(), 64);
    }
}
