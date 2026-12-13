//! What the player remembers between runs, as plain JSON in
//! `%APPDATA%\siege-music\settings.json`: volume, modes, the queue, the last song and
//! where it was, recently played. Nothing account-related (there is no account).
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::yt::Track;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(default)]
pub struct Settings {
    pub volume: f32,
    pub shuffle: bool,
    pub repeat: Repeat,
    pub autoplay: bool,
    /// Even out loud and quiet songs (YouTube's loudness figure).
    pub level: bool,
    pub mini: bool,
    pub on_top: bool,
    /// The guide on the left shown as the narrow rail.
    pub guide_mini: bool,
    /// The painting at launch, collapsing in a spiral (src/splash.rs).
    pub splash: bool,
    /// Look for a newer Siege Music on GitHub (at start, then every 6 hours).
    pub update_check: bool,
    /// Disk cache limit for songs you played (MB).
    pub cache_mb: u32,
    pub download_mib: f32,
    pub downloads_paused: bool,
    pub pending_downloads: Vec<Track>,
    pub failed_downloads: Vec<Track>,
    pub eq_on: bool,
    /// dB per band (see eq::BANDS)
    pub eq: [f32; 10],
    pub now: Option<Track>,
    pub pos: f64,
    pub queue: Vec<Track>,
    /// The first entries are hand-picked songs. Older sessions have no split.
    pub queued_by_user: usize,
    pub queue_name: String,
    pub context: Vec<Track>,
    pub unshuffled: Option<Vec<String>>,
    pub resume_next: bool,
    pub autoplay_ids: std::collections::BTreeSet<String>,
    /// The mix playing (its title; empty: none) and its songs already played.
    pub mix_title: String,
    pub mix_done: Vec<Track>,
    pub history: Vec<Track>,
    #[serde(skip)]
    pub(crate) store: Option<crate::storage::Store>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            volume: 0.7,
            shuffle: false,
            repeat: Repeat::Off,
            autoplay: true,
            level: true,
            mini: false,
            on_top: false,
            guide_mini: false,
            splash: true,
            update_check: true,
            cache_mb: 1024,
            download_mib: 2.0,
            downloads_paused: false,
            pending_downloads: Vec::new(),
            failed_downloads: Vec::new(),
            eq_on: false,
            eq: [0.0; 10],
            now: None,
            pos: 0.0,
            queue: Vec::new(),
            queued_by_user: 0,
            queue_name: String::new(),
            context: Vec::new(),
            unshuffled: None,
            resume_next: false,
            autoplay_ids: Default::default(),
            mix_title: String::new(),
            mix_done: Vec::new(),
            history: Vec::new(),
            store: None,
        }
    }
}

pub fn path() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("siege-music").join("settings.json")
}

impl Settings {
    pub fn load() -> Settings {
        let (mut settings, store) = crate::storage::Store::load::<Settings>(&path());
        settings.store = Some(store);
        settings.volume = settings.volume.clamp(0.0, 1.0);
        settings.history.truncate(60);
        settings
    }

    /// Write a new file and swap it in, so a crash mid-save never loses the old one.
    pub fn save(&self) -> Result<(), String> {
        self.store.as_ref().map_or(Ok(()), |file| file.save(self))
    }
}
