//! A brake on guessing passwords.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Mutex, MutexGuard, PoisonError};

use anyhow::{Result, bail};

use crate::http::Status;
use crate::time;

/// Wrong passwords per address, and per neighbourhood of IPv6 addresses, before
/// they have to wait, and for how long.
const TRIES: [u32; 2] = [5, 50];
const PAUSE: i64 = 600;
/// Addresses and neighbourhoods remembered at once.
const CROWD: usize = 100_000;

#[derive(Default)]
pub struct Keeper {
    tries: Mutex<HashMap<(IpAddr, usize), (u32, i64)>>,
    turn: Mutex<()>,
}

impl Keeper {
    /// Ask before checking a password: 429 for whoever guessed too often. Hold
    /// what it gives until the outcome is told: one password is checked at a
    /// time, or many guesses at once would all go before the first counts.
    pub fn may_try(&self, from: IpAddr) -> Result<MutexGuard<'_, ()>> {
        let turn = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
        let tries = self.tries.lock().unwrap();
        for (key, most) in networks(from).into_iter().zip(TRIES) {
            if tries.get(&key).is_some_and(|(n, until)| *n >= most && *until > time::now()) {
                bail!(Status(429));
            }
        }
        Ok(turn)
    }

    /// Counts a wrong password. The guard bans addresses it reads about here.
    pub fn refused(&self, from: IpAddr) {
        eprintln!("<5>login refused from {from}");
        let mut tries = self.tries.lock().unwrap();
        let now = time::now();
        tries.retain(|_, t| t.1 > now);
        for (key, _) in networks(from).into_iter().zip(TRIES) {
            if tries.len() >= CROWD && !tries.contains_key(&key) {
                // Those who have to wait go on waiting, if anybody else can go.
                let over = |n: u32| n >= TRIES[0];
                let first = tries.iter().min_by_key(|t| (over(t.1.0), t.1.1)).map(|t| *t.0);
                first.map(|key| tries.remove(&key));
            }
            // From the first wrong one on, or somebody's few typing errors a
            // day add up in a neighbourhood that is never quiet.
            tries.entry(key).or_insert((0, now + PAUSE)).0 += 1;
        }
    }

    pub fn welcome(&self, from: IpAddr) {
        self.tries.lock().unwrap().remove(&networks(from)[0]);
    }
}

/// One customer has at least 2^64 IPv6 addresses, and some have 2^80.
fn networks(ip: IpAddr) -> [(IpAddr, usize); 2] {
    match ip.to_canonical() {
        IpAddr::V6(ip) => [64, 80].map(|n| (IpAddr::V6((u128::from(ip) >> n << n).into()), n)),
        ip => [(ip, 0), (ip, 1)],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brakes() {
        let keeper = Keeper::default();
        let (a, b) = ("2001:db8::1".parse().unwrap(), "2001:db8::2".parse().unwrap());
        (0..5).for_each(|_| keeper.refused(a));
        assert!(keeper.may_try(b).is_err());
        assert!(keeper.may_try("192.0.2.1".parse().unwrap()).is_ok());
        keeper.welcome(b);
        assert!(keeper.may_try(a).is_ok());
        for n in 0..45 {
            keeper.refused(format!("2001:db8:0:{n:x}::1").parse().unwrap());
        }
        assert!(keeper.may_try("2001:db8:0:ffff::1".parse().unwrap()).is_err());
        assert!(keeper.may_try("2001:db8:1::1".parse().unwrap()).is_ok());
        // What went wrong counts for ten minutes, however much follows.
        keeper.tries.lock().unwrap().values_mut().for_each(|t| t.1 = 0);
        keeper.refused(a);
        assert!(keeper.tries.lock().unwrap().values().all(|t| t.0 == 1));
    }
}
