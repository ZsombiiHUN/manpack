// SPDX-License-Identifier: MPL-2.0
//! Finds and downloads new versions in the background, and installs one when the user says so or at the next start.
//!
//! Velopack does the installing. It trusts whoever controls the download address, so on top of that the list of
//! files, which holds a checksum of every file, must carry a signature made with a key that is not on GitHub.

use manpack_core::proto::verify_update;
use manpack_core::{Shared, lock};
use std::path::Path;
use std::sync::mpsc::{RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;
use velopack::bundle::Manifest;
use velopack::download::download_url_as_string;
use velopack::sources::{FileSource, HttpSource, UpdateSource};
use velopack::{Error, UpdateCheck, UpdateManager, VelopackAsset, VelopackAssetFeed};

const ADDRESS: &str = "https://github.com/ZsombiiHUN/manpack/releases/latest/download";
/// Its secret half signs releases; see release.ps1
const PUBLIC_KEY: [u8; 32] = [
    49, 46, 233, 128, 133, 128, 58, 14, 168, 11, 68, 228, 158, 223, 215, 14, 160, 213, 196, 47, 179, 204, 196, 23, 98,
    135, 43, 69, 92, 193, 152, 238,
];
const APP: &str = "Manpack";
const EVERY: Duration = Duration::from_hours(6);

#[derive(Clone, Default)]
pub enum State {
    /// Not started by the installer's shortcut, for example built from source
    #[default]
    NotInstalled,
    Off,
    Checking,
    Newest,
    Downloading(String),
    Ready(Box<VelopackAsset>),
    Failed,
}

pub struct Updates {
    state: Arc<Mutex<State>>,
    check_now: Sender<()>,
}

/// Releases from a web address or, for trying a release out, a folder.
struct Signed {
    base: String,
}

impl Signed {
    fn is_web(&self) -> bool {
        self.base.starts_with("https://")
    }

    fn read(&self, name: &str) -> Result<String, Error> {
        if self.is_web() {
            download_url_as_string(&format!("{}/{name}", self.base), None)
        } else {
            Ok(std::fs::read_to_string(Path::new(&self.base).join(name))?)
        }
    }
}

fn check_list(list: &str, signature: &str, key: &[u8; 32]) -> Result<VelopackAssetFeed, Error> {
    if !verify_update(key, list.as_bytes(), signature.trim()) {
        return Err(Error::Other("the update is not signed by Manpack's developers".into()));
    }
    let list: VelopackAssetFeed = serde_json::from_str(list).map_err(|e| Error::Other(e.to_string()))?;
    // Velopack would fall back to a weaker checksum
    if list.Assets.iter().any(|a| a.PackageId != APP || a.SHA256.len() != 64) {
        return Err(Error::Other("the list of updates is damaged".into()));
    }
    Ok(list)
}

impl UpdateSource for Signed {
    fn get_release_feed(&self, channel: &str, _: &Manifest, _: &str) -> Result<VelopackAssetFeed, Error> {
        let name = format!("releases.{channel}.json");
        check_list(&self.read(&name)?, &self.read(&format!("{name}.sig"))?, &PUBLIC_KEY)
    }

    fn download_release_entry(
        &self,
        asset: &VelopackAsset,
        file: &Path,
        progress: Option<Sender<i16>>,
    ) -> Result<(), Error> {
        if self.is_web() {
            HttpSource::new(&self.base).download_release_entry(asset, file, progress)
        } else {
            FileSource::new(&self.base).download_release_entry(asset, file, progress)
        }
    }
}

/// Whether the installer put this copy here
pub fn installed() -> bool {
    manager().is_ok()
}

fn manager() -> Result<UpdateManager, Error> {
    let base = std::env::var("MANPACK_UPDATES").unwrap_or_else(|_| ADDRESS.into());
    UpdateManager::new(Signed { base }, None, None)
}

impl Updates {
    pub fn start(shared: Arc<Shared>) -> Self {
        let (check_now, asked) = mpsc::channel();
        let state = Arc::new(Mutex::new(State::default()));
        let updates = Self { state: state.clone(), check_now };
        let Ok(manager) = manager() else { return updates };
        *lock(&state) = State::Off;
        let _ = std::thread::Builder::new().name("updates".into()).spawn(move || {
            let set = |new: State| {
                *lock(&state) = new;
                shared.repaint();
            };
            let mut by_hand = false;
            loop {
                if by_hand || shared.with_settings(|s| s.automatic_updates) {
                    set(State::Checking);
                    set(fetch(&manager, |version| set(State::Downloading(version))).unwrap_or_else(|e| {
                        shared.log(format!("Could not look for updates: {e}"));
                        State::Failed
                    }));
                }
                if matches!(*lock(&state), State::Ready(_)) {
                    break;
                }
                by_hand = match asked.recv_timeout(EVERY) {
                    Ok(()) => true,
                    Err(RecvTimeoutError::Timeout) => false,
                    Err(RecvTimeoutError::Disconnected) => break,
                };
            }
        });
        updates
    }

    pub fn state(&self) -> State {
        lock(&self.state).clone()
    }

    pub fn check_now(&self) {
        let _ = self.check_now.send(());
    }

    /// Installs the update once this program has ended, then starts it again. True if the caller should end it.
    pub fn install(&self, shared: &Shared) -> bool {
        let State::Ready(asset) = self.state() else { return false };
        let arguments: Vec<_> = std::env::args_os().skip(1).collect();
        match manager().and_then(|m| m.wait_exit_then_apply_updates(*asset, false, true, arguments)) {
            Ok(()) => true,
            Err(e) => {
                shared.notify(format!("Could not install the update: {e}"));
                false
            }
        }
    }
}

fn fetch(manager: &UpdateManager, downloading: impl Fn(String)) -> Result<State, Error> {
    let UpdateCheck::UpdateAvailable(update) = manager.check_for_updates()? else { return Ok(State::Newest) };
    downloading(update.TargetFullRelease.Version.clone());
    manager.download_updates(&update, None)?;
    Ok(State::Ready(Box::new(update.TargetFullRelease)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use manpack_core::proto::Identity;

    #[test]
    fn only_our_own_updates_count() {
        let ours = Identity::generate();
        let list = |app: &str, sum: &str| {
            format!(
                r#"{{"Assets":[{{"PackageId":"{app}","Version":"9.0.0","Type":"Full","FileName":"x","SHA256":"{sum}"}}]}}"#
            )
        };
        let good = list(APP, &"a".repeat(64));
        let sign = |text: &str| ours.sign_update(text.as_bytes());
        let read = |text: &str, signature: &str| check_list(text, signature, &ours.public_key());
        assert_eq!(read(&good, &(sign(&good) + "\r\n")).unwrap().Assets[0].Version, "9.0.0");
        assert!(read(&good.replace("9.0.0", "9.0.1"), &sign(&good)).is_err());
        assert!(read(&good, &Identity::generate().sign_update(good.as_bytes())).is_err());
        assert!(read(&good, "").is_err() && read(&good, "zz").is_err() && read(&good, "é").is_err());
        for bad in [list(APP, ""), list("Other", &"a".repeat(64))] {
            assert!(read(&bad, &sign(&bad)).is_err());
        }
    }
}
