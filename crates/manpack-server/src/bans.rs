//! Who may not come in, kept in `manpack-bans.toml` next to the settings.

use crate::Error;
use manpack_proto::BanInfo;
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv6Addr};
use std::path::PathBuf;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ban {
    uid: String,
    name: String,
    /// Also banned, because a new identity is quickly made
    #[serde(default, skip_serializing_if = "Option::is_none")]
    address: Option<IpAddr>,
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

    pub fn contains(&self, uid: &str, address: IpAddr) -> bool {
        let address = household(address);
        self.file.bans.iter().any(|b| b.uid == uid || b.address.is_some_and(|a| household(a) == address))
    }

    pub fn add(&mut self, uid: String, name: String, address: Option<IpAddr>) {
        self.file.bans.retain(|b| b.uid != uid);
        self.file.bans.push(Ban { uid, name, address: address.map(household) });
        self.save();
    }

    pub fn remove(&mut self, uid: &str) {
        self.file.bans.retain(|b| b.uid != uid);
        self.save();
    }

    /// Newest first, without addresses: those are nobody's business.
    pub fn list(&self) -> Vec<BanInfo> {
        self.file.bans.iter().rev().map(|b| BanInfo { uid: b.uid.clone(), name: b.name.clone() }).collect()
    }

    fn save(&self) {
        let Some(path) = &self.path else { return };
        let temporary = path.with_extension("tmp");
        let result = toml::to_string_pretty(&self.file)
            .map_err(std::io::Error::other)
            .and_then(|text| std::fs::write(&temporary, text))
            .and_then(|()| std::fs::rename(&temporary, path));
        if let Err(e) = result {
            eprintln!("Could not save {}: {e}. The change is lost when the server stops.", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bans_cover_identity_and_household_and_survive_a_restart() {
        let path = std::env::temp_dir().join(format!("manpack-bans-{}.toml", std::process::id()));
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let mut bans = Bans::load(Some(path.clone())).unwrap();
        bans.add("a".into(), "Ann \"x\"".into(), Some(ip("::ffff:10.0.0.1")));
        bans.add("b".into(), "Bob".into(), None);
        bans.add("c".into(), "Cat".into(), Some(ip("2001:db8:1:2:3:4:5:6")));
        let mut bans = Bans::load(Some(path.clone())).unwrap();
        assert!(bans.contains("a", ip("10.9.9.9")) && bans.contains("new", ip("10.0.0.1")));
        assert!(bans.contains("b", ip("10.0.0.2")) && !bans.contains("new", ip("10.0.0.2")));
        assert!(bans.contains("new", ip("2001:db8:1:2::9")) && !bans.contains("new", ip("2001:db8:1:3::9")));
        assert_eq!(bans.list()[0].name, "Cat");
        bans.remove("a");
        assert!(!Bans::load(Some(path.clone())).unwrap().contains("a", ip("10.0.0.1")));
        std::fs::remove_file(path).unwrap();
    }
}
