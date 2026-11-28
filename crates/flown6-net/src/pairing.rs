//! Pairing: the node shows a one-time code (12 characters, 60 bits). The orchestrator connects
//! via TLS; both see the peer's fingerprint. Both sides prove with an HMAC over the code, both
//! fingerprints and two nonces that they know the code and see the same certificates:
//!
//! 1. Orchestrator → Node: `nonce_o`
//! 2. Node → Orchestrator: `nonce_n`, `proof("node", …)`
//! 3. Orchestrator checks the proof (otherwise: wrong code or someone in between) and sends
//!    `proof("orchestrator", …)`; the node checks it and registers the orchestrator.
//!
//! Anyone who gets in between sees different fingerprints than the two ends and would have to
//! guess the code during the handshake.
//!
//! Guessing and invalidating the code are limited by [`Throttle`] (ADR 0034 addendum
//! 2026-11-17): per source address at most [`ATTEMPTS_PER_MINUTE`] attempts, after
//! [`FREE_WRONG`] wrong attempts a lockout that doubles with every further wrong one, and the code
//! is replaced only after [`WRONG_PER_CODE`] wrong attempts in total (or after a successful
//! pairing). A single address therefore can no longer invalidate the displayed code at will,
//! while the number of guesses per code stays tiny against 60 bits.

use crate::identity::Fingerprint;
use crate::{hex, random_bytes, unhex};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::time::{Duration, Instant};

/// Characters of the code: without 0/O and 1/I so it can be typed in (32 characters = 5 bits).
const ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
pub const CODE_LEN: usize = 12;

/// New code, e.g. `K7QX-3MNA-PZ2R`.
pub fn new_code() -> String {
    let b: [u8; CODE_LEN] = random_bytes();
    let raw: String = b
        .iter()
        .map(|x| ALPHABET[(x & 31) as usize] as char)
        .collect();
    format_code(&raw)
}

/// Has `s` the form of a code of [`new_code`] (`XXXX-XXXX-XXXX` from the code alphabet)?
pub fn looks_like_code(s: &str) -> bool {
    let raw: Vec<u8> = s.bytes().filter(|&b| b != b'-').collect();
    raw.len() == CODE_LEN
        && raw.iter().all(|b| ALPHABET.contains(b))
        && s == format_code(&String::from_utf8_lossy(&raw))
}

fn format_code(raw: &str) -> String {
    raw.as_bytes()
        .chunks(4)
        .map(|c| String::from_utf8_lossy(c).into_owned())
        .collect::<Vec<_>>()
        .join("-")
}

/// Normalise input: upper case, without separators and spaces.
pub fn normalize(code: &str) -> String {
    code.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

pub fn nonce() -> String {
    hex(&random_bytes::<16>())
}

fn mac(
    code: &str,
    role: &str,
    node: &Fingerprint,
    orch: &Fingerprint,
    nonce_o: &str,
    nonce_n: &str,
) -> Option<Hmac<Sha256>> {
    let mut m = Hmac::<Sha256>::new_from_slice(normalize(code).as_bytes()).ok()?;
    m.update(b"flown6-pair-v1\0");
    m.update(role.as_bytes());
    m.update(b"\0");
    m.update(&node.0);
    m.update(&orch.0);
    m.update(nonce_o.as_bytes());
    m.update(b"\0");
    m.update(nonce_n.as_bytes());
    Some(m)
}

/// Proof of one side (`role`: `node` or `orchestrator`).
pub fn proof(
    code: &str,
    role: &str,
    node: &Fingerprint,
    orch: &Fingerprint,
    nonce_o: &str,
    nonce_n: &str,
) -> String {
    mac(code, role, node, orch, nonce_o, nonce_n)
        .map(|m| hex(&m.finalize().into_bytes()))
        .unwrap_or_default()
}

/// Checks a proof in constant time.
pub fn verify(
    code: &str,
    role: &str,
    node: &Fingerprint,
    orch: &Fingerprint,
    nonce_o: &str,
    nonce_n: &str,
    proof: &str,
) -> bool {
    let (Some(m), Some(p)) = (mac(code, role, node, orch, nonce_o, nonce_n), unhex(proof)) else {
        return false;
    };
    m.verify_slice(&p).is_ok()
}

// ------------------------------------------------------------------ Throttling

/// Pairing attempts per source address within one minute.
pub const ATTEMPTS_PER_MINUTE: usize = 5;
/// Wrong attempts of an address without a lockout; every further one locks the address.
pub const FREE_WRONG: u32 = 2;
/// First lockout; doubles with every further wrong attempt, at most [`MAX_LOCK`].
const FIRST_LOCK: Duration = Duration::from_secs(30);
const MAX_LOCK: Duration = Duration::from_secs(3600);
/// Wrong attempts (from all addresses) after which the code is replaced.
pub const WRONG_PER_CODE: u32 = 10;
/// Addresses tracked at most (bounded memory).
pub const MAX_TRACKED: usize = 1024;
/// An address without a lockout and without attempts for this long is forgotten.
const FORGET: Duration = Duration::from_secs(3600);
const WINDOW: Duration = Duration::from_secs(60);

#[derive(Debug)]
struct Slot {
    recent: VecDeque<Instant>,
    wrong: u32,
    locked_until: Option<Instant>,
    last: Instant,
}

impl Slot {
    fn locked(&self, now: Instant) -> Option<Duration> {
        self.locked_until
            .filter(|t| *t > now)
            .map(|t| t.duration_since(now))
    }
}

/// Rate limit and lockout for pairing attempts per source address (IPv6 per /64).
#[derive(Debug, Default)]
pub struct Throttle {
    slots: HashMap<IpAddr, Slot>,
    wrong_for_code: u32,
}

/// Key of an address: IPv4 (also IPv4-mapped IPv6) as is, IPv6 per /64 (one host usually has a
/// whole /64).
fn key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => {
            let s = v6.segments();
            IpAddr::from([s[0], s[1], s[2], s[3], 0, 0, 0, 0])
        }
        v4 => v4,
    }
}

impl Throttle {
    /// Is the address locked out right now? Then: how long still. Does not count an attempt.
    pub fn locked(&self, ip: IpAddr, now: Instant) -> Option<Duration> {
        self.slots.get(&key(ip)).and_then(|s| s.locked(now))
    }

    /// Records an attempt of `ip`. `Err(wait)`: refused (rate limit or lockout), retry after `wait`.
    pub fn attempt(&mut self, ip: IpAddr, now: Instant) -> Result<(), Duration> {
        let k = key(ip);
        if !self.slots.contains_key(&k) && self.slots.len() >= MAX_TRACKED {
            self.prune(now);
            if self.slots.len() >= MAX_TRACKED {
                // Table full of locked or busy addresses: refuse new ones rather than forget
                // a lockout.
                return Err(WINDOW);
            }
        }
        let s = self.slots.entry(k).or_insert_with(|| Slot {
            recent: VecDeque::new(),
            wrong: 0,
            locked_until: None,
            last: now,
        });
        // Forget old wrong attempts after a quiet hour, counted from the last attempt or the end
        // of a lockout, whichever is later. Before, an address that had been locked once kept its
        // grown backoff forever.
        let quiet_since = s.locked_until.map_or(s.last, |t| t.max(s.last));
        if now
            .checked_duration_since(quiet_since)
            .is_some_and(|d| d >= FORGET)
        {
            s.wrong = 0;
            s.locked_until = None;
        }
        s.last = now;
        if let Some(wait) = s.locked(now) {
            return Err(wait);
        }
        while s
            .recent
            .front()
            .is_some_and(|t| now.duration_since(*t) >= WINDOW)
        {
            s.recent.pop_front();
        }
        if s.recent.len() >= ATTEMPTS_PER_MINUTE {
            let oldest = s.recent.front().copied().unwrap_or(now);
            return Err(WINDOW.saturating_sub(now.duration_since(oldest)));
        }
        s.recent.push_back(now);
        Ok(())
    }

    /// A wrong attempt of `ip`: maybe locks the address. Returns `true` when the code has to be
    /// replaced now ([`WRONG_PER_CODE`] wrong attempts in total since the last replacement).
    pub fn wrong(&mut self, ip: IpAddr, now: Instant) -> bool {
        if let Some(s) = self.slots.get_mut(&key(ip)) {
            s.wrong = s.wrong.saturating_add(1);
            if s.wrong > FREE_WRONG {
                let factor = 1u32 << (s.wrong - FREE_WRONG - 1).min(16);
                s.locked_until = Some(now + FIRST_LOCK.saturating_mul(factor).min(MAX_LOCK));
            }
        }
        self.wrong_for_code += 1;
        if self.wrong_for_code >= WRONG_PER_CODE {
            self.wrong_for_code = 0;
            return true;
        }
        false
    }

    /// Successful pairing of `ip`: forget its wrong attempts; the code is replaced by the caller.
    pub fn success(&mut self, ip: IpAddr) {
        self.slots.remove(&key(ip));
        self.wrong_for_code = 0;
    }

    /// The code was replaced for another reason (new code requested).
    pub fn code_replaced(&mut self) {
        self.wrong_for_code = 0;
    }

    fn prune(&mut self, now: Instant) {
        self.slots.retain(|_, s| {
            s.locked(now).is_some()
                || s.recent
                    .back()
                    .is_some_and(|t| now.duration_since(*t) < WINDOW)
        });
    }

    #[cfg(test)]
    fn tracked(&self) -> usize {
        self.slots.len()
    }
}

// ------------------------------------------------------------------ Sign-in throttling

/// Sign-in attempts of one source address within a minute, over all sign-in names. Generous: a
/// proxy, NAT or terminal server puts a whole office behind one address, and they all sign in
/// in the morning. It still stops one address from spraying passwords over many names.
pub const LOGIN_ATTEMPTS_PER_ADDRESS: usize = 60;
/// Sign-in attempts of one sign-in name from one address within a minute.
pub const LOGIN_ATTEMPTS_PER_NAME: usize = ATTEMPTS_PER_MINUTE;
/// Addresses and (address, name) pairs tracked at most (bounded memory).
pub const LOGIN_MAX_ADDRESSES: usize = 4096;
pub const LOGIN_MAX_PAIRS: usize = 16384;
/// Sign-in names are cut to this many characters before they become a key: the name comes
/// from the request and must not let one entry grow.
const LOGIN_KEY_CHARS: usize = 128;

/// Rate limit and lockout for browser sign-ins (ADR 0079).
///
/// Unlike [`Throttle`], which guards the one pairing code of a node and is keyed by address
/// only, sign-ins are counted per (address, sign-in name): many people behind one proxy do not
/// share five attempts a minute, and one person's typos lock out only that person at that
/// address. Per address there is only a generous rate ([`LOGIN_ATTEMPTS_PER_ADDRESS`]) against
/// trying many names from one machine. Wrong attempts lock the pair like [`Throttle`] locks an
/// address: free [`FREE_WRONG`], then 30 s doubling up to an hour.
#[derive(Debug, Default)]
pub struct LoginThrottle {
    addresses: HashMap<IpAddr, VecDeque<Instant>>,
    pairs: HashMap<(IpAddr, String), Slot>,
}

fn login_key(ip: IpAddr, login: &str) -> (IpAddr, String) {
    let name: String = crate::browser::normalize_login(login)
        .chars()
        .take(LOGIN_KEY_CHARS)
        .collect();
    (key(ip), name)
}

/// Drops timestamps older than the window; returns the wait when `max` are left.
fn window_full(recent: &mut VecDeque<Instant>, max: usize, now: Instant) -> Option<Duration> {
    while recent
        .front()
        .is_some_and(|t| now.duration_since(*t) >= WINDOW)
    {
        recent.pop_front();
    }
    (recent.len() >= max).then(|| {
        let oldest = recent.front().copied().unwrap_or(now);
        WINDOW.saturating_sub(now.duration_since(oldest))
    })
}

impl LoginThrottle {
    /// Is this name locked out at this address right now? Then: how long still.
    pub fn locked(&self, ip: IpAddr, login: &str, now: Instant) -> Option<Duration> {
        self.pairs
            .get(&login_key(ip, login))
            .and_then(|s| s.locked(now))
    }

    /// Records a sign-in attempt. `Err(wait)`: refused (lockout of the pair, rate of the pair or
    /// of the address, or full tables), retry after `wait`. A refused attempt is not counted.
    pub fn attempt(&mut self, ip: IpAddr, login: &str, now: Instant) -> Result<(), Duration> {
        let pk = login_key(ip, login);
        let ak = pk.0;
        // The lockout first: a locked pair must not use up the address's rate.
        if let Some(s) = self.pairs.get_mut(&pk) {
            if s.locked_until.is_none() && now.duration_since(s.last) >= FORGET {
                s.wrong = 0;
            }
            if let Some(wait) = s.locked(now) {
                s.last = now;
                return Err(wait);
            }
            if let Some(wait) = window_full(&mut s.recent, LOGIN_ATTEMPTS_PER_NAME, now) {
                return Err(wait);
            }
        }
        if !self.addresses.contains_key(&ak) && self.addresses.len() >= LOGIN_MAX_ADDRESSES {
            self.addresses
                .retain(|_, r| r.back().is_some_and(|t| now.duration_since(*t) < WINDOW));
            if self.addresses.len() >= LOGIN_MAX_ADDRESSES {
                // Every tracked address tried within the last minute: refuse new ones rather
                // than forget a rate.
                return Err(WINDOW);
            }
        }
        if !self.pairs.contains_key(&pk) && self.pairs.len() >= LOGIN_MAX_PAIRS {
            self.prune_pairs(now);
            if self.pairs.len() >= LOGIN_MAX_PAIRS {
                return Err(WINDOW);
            }
        }
        let recent = self.addresses.entry(ak).or_default();
        if let Some(wait) = window_full(recent, LOGIN_ATTEMPTS_PER_ADDRESS, now) {
            return Err(wait);
        }
        recent.push_back(now);
        let s = self.pairs.entry(pk).or_insert_with(|| Slot {
            recent: VecDeque::new(),
            wrong: 0,
            locked_until: None,
            last: now,
        });
        s.last = now;
        s.recent.push_back(now);
        Ok(())
    }

    /// A wrong password for `login` from `ip`: maybe locks this pair (not the address, not the
    /// name elsewhere).
    pub fn wrong(&mut self, ip: IpAddr, login: &str, now: Instant) {
        if let Some(s) = self.pairs.get_mut(&login_key(ip, login)) {
            s.wrong = s.wrong.saturating_add(1);
            s.last = now;
            if s.wrong > FREE_WRONG {
                let factor = 1u32 << (s.wrong - FREE_WRONG - 1).min(16);
                s.locked_until = Some(now + FIRST_LOCK.saturating_mul(factor).min(MAX_LOCK));
            }
        }
    }

    /// Successful sign-in: forget the wrong attempts of this pair.
    pub fn success(&mut self, ip: IpAddr, login: &str) {
        self.pairs.remove(&login_key(ip, login));
    }

    /// Keeps locked pairs, pairs active within the window and pairs with wrong attempts younger
    /// than [`FORGET`]; when that is still everything, the idle unlocked pair seen longest ago
    /// gives way (its few wrong attempts are forgotten) — a flood of names must not refuse
    /// everyone's sign-in while lockouts stay intact.
    fn prune_pairs(&mut self, now: Instant) {
        self.pairs.retain(|_, s| {
            s.locked(now).is_some()
                || (s.wrong > 0 && now.duration_since(s.last) < FORGET)
                || s.recent
                    .back()
                    .is_some_and(|t| now.duration_since(*t) < WINDOW)
        });
        if self.pairs.len() < LOGIN_MAX_PAIRS {
            return;
        }
        let victim = self
            .pairs
            .iter()
            .filter(|(_, s)| {
                s.locked(now).is_none()
                    && s.recent
                        .back()
                        .is_none_or(|t| now.duration_since(*t) >= WINDOW)
            })
            .min_by_key(|(_, s)| s.last)
            .map(|(k, _)| k.clone());
        if let Some(k) = victim {
            self.pairs.remove(&k);
        }
    }

    #[cfg(test)]
    fn tracked(&self) -> (usize, usize) {
        (self.addresses.len(), self.pairs.len())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod login_throttle_tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn ip(n: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(10, 0, 0, n))
    }

    #[test]
    fn codes_are_recognised() {
        for _ in 0..20 {
            assert!(looks_like_code(&new_code()));
        }
        assert!(looks_like_code("K7QX-3MNA-PZ2R"));
        assert!(!looks_like_code("K7QX3MNAPZ2R"));
        assert!(!looks_like_code("K7QX-3MNA-PZ2"));
        assert!(!looks_like_code("K7QX-3MNA-PZ20"));
        assert!(!looks_like_code("k7qx-3mna-pz2r"));
        assert!(!looks_like_code(""));
    }

    #[test]
    fn two_logins_from_one_address_do_not_lock_each_other() {
        let mut t = LoginThrottle::default();
        let now = Instant::now();
        // Alice types her password wrong until she is locked out.
        while t.attempt(ip(1), "alice", now).is_ok() {
            t.wrong(ip(1), "alice", now);
        }
        assert!(t.locked(ip(1), "alice", now).is_some());
        // Bob behind the same proxy signs in, also several times.
        for _ in 0..LOGIN_ATTEMPTS_PER_NAME {
            t.attempt(ip(1), "bob", now).unwrap();
        }
        // A wrong password of Bob does not touch Alice's state and vice versa.
        t.wrong(ip(1), "bob", now);
        assert!(t.locked(ip(1), "bob", now).is_none());
        // The name is compared like the directory compares it.
        assert!(t.locked(ip(1), r"EXAMPLE\Alice", now).is_some());
        assert!(t.locked(ip(1), " alice@example.org", now).is_some());
        // Alice from another address is not locked either.
        assert!(t.attempt(ip(2), "alice", now).is_ok());
        // Lockout grows like the pairing lockout and ends.
        assert_eq!(t.locked(ip(1), "alice", now), Some(FIRST_LOCK));
        assert!(t.attempt(ip(1), "alice", now + FIRST_LOCK + WINDOW).is_ok());
        t.success(ip(1), "alice");
        assert!(
            t.locked(ip(1), "alice", now + FIRST_LOCK + WINDOW)
                .is_none()
        );
    }

    #[test]
    fn many_people_behind_one_address_sign_in() {
        let mut t = LoginThrottle::default();
        let now = Instant::now();
        for i in 0..LOGIN_ATTEMPTS_PER_ADDRESS {
            t.attempt(ip(1), &format!("user{i}"), now).unwrap();
            t.success(ip(1), &format!("user{i}"));
        }
        // The per-address cap holds: the 61st name within the minute waits ...
        let wait = t.attempt(ip(1), "late", now).unwrap_err();
        assert!(wait > Duration::ZERO && wait <= WINDOW);
        // ... other addresses do not ...
        assert!(t.attempt(ip(2), "late", now).is_ok());
        // ... and a minute later it goes on.
        assert!(t.attempt(ip(1), "late", now + WINDOW).is_ok());
    }

    #[test]
    fn locked_pair_does_not_use_up_the_address() {
        let mut t = LoginThrottle::default();
        let now = Instant::now();
        while t.attempt(ip(1), "alice", now).is_ok() {
            t.wrong(ip(1), "alice", now);
        }
        for _ in 0..1000 {
            assert!(t.attempt(ip(1), "alice", now).is_err());
        }
        assert!(t.attempt(ip(1), "bob", now).is_ok());
    }

    #[test]
    fn tables_stay_bounded() {
        let mut t = LoginThrottle::default();
        let now = Instant::now();
        // Many addresses, one attempt each.
        for i in 0..(LOGIN_MAX_ADDRESSES as u32 + 100) {
            let a = IpAddr::V4(Ipv4Addr::from(0x0a00_0000 + i));
            let _ = t.attempt(a, "x", now);
        }
        let (addrs, pairs) = t.tracked();
        assert!(addrs <= LOGIN_MAX_ADDRESSES && pairs <= LOGIN_MAX_PAIRS);
        // A minute later the idle addresses make room.
        let fresh = IpAddr::V4(Ipv4Addr::new(192, 168, 0, 1));
        assert!(t.attempt(fresh, "x", now + WINDOW).is_ok());
        assert!(t.tracked().0 <= LOGIN_MAX_ADDRESSES);

        // Many names: pairs stay bounded, and an old idle pair gives way to a new one.
        let mut t = LoginThrottle::default();
        for n in 0..(LOGIN_MAX_PAIRS as u32 + 50) {
            // 50 names per address keeps every address below its rate; time moves on so the
            // first pairs are idle (but not locked) when the table is full.
            let a = IpAddr::V4(Ipv4Addr::from(0x0a00_0000 + n / 50));
            let at = now + Duration::from_millis(10 * u64::from(n));
            let name = format!("n{n}");
            assert!(t.attempt(a, &name, at).is_ok(), "attempt {n} refused");
            t.wrong(a, &name, at);
        }
        assert!(t.tracked().1 <= LOGIN_MAX_PAIRS);
        // A locked pair is never the one that gives way.
        let mut t2 = LoginThrottle::default();
        while t2.attempt(ip(1), "alice", now).is_ok() {
            t2.wrong(ip(1), "alice", now);
        }
        for i in 0..LOGIN_MAX_PAIRS as u32 {
            let a = IpAddr::V4(Ipv4Addr::from(0x0b00_0000 + i / 50));
            let _ = t2.attempt(a, &format!("n{i}"), now + Duration::from_secs(1));
        }
        assert!(
            t2.locked(ip(1), "alice", now + Duration::from_secs(1))
                .is_some()
        );
        assert!(t2.tracked().1 <= LOGIN_MAX_PAIRS);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod throttle_tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    fn ip(n: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(10, 0, 0, n))
    }

    #[test]
    fn attempts_per_minute_are_limited_per_address() {
        let mut t = Throttle::default();
        let now = Instant::now();
        for _ in 0..ATTEMPTS_PER_MINUTE {
            assert!(t.attempt(ip(1), now).is_ok());
        }
        let wait = t.attempt(ip(1), now).unwrap_err();
        assert!(wait > Duration::ZERO && wait <= WINDOW);
        // Other addresses are not affected.
        assert!(t.attempt(ip(2), now).is_ok());
        // After a minute again.
        assert!(t.attempt(ip(1), now + WINDOW).is_ok());
    }

    #[test]
    fn wrong_attempts_lock_with_growing_backoff() {
        let mut t = Throttle::default();
        let now = Instant::now();
        for _ in 0..FREE_WRONG {
            t.attempt(ip(1), now).unwrap();
            assert!(!t.wrong(ip(1), now));
        }
        assert!(t.locked(ip(1), now).is_none());
        t.attempt(ip(1), now).unwrap();
        t.wrong(ip(1), now);
        assert_eq!(t.locked(ip(1), now), Some(FIRST_LOCK));
        assert!(t.attempt(ip(1), now).is_err());
        let later = now + FIRST_LOCK;
        t.attempt(ip(1), later).unwrap();
        t.wrong(ip(1), later);
        assert_eq!(t.locked(ip(1), later), Some(FIRST_LOCK * 2));
        // A success forgets the address.
        t.success(ip(1));
        assert!(t.locked(ip(1), later).is_none());
    }

    #[test]
    fn wrong_attempts_are_forgotten_after_a_quiet_hour_past_the_lockout() {
        let mut t = Throttle::default();
        let now = Instant::now();
        for _ in 0..=FREE_WRONG {
            t.attempt(ip(1), now).unwrap();
            t.wrong(ip(1), now);
        }
        assert_eq!(t.locked(ip(1), now), Some(FIRST_LOCK));
        // Right after the lockout the backoff still counts.
        let after_lock = now + FIRST_LOCK;
        t.attempt(ip(1), after_lock).unwrap();
        t.wrong(ip(1), after_lock);
        assert_eq!(t.locked(ip(1), after_lock), Some(FIRST_LOCK * 2));
        // A quiet hour after the end of that lockout: free attempts again.
        let quiet = after_lock + FIRST_LOCK * 2 + FORGET;
        t.attempt(ip(1), quiet).unwrap();
        assert!(!t.wrong(ip(1), quiet));
        assert!(t.locked(ip(1), quiet).is_none());
    }

    #[test]
    fn code_is_replaced_only_after_many_wrong_attempts() {
        let mut t = Throttle::default();
        let now = Instant::now();
        let mut replaced = 0;
        for i in 0..WRONG_PER_CODE {
            let a = ip(i as u8);
            t.attempt(a, now).unwrap();
            if t.wrong(a, now) {
                replaced += 1;
            }
        }
        assert_eq!(replaced, 1);
        // One address alone cannot reach the limit quickly: it is locked after FREE_WRONG + 1.
        let mut t = Throttle::default();
        let mut wrong = 0;
        while t.attempt(ip(9), now).is_ok() {
            wrong += 1;
            assert!(!t.wrong(ip(9), now));
        }
        assert_eq!(wrong, FREE_WRONG + 1);
    }

    #[test]
    fn ipv6_is_grouped_per_64_and_memory_is_bounded() {
        let mut t = Throttle::default();
        let now = Instant::now();
        let a = IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 1, 2, 0, 0, 0, 1));
        let b = IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 1, 2, 9, 9, 9, 9));
        for _ in 0..ATTEMPTS_PER_MINUTE {
            t.attempt(a, now).unwrap();
        }
        assert!(t.attempt(b, now).is_err());
        let mapped = IpAddr::V6(Ipv4Addr::new(10, 0, 0, 1).to_ipv6_mapped());
        t.attempt(mapped, now).unwrap();
        assert!(t.attempt(ip(1), now).is_ok());

        let mut t = Throttle::default();
        for i in 0..MAX_TRACKED as u32 {
            let a = IpAddr::V4(Ipv4Addr::from(0x0a00_0000 + i));
            t.attempt(a, now).unwrap();
        }
        assert_eq!(t.tracked(), MAX_TRACKED);
        // All busy within the minute: a new address is refused, nothing grows.
        assert!(t.attempt(ip(200), now).is_ok()); // 10.0.0.200 is tracked already
        let fresh = IpAddr::V4(Ipv4Addr::new(192, 168, 0, 1));
        assert!(t.attempt(fresh, now).is_err());
        // A minute later the idle entries are pruned.
        assert!(t.attempt(fresh, now + WINDOW).is_ok());
        assert!(t.tracked() <= MAX_TRACKED);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_has_the_expected_shape() {
        let c = new_code();
        assert_eq!(c.len(), CODE_LEN + 2);
        assert_eq!(normalize(&c).len(), CODE_LEN);
        assert!(normalize(&c).bytes().all(|b| ALPHABET.contains(&b)));
        assert_ne!(new_code(), new_code());
        assert_eq!(normalize(" k7qx-3mna pz2r "), "K7QX3MNAPZ2R");
    }

    #[test]
    fn proofs_bind_code_role_and_fingerprints() {
        let n = Fingerprint([1; 32]);
        let o = Fingerprint([2; 32]);
        let p = proof("ABCD-EFGH-JKLM", "node", &n, &o, "a", "b");
        assert!(verify("abcdefghjklm", "node", &n, &o, "a", "b", &p));
        assert!(!verify("ABCD-EFGH-JKLN", "node", &n, &o, "a", "b", &p));
        assert!(!verify(
            "ABCD-EFGH-JKLM",
            "orchestrator",
            &n,
            &o,
            "a",
            "b",
            &p
        ));
        // Someone in between: the orchestrator sees a different certificate than the node.
        assert!(!verify(
            "ABCD-EFGH-JKLM",
            "node",
            &Fingerprint([3; 32]),
            &o,
            "a",
            "b",
            &p
        ));
        assert!(!verify("ABCD-EFGH-JKLM", "node", &n, &o, "a", "c", &p));
        assert!(!verify("ABCD-EFGH-JKLM", "node", &n, &o, "a", "b", "zz"));
    }
}
