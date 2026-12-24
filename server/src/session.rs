//! A brake on guessing passwords.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;

use anyhow::{Result, bail};

use crate::http::Status;
use crate::time;

/// Wrong passwords per address before it has to wait, and for how long.
const TRIES: u32 = 5;
const PAUSE: i64 = 600;

#[derive(Default)]
pub struct Keeper {
    tries: Mutex<HashMap<IpAddr, (u32, i64)>>,
}

impl Keeper {
    /// Ask before checking a password: 429 for whoever guessed too often.
    pub fn may_try(&self, from: IpAddr) -> Result<()> {
        let tries = self.tries.lock().unwrap();
        match tries.get(&network(from)) {
            Some((n, until)) if *n >= TRIES && *until > time::now() => bail!(Status(429)),
            _ => Ok(()),
        }
    }

    /// Counts a wrong password. The guard bans addresses it reads about here.
    pub fn refused(&self, from: IpAddr) {
        eprintln!("<5>login refused from {from}");
        let mut tries = self.tries.lock().unwrap();
        let now = time::now();
        tries.retain(|_, t| t.1 > now);
        let entry = tries.entry(network(from)).or_default();
        *entry = (entry.0 + 1, now + PAUSE);
    }

    pub fn welcome(&self, from: IpAddr) {
        self.tries.lock().unwrap().remove(&network(from));
    }
}

/// One customer has at least 2^64 IPv6 addresses.
fn network(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(ip) => IpAddr::V6((u128::from(ip) >> 64 << 64).into()),
        ip => ip,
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
    }
}
