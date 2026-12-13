//! Your own playlists and liked songs, kept in `%APPDATA%\siege-music\playlists.json`.
//! No account: they live on this PC only. Saved whole after each change (a few KB), by
//! writing a new file and swapping it in, so a crash mid-save never loses them.
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::yt::Track;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Playlist {
    pub name: String,
    #[serde(default)]
    pub tracks: Vec<Track>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Library {
    /// Songs you liked (the heart button), newest first.
    #[serde(default)]
    pub liked: Vec<Track>,
    #[serde(default)]
    pub playlists: Vec<Playlist>,
    #[serde(skip)]
    pub(crate) store: Option<crate::storage::Store>,
}

/// `%APPDATA%\siege-music\playlists.json` (falls back to the temp folder).
pub fn default_path() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("siege-music").join("playlists.json")
}

impl Library {
    /// Load from the default place (an empty library if there's none yet).
    pub fn load() -> Library {
        Library::load_from(&default_path())
    }

    pub fn load_from(path: &Path) -> Library {
        let (mut lib, store) = crate::storage::Store::load::<Library>(path);
        lib.store = Some(store);
        lib
    }

    /// Write it out. Called after every change; errors are returned for the status line.
    pub fn save(&self) -> Result<(), String> {
        self.store.as_ref().map_or(Ok(()), |file| file.save(self))
    }

    // ---- liked songs ----

    pub fn is_liked(&self, id: &str) -> bool {
        self.liked.iter().any(|t| t.id == id)
    }

    /// Like or un-like; returns whether it's liked now.
    pub fn toggle_like(&mut self, t: &Track) -> bool {
        if let Some(i) = self.liked.iter().position(|x| x.id == t.id) {
            self.liked.remove(i);
            false
        } else {
            self.liked.insert(0, t.clone());
            true
        }
    }

    // ---- playlists ----

    /// A new empty playlist; a taken or blank name gets a number added. Returns its index.
    pub fn create(&mut self, name: &str) -> usize {
        let name = self.free_name(name);
        self.playlists.push(Playlist { name, tracks: Vec::new() });
        self.playlists.len() - 1
    }

    /// Save a list of songs (an album, a YouTube playlist, the queue) as a playlist.
    pub fn create_with(&mut self, name: &str, tracks: Vec<Track>) -> usize {
        let i = self.create(name);
        let mut seen = std::collections::HashSet::new();
        self.playlists[i].tracks = tracks.into_iter().filter(|t| seen.insert(t.id.clone())).collect();
        i
    }

    pub fn rename(&mut self, i: usize, name: &str) {
        if i >= self.playlists.len() || self.playlists[i].name == name.trim() {
            return;
        }
        let name = self.free_name(name);
        self.playlists[i].name = name;
    }

    pub fn delete(&mut self, i: usize) -> Option<Playlist> {
        (i < self.playlists.len()).then(|| self.playlists.remove(i))
    }

    /// Add a song to the end; a song already in it isn't added twice. Returns whether added.
    pub fn add(&mut self, i: usize, t: Track) -> bool {
        let Some(p) = self.playlists.get_mut(i) else { return false };
        if p.tracks.iter().any(|x| x.id == t.id) {
            return false;
        }
        p.tracks.push(t);
        true
    }

    pub fn remove(&mut self, i: usize, at: usize) {
        if let Some(p) = self.playlists.get_mut(i)
            && at < p.tracks.len()
        {
            p.tracks.remove(at);
        }
    }

    /// Drag-to-reorder: move the song at `from` so it ends up at `to`.
    pub fn move_track(&mut self, i: usize, from: usize, to: usize) {
        if let Some(p) = self.playlists.get_mut(i)
            && from < p.tracks.len()
            && to < p.tracks.len()
            && from != to
        {
            let t = p.tracks.remove(from);
            p.tracks.insert(to, t);
        }
    }

    fn free_name(&self, wanted: &str) -> String {
        let base = match wanted.trim() {
            "" => "My playlist",
            s => s,
        };
        let taken = |n: &str| self.playlists.iter().any(|p| p.name.eq_ignore_ascii_case(n));
        if !taken(base) {
            return base.to_string();
        }
        (2..).map(|n| format!("{base} {n}")).find(|n| !taken(n)).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(id: &str) -> Track {
        Track { id: id.into(), title: format!("song {id}"), artist: "a".into(), album: String::new(), secs: Some(60), artist_id: None, album_id: None }
    }

    #[test]
    fn names_stay_unique() {
        let mut l = Library::default();
        for (ask, got) in [("Gym", "Gym"), ("gym", "gym 2"), ("  ", "My playlist")] {
            let i = l.create(ask);
            assert_eq!(l.playlists[i].name, got);
        }
        l.rename(0, "Gym"); // same name: unchanged, not "Gym 2"
        assert_eq!(l.playlists[0].name, "Gym");
    }

    #[test]
    fn add_skips_duplicates_and_reorders() {
        let mut l = Library::default();
        let i = l.create_with("Mix", vec![t("a"), t("b"), t("a"), t("c")]);
        let ids = |l: &Library| l.playlists[i].tracks.iter().map(|t| t.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&l), ["a", "b", "c"]);
        l.move_track(i, 2, 0);
        assert_eq!(ids(&l), ["c", "a", "b"]);
        l.remove(i, 1);
        assert_eq!(ids(&l), ["c", "b"]);
        l.remove(i, 9); // out of range: ignored
        l.move_track(9, 0, 1);
        assert!(l.delete(9).is_none());
    }

    #[test]
    fn like_toggles() {
        let mut l = Library::default();
        assert!(l.toggle_like(&t("x")));
        assert!(l.is_liked("x"));
        assert!(!l.toggle_like(&t("x")));
        assert!(!l.is_liked("x"));
    }

    #[test]
    fn saves_and_loads_and_keeps_broken_files() {
        let dir = std::env::temp_dir().join(format!("siege-music-lib-test-{}", std::process::id()));
        let path = dir.join("playlists.json");
        let _ = std::fs::remove_dir_all(&dir);
        let mut l = Library::load_from(&path);
        l.create_with("Road", vec![t("a")]);
        l.toggle_like(&t("b"));
        l.save().unwrap();
        let back = Library::load_from(&path);
        assert_eq!(back.playlists, l.playlists);
        assert!(back.is_liked("b"));

        std::fs::write(&path, b"{ broken").unwrap();
        let empty = Library::load_from(&path);
        assert!(empty.playlists.is_empty());
        assert!(path.with_extension("json.broken").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
