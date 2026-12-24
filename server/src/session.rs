//! Logins: cookies only this server can read, and a brake on guessing.

use std::collections::HashMap;
use std::fs::Permissions;
use std::net::IpAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Mutex;

use anyhow::{Context, Result, bail};
use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, Nonce, UnboundKey};

use crate::http::Status;
use crate::{time, util};

/// Wrong passwords per address before it has to wait, and for how long.
const TRIES: u32 = 5;
const PAUSE: i64 = 600;

pub struct Keeper {
    key: LessSafeKey,
    tries: Mutex<HashMap<IpAddr, (u32, i64)>>,
}

impl Keeper {
    /// The key lives in `dir` and is made on first use.
    pub fn load(dir: &Path) -> Result<Keeper> {
        let path = dir.join("session.key");
        let mut key = std::fs::read(&path).unwrap_or_default();
        if key.len() != 32 {
            key = util::random::<32>().to_vec();
            std::fs::write(&path, &key).with_context(|| format!("cannot write {}", path.display()))?;
            std::fs::set_permissions(&path, Permissions::from_mode(0o600))?;
        }
        let key = UnboundKey::new(&CHACHA20_POLY1305, &key).ok().context("bad key")?;
        Ok(Keeper { key: LessSafeKey::new(key), tries: Mutex::default() })
    }

    /// Hides `what` in a cookie value that is good for `days`.
    pub fn seal(&self, what: &str, days: i64) -> String {
        let until = time::now() + days * 86_400;
        let mut text = format!("{until}:{what}").into_bytes();
        let nonce = util::random::<12>();
        let sealed =
            self.key.seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut text);
        sealed.expect("sealing cannot fail");
        util::b64url(&[&nonce[..], &text].concat())
    }

    /// What `seal` hid, unless it is too old or not ours.
    pub fn open(&self, cookie: &str) -> Option<String> {
        let mut data = util::unb64(cookie)?;
        let nonce = data.get(..12)?.try_into().ok()?;
        let nonce = Nonce::assume_unique_for_key(nonce);
        let text = self.key.open_in_place(nonce, Aad::empty(), &mut data[12..]).ok()?;
        let (until, what) = std::str::from_utf8(text).ok()?.split_once(':')?;
        (until.parse::<i64>().ok()? > time::now()).then(|| what.to_string())
    }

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
    fn cookies_and_brakes() {
        let dir = std::env::temp_dir().join(format!("b-reader-{}", util::token(8)));
        std::fs::create_dir(&dir).unwrap();
        let keeper = Keeper::load(&dir).unwrap();
        let cookie = keeper.seal("jane:ü", 1);
        assert_eq!(Keeper::load(&dir).unwrap().open(&cookie).unwrap(), "jane:ü");
        assert_eq!(keeper.open(&keeper.seal("old", -1)), None);
        let mut other = cookie.clone();
        other.replace_range(20..21, if &cookie[20..21] == "A" { "B" } else { "A" });
        assert_eq!(keeper.open(&other), None);
        assert_eq!(keeper.open("x"), None);
        let (a, b) = ("2001:db8::1".parse().unwrap(), "2001:db8::2".parse().unwrap());
        (0..5).for_each(|_| keeper.refused(a));
        assert!(keeper.may_try(b).is_err());
        assert!(keeper.may_try("192.0.2.1".parse().unwrap()).is_ok());
        keeper.welcome(b);
        assert!(keeper.may_try(a).is_ok());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
