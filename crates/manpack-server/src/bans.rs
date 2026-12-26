// SPDX-License-Identifier: MPL-2.0
//! Who may not come in, kept in `manpack-bans.toml` next to the settings.

use crate::Error;
use crate::output::log;
use manpack_proto::{BanInfo, unix_time};
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv6Addr};
use std::path::PathBuf;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ban {
    pub uid: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub by: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
    /// Seconds since 1970; None for good
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<u64>,
    /// Also banned, because a new identity is quickly made
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<IpAddr>,
}

impl Ban {
    fn is_over(&self) -> bool {
        self.until.is_some_and(|until| until <= unix_time())
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default, rename = "ban")]
    bans: Vec<Ban>,
}

#[derive(Default)]
pub struct Bans {
    path: Option<PathBuf>,
    file: File,
}

/// What stands for one connection to the internet: an IPv4 address, or the network part of an IPv6 address.
pub fn household(address: IpAddr) -> IpAddr {
    match address.to_canonical() {
        IpAddr::V6(v6) => Ipv6Addr::from_bits(v6.to_bits() >> 64 << 64).into(),
        v4 @ IpAddr::V4(_) => v4,
    }
}

impl Bans {
    /// Without a path, bans last until the server stops.
    pub fn load(path: Option<PathBuf>) -> Result<Self, Error> {
        let file = match &path {
            Some(p) if p.exists() => {
                toml::from_str(&std::fs::read_to_string(p)?).map_err(|e| format!("{}: {e}", p.display()))?
            }
            _ => File::default(),
        };
        Ok(Self { path, file })
    }

    pub fn find(&self, uid: &str, address: IpAddr) -> Option<&Ban> {
        let address = household(address);
        let meant = |b: &&Ban| b.uid == uid || b.address.is_some_and(|a| household(a) == address);
        // The one that lasts longest
        let bans = self.file.bans.iter().filter(|b| !b.is_over()).filter(meant);
        bans.max_by_key(|b| b.until.unwrap_or(u64::MAX))
    }

    pub fn add(&mut self, mut ban: Ban) {
        ban.address = ban.address.map(household);
        self.file.bans.retain(|b| b.uid != ban.uid && !b.is_over());
        self.file.bans.push(ban);
        self.save();
    }

    pub fn remove(&mut self, uid: &str) {
        self.file.bans.retain(|b| b.uid != uid);
        self.save();
    }

    /// Newest first, without addresses: those are nobody's business.
    pub fn list(&self) -> Vec<BanInfo> {
        let info = |b: &Ban| BanInfo {
            uid: b.uid.clone(),
            name: b.name.clone(),
            by: b.by.clone(),
            reason: b.reason.clone(),
            until: b.until,
        };
        self.file.bans.iter().rev().filter(|b| !b.is_over()).map(info).collect()
    }

    fn save(&self) {
        let Some(path) = &self.path else { return };
        let temporary = path.with_extension("tmp");
        let result = toml::to_string_pretty(&self.file)
            .map_err(std::io::Error::other)
            .and_then(|text| std::fs::write(&temporary, text))
            .and_then(|()| std::fs::rename(&temporary, path));
        if let Err(e) = result {
            log(format!("Could not save {}: {e}. The change is lost when the server stops.", path.display()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Bans {
        fn has(&self, uid: &str, address: IpAddr) -> bool {
            self.find(uid, address).is_some()
        }
    }

    #[test]
    fn bans_cover_identity_and_household_and_survive_a_restart() {
        let path = std::env::temp_dir().join(format!("manpack-bans-{}.toml", std::process::id()));
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let ban = |uid: &str, name: &str, address: Option<&str>, until| Ban {
            uid: uid.into(),
            name: name.into(),
            by: "Boss".into(),
            reason: String::new(),
            until,
            address: address.map(ip),
        };
        let mut bans = Bans::load(Some(path.clone())).unwrap();
        bans.add(ban("a", "Ann \"x\"", Some("::ffff:10.0.0.1"), None));
        bans.add(ban("b", "Bob", None, Some(unix_time() + 1000)));
        bans.add(ban("c", "Cat", Some("2001:db8:1:2:3:4:5:6"), None));
        bans.add(ban("d", "Dan", Some("10.0.0.7"), Some(unix_time())));
        let mut bans = Bans::load(Some(path.clone())).unwrap();
        assert!(bans.has("a", ip("10.9.9.9")) && bans.has("new", ip("10.0.0.1")));
        assert!(bans.has("b", ip("10.0.0.2")) && !bans.has("new", ip("10.0.0.2")));
        assert!(bans.has("new", ip("2001:db8:1:2::9")) && !bans.has("new", ip("2001:db8:1:3::9")));
        assert!(!bans.has("d", ip("10.0.0.7")), "that ban is over");
        assert_eq!(bans.list()[0].name, "Cat");
        bans.remove("a");
        assert!(!Bans::load(Some(path.clone())).unwrap().has("a", ip("10.0.0.1")));
        std::fs::remove_file(path).unwrap();
    }
}
