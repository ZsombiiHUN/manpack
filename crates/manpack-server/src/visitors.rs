// SPDX-License-Identifier: MPL-2.0
//! Keeps one internet connection from using up what is there for everybody.

use crate::bans::household;
use crate::limit::Bucket;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// Logins in progress from one address at the same time
const LOGINS: usize = 8;
/// Addresses remembered before the idle ones are dropped
const REMEMBERED: usize = 1024;

struct Household {
    waiting: usize,
    logins: Bucket,
    wrong_passwords: Bucket,
}

impl Default for Household {
    fn default() -> Self {
        // Every login makes work for all who are there; everybody at one address may still come at once
        Self { waiting: 0, logins: Bucket::new(1.0, 40.0), wrong_passwords: Bucket::new(0.1, 10.0) }
    }
}

/// Knows who tried what, by address.
#[derive(Clone)]
pub struct Visitors {
    /// Off where a proxy or tunnel gives everybody the same address
    active: bool,
    households: Arc<Mutex<HashMap<IpAddr, Household>>>,
}

/// A login in progress
pub struct Login {
    visitors: Visitors,
    address: IpAddr,
}

impl Drop for Login {
    fn drop(&mut self) {
        self.visitors.with(self.address, |h| h.waiting = h.waiting.saturating_sub(1));
    }
}

impl Visitors {
    pub fn new(active: bool) -> Self {
        Self { active, households: Arc::default() }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<IpAddr, Household>> {
        self.households.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn with<T>(&self, address: IpAddr, act: impl FnOnce(&mut Household) -> T) -> T {
        let mut households = self.lock();
        if households.len() >= REMEMBERED {
            households.retain(|_, h| h.waiting > 0 || !h.logins.is_full() || !h.wrong_passwords.is_full());
        }
        act(households.entry(household(address)).or_default())
    }

    /// None if there are too many from this address.
    pub fn login(&self, address: IpAddr) -> Option<Login> {
        let fine = self.with(address, |h| {
            let fine = !self.active || (h.waiting < LOGINS && h.logins.take(1.0));
            h.waiting += usize::from(fine);
            fine
        });
        fine.then(|| Login { visitors: self.clone(), address })
    }

    pub fn may_try_password(&self, address: IpAddr) -> bool {
        !self.active || self.with(address, |h| h.wrong_passwords.has(1.0))
    }

    pub fn wrong_password(&self, address: IpAddr) {
        self.with(address, |h| h.wrong_passwords.take(1.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_household_does_not_disturb_another() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let visitors = Visitors::new(true);
        let mut held: Vec<_> = std::iter::from_fn(|| visitors.login(ip("2001:db8::1"))).collect();
        assert_eq!(held.len(), LOGINS);
        assert!(visitors.login(ip("2001:db8::2")).is_none() && visitors.login(ip("2001:db8:0:1::1")).is_some());
        held.pop();
        assert!(visitors.login(ip("2001:db8::2")).is_some());
        for _ in 0..10 {
            assert!(visitors.may_try_password(ip("10.0.0.1")));
            visitors.wrong_password(ip("10.0.0.1"));
        }
        assert!(!visitors.may_try_password(ip("10.0.0.1")) && visitors.may_try_password(ip("10.0.0.2")));
        assert!(Visitors { active: false, ..visitors }.may_try_password(ip("10.0.0.1")));
    }

    #[test]
    fn idle_addresses_are_forgotten() {
        let visitors = Visitors::new(true);
        for n in 0..3 * u32::try_from(REMEMBERED).unwrap() {
            visitors.may_try_password(std::net::Ipv4Addr::from_bits(n).into());
        }
        assert!(visitors.lock().len() <= REMEMBERED);
    }
}
