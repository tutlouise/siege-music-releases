//! The Windows download checks published releases. A click opens the installer
//! link in the user's browser. The player never runs code from a server response.
use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const COMMIT: &str = env!("SIEGE_MUSIC_COMMIT");
pub const SHARE_LINK: &str = "https://tutlouise.github.io/siege-music-releases/";
const ENDPOINT: &str = "https://api.github.com/repos/tutlouise/siege-music-releases/releases/latest";
const DOWNLOAD: &str = "https://github.com/tutlouise/siege-music-releases/releases/latest/download/SiegeMusicSetup.exe";
const ASSET: &str = "SiegeMusicSetup.exe";

#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub version: String,
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Idle,
    Checking,
    Current,
    Ready(Found),
    Failed(String),
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
    body: Option<String>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    state: String,
    size: u64,
}

fn version(s: &str) -> Option<[u32; 3]> {
    let mut parts = s.split('.');
    let mut parsed = [0; 3];
    for n in &mut parsed {
        let p = parts.next()?;
        if p.len() > 6 || !p.bytes().all(|b| b.is_ascii_digit()) || (p.len() > 1 && p.starts_with('0')) {
            return None;
        }
        *n = p.parse().ok()?;
    }
    parts.next().is_none().then_some(parsed)
}

fn parse(release: Release, running: &str) -> Result<Option<Found>, String> {
    if release.draft || release.prerelease {
        return Err("No stable release".into());
    }
    let tag = release.tag_name.strip_prefix('v').ok_or("Invalid release tag")?;
    if version(tag).ok_or("Invalid release version")? <= version(running).ok_or("Invalid installed version")? {
        return Ok(None);
    }
    if !release.assets.iter().any(|a| a.name == ASSET && a.state == "uploaded" && a.size > 0) {
        return Err("Installer unavailable".into());
    }
    let notes = release.body.as_deref().unwrap_or_default().lines()
        .filter_map(|line| line.trim().strip_prefix("- "))
        .filter(|line| !line.contains("://") && !line.is_empty())
        .take(5)
        .map(|line| line.chars().filter(|c| !c.is_control()).take(150).collect::<String>())
        .collect();
    Ok(Some(Found { version: tag.into(), notes }))
}

fn check() -> Result<Option<Found>, String> {
    let response = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(12))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("Siege-Music/", env!("CARGO_PKG_VERSION")))
        .build()
        .and_then(|client| client.get(ENDPOINT).header("Accept", "application/vnd.github+json").send())
        .map_err(|_| "Can't reach GitHub")?;
    if !response.status().is_success() {
        return Err("Check again later".into());
    }
    let release = serde_json::from_reader(response.take(512 * 1024)).map_err(|_| "Invalid release data")?;
    parse(release, VERSION)
}

pub fn open_download() -> Result<(), &'static str> {
    use windows::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    use windows::core::{HSTRING, PCWSTR, w};
    let url = HSTRING::from(DOWNLOAD);
    // Only the constant HTTPS address above can reach the Windows shell.
    let result = unsafe {
        ShellExecuteW(None, w!("open"), PCWSTR(url.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL)
    };
    if result.0 as isize > 32 { Ok(()) } else { Err("Couldn't open the browser. Copy the link in Settings.") }
}

pub struct Updater {
    inner: Arc<Mutex<(State, u64)>>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl Updater {
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self { inner: Arc::new(Mutex::new((State::Idle, 0))), wake: Arc::new(wake) }
    }

    pub fn state(&self) -> (State, u64) {
        self.inner.lock().unwrap().clone()
    }

    pub fn check(&self, quiet: bool) {
        let before = {
            let mut g = self.inner.lock().unwrap();
            if matches!(g.0, State::Checking) {
                return;
            }
            g.1 += 1;
            std::mem::replace(&mut g.0, State::Checking)
        };
        (self.wake)();
        let (inner, wake) = (self.inner.clone(), self.wake.clone());
        std::thread::spawn(move || {
            let next = finish(before, quiet, check());
            {
                let mut g = inner.lock().unwrap();
                g.0 = next;
                g.1 += 1;
            }
            wake();
        });
    }
}

fn finish(before: State, quiet: bool, result: Result<Option<Found>, String>) -> State {
    match result {
        Ok(Some(f)) => State::Ready(f),
        Ok(None) => State::Current,
        Err(_) if quiet => before,
        Err(e) => State::Failed(e),
    }
}

pub fn cli(quiet: bool) -> i32 {
    match check() {
        Ok(None) => println!("Siege Music {VERSION} is up to date."),
        Ok(Some(f)) => {
            println!("Siege Music {}\n{DOWNLOAD}", f.version);
            if !quiet && let Err(e) = open_download() {
                eprintln!("{e}");
                return 1;
            }
        }
        Err(e) => {
            eprintln!("{e}\n{SHARE_LINK}");
            return 1;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(tag: &str) -> Release {
        serde_json::from_value(serde_json::json!({
            "tag_name": tag, "draft": false, "prerelease": false,
            "body": "# Notes\r\n- Smoother playback\r\n- https://example.org/untrusted",
            "assets": [{"name": ASSET, "size": 1024, "state": "uploaded", "browser_download_url": "file:///ignored"}]
        })).unwrap()
    }

    #[test]
    fn compares_numbers_and_never_downgrades() {
        assert_eq!(parse(sample("v1.2.3"), "1.2.3").unwrap(), None);
        assert_eq!(parse(sample("v1.2.3"), "1.10.0").unwrap(), None);
        let f = parse(sample("v1.10.0"), "1.9.11").unwrap().unwrap();
        assert_eq!(f.version, "1.10.0");
        assert_eq!(f.notes, vec!["Smoother playback"]);
    }

    #[test]
    fn declines_drafts_previews_and_invalid_versions() {
        for tag in ["v1.9", "v1.4.3-alpha", "1.2.4", "v1.02.9", "v1.+2.4", "v1.2.3.4", "v2.0.0/../run"] {
            assert!(parse(sample(tag), "0.1.1").is_err(), "{tag}");
        }
        let mut r = sample("v5.0.0");
        r.draft = true;
        assert!(parse(r, "2.0.0").is_err());
        let mut r = sample("v5.0.0");
        r.prerelease = true;
        assert!(parse(r, "2.0.0").is_err());
    }

    #[test]
    fn only_offers_completed_windows_installers() {
        for (name, state, size) in [("other.exe", "uploaded", 123), (ASSET, "new", 123), (ASSET, "uploaded", 0)] {
            let mut r = sample("v1.0.2");
            r.assets = vec![Asset { name: name.into(), state: state.into(), size }];
            assert!(parse(r, "1.0.1").is_err());
        }
        assert_eq!(DOWNLOAD, format!("https://github.com/tutlouise/siege-music-releases/releases/latest/download/{ASSET}"));
    }

    #[test]
    fn transient_check_failure_keeps_a_pending_update() {
        let ready = State::Ready(parse(sample("v1.0.1"), "1.0.0").unwrap().unwrap());
        assert_eq!(finish(ready.clone(), true, Err("offline".into())), ready);
        assert_eq!(finish(State::Idle, false, Err("offline".into())), State::Failed("offline".into()));
    }
}
