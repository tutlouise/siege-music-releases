//! Songs you actually listen to, kept on disk (like Spotify's cache): playing one
//! again starts at once and needs no network.
//!
//! Written sparingly: a song is saved only after 30 s of it played (skipped songs are
//! never written), from the pieces already downloaded for playing it (no extra
//! network), once, in one pass. The index is a small JSON file written when a song is
//! added and on exit - not on every play. Over the size limit, the songs played
//! longest ago go first. Lives in `%LOCALAPPDATA%\siege-music\cache` (local: it is
//! disposable, so it shouldn't roam).
use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::stream::Stream;

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    bytes: u64,
    /// Unix seconds of the last play (for "longest ago goes first").
    used: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct Index {
    songs: HashMap<String, Entry>,
}

pub struct Cache {
    dir: PathBuf,
    index: Mutex<Index>,
    /// Songs being written now.
    writing: Mutex<Vec<String>>,
    limit: Mutex<u64>,
    dirty: Mutex<bool>,
    generation: AtomicU64,
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn safe(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

impl Cache {
    fn open(dir: PathBuf) -> Cache {
        let mut index: Index = std::fs::read(dir.join("index.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let before = index.songs.len();
        index.songs.retain(|id, e| safe(id) && e.bytes > 0 &&
            std::fs::symlink_metadata(dir.join(format!("{id}.m4a"))).is_ok_and(|m| m.is_file() && m.len() == e.bytes));
        let changed = index.songs.len() != before;
        // a copy cut short when the player closed mid-write
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            if e.path().extension().is_some_and(|x| x == "part")
                && e.path().file_stem().and_then(|x| x.to_str()).is_some_and(safe) {
                let _ = std::fs::remove_file(e.path());
            }
        }
        Cache { dir, index: Mutex::new(index), writing: Mutex::new(Vec::new()), limit: Mutex::new(1024 << 20), dirty: Mutex::new(changed), generation: AtomicU64::new(0) }
    }

    fn path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.m4a"))
    }

    /// The cached file for this song, if there is one (and marks it played now).
    pub fn file(&self, id: &str) -> Option<PathBuf> {
        let mut ix = self.index.lock().unwrap();
        let e = ix.songs.get_mut(id)?;
        let p = self.path(id);
        if !std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_file() && m.len() == e.bytes) {
            ix.songs.remove(id);
            *self.dirty.lock().unwrap() = true;
            return None;
        }
        e.used = now();
        *self.dirty.lock().unwrap() = true;
        Some(p)
    }

    pub fn has(&self, id: &str) -> bool {
        self.index.lock().unwrap().songs.contains_key(id)
    }

    pub fn set_limit(&self, bytes: u64) {
        *self.limit.lock().unwrap() = bytes;
        self.trim();
    }

    /// (songs, bytes) in the cache.
    pub fn usage(&self) -> (usize, u64) {
        let ix = self.index.lock().unwrap();
        (ix.songs.len(), ix.songs.values().map(|e| e.bytes).sum())
    }

    /// Start saving this song from its stream (after 30 s of it played). Does nothing
    /// if it's cached already, being saved, or its stream can't be copied.
    pub fn keep(self: &Arc<Self>, id: &str, stream: &Arc<Stream>) {
        if !safe(id) || self.has(id) || stream.total == 0 || stream.total > 12 << 20 {
            return; // (long mixes and podcasts: too big to be worth keeping)
        }
        {
            let mut w = self.writing.lock().unwrap();
            if w.iter().any(|x| x == id) {
                return;
            }
            let Some(rx) = stream.tap() else { return };
            w.push(id.to_string());
            let (me, id, total, weak) = (self.clone(), id.to_string(), stream.total, Arc::downgrade(stream));
            let generation = self.generation.load(Ordering::Acquire);
            let started = std::thread::Builder::new().name("cache".into()).spawn(move || {
                if me.write_generation(&id, total, rx, generation)
                    && let Some(s) = weak.upgrade()
                {
                    s.adopt_file(&me.path(&id)); // still playing: from the file now, not memory
                }
                me.writing.lock().unwrap().retain(|x| *x != id);
            });
            if started.is_err() { w.pop(); }
        }
    }

    /// One pass: pieces in order into `<id>.part`, renamed when complete. True: saved.
    #[cfg(test)]
    fn write(&self, id: &str, total: u64, rx: std::sync::mpsc::Receiver<bytes::Bytes>) -> bool {
        self.write_generation(id, total, rx, self.generation.load(Ordering::Acquire))
    }

    fn write_generation(&self, id: &str, total: u64, rx: std::sync::mpsc::Receiver<bytes::Bytes>, generation: u64) -> bool {
        if !safe(id) || total == 0 { return false; }
        let _ = std::fs::create_dir_all(&self.dir);
        let part = self.dir.join(format!("{id}.part"));
        let ok = (|| -> std::io::Result<bool> {
            let mut f = std::io::BufWriter::with_capacity(256 << 10, std::fs::File::create(&part)?);
            let mut n = 0u64;
            for p in rx {
                if self.generation.load(Ordering::Acquire) != generation || n.saturating_add(p.len() as u64) > total { return Ok(false); }
                f.write_all(&p)?;
                n += p.len() as u64;
            }
            f.flush()?;
            Ok(n == total) // the channel closed: complete, or the song was dropped first
        })()
        .unwrap_or(false);
        let mut ix = self.index.lock().unwrap();
        if !ok || self.generation.load(Ordering::Acquire) != generation || std::fs::rename(&part, self.path(id)).is_err() {
            let _ = std::fs::remove_file(&part);
            return false;
        }
        ix.songs.insert(id.to_string(), Entry { bytes: total, used: now() });
        drop(ix);
        self.trim();
        self.save();
        self.has(id)
    }

    /// Over the limit: drop the songs played longest ago (a file in use stays).
    fn trim(&self) {
        let limit = *self.limit.lock().unwrap();
        let mut ix = self.index.lock().unwrap();
        let mut total: u64 = ix.songs.values().map(|e| e.bytes).sum();
        if total <= limit {
            return;
        }
        let mut old: Vec<(u64, String)> = ix.songs.iter().map(|(k, e)| (e.used, k.clone())).collect();
        old.sort_unstable();
        for (_, id) in old {
            if total <= limit {
                break;
            }
            if std::fs::remove_file(self.path(&id)).is_ok() || !self.path(&id).exists() {
                total -= ix.songs.remove(&id).map(|e| e.bytes).unwrap_or(0);
                *self.dirty.lock().unwrap() = true;
            }
        }
    }

    /// Everything off the disk (files in use stay until next time).
    pub fn clear(&self) {
        let mut ix = self.index.lock().unwrap();
        self.generation.fetch_add(1, Ordering::AcqRel);
        let ids: Vec<String> = ix.songs.keys().cloned().collect();
        for id in ids {
            if std::fs::remove_file(self.path(&id)).is_ok() || !self.path(&id).exists() {
                ix.songs.remove(&id);
            }
        }
        drop(ix);
        self.save();
    }

    /// Write the index (atomically). Called when a song was added and on exit.
    pub fn save(&self) {
        let ix = self.index.lock().unwrap();
        let saved = serde_json::to_vec(&*ix).is_ok_and(|body| crate::storage::write_atomic(&self.dir.join("index.json"), &body).is_ok());
        *self.dirty.lock().unwrap() = !saved;
    }

    /// On exit: write the index only if play times changed since the last write.
    pub fn save_if_changed(&self) {
        let dirty = *self.dirty.lock().unwrap();
        if dirty {
            self.save();
        }
    }
}

/// The one cache (opened on first use).
pub fn get() -> &'static Arc<Cache> {
    static C: OnceLock<Arc<Cache>> = OnceLock::new();
    C.get_or_init(|| {
        let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        Arc::new(Cache::open(base.join("siege-music").join("cache")))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("siege-music-cache-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn writes_a_complete_song_and_drops_the_oldest_over_the_limit() {
        let dir = tmp("a");
        let c = Cache::open(dir.clone());
        c.set_limit(10);
        for id in ["old", "new"] {
            let (tx, rx) = std::sync::mpsc::channel();
            tx.send(bytes::Bytes::from(vec![6u8; 6])).unwrap();
            drop(tx);
            if id == "new" {
                c.index.lock().unwrap().songs.get_mut("old").unwrap().used = 1; // played long ago
            }
            assert!(c.write(id, 6, rx));
        }
        assert!(!c.has("old") && c.has("new"), "the older one went over the 10-byte limit");
        assert_eq!(std::fs::read(dir.join("new.m4a")).unwrap(), vec![6u8; 6]);
        // the index survives a restart
        assert!(Cache::open(dir.clone()).has("new"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clear_rejects_stale_writers_and_damaged_files() {
        let dir = tmp("generation");
        let c = Cache::open(dir.clone());
        c.clear();
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(bytes::Bytes::from_static(b"audio")).unwrap();
        drop(tx);
        assert!(!c.write_generation("old", 5, rx, 0));
        assert!(!c.has("old"));
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(bytes::Bytes::from_static(b"audio")).unwrap();
        drop(tx);
        assert!(c.write("kept", 5, rx));
        std::fs::write(dir.join("kept.m4a"), b"x").unwrap();
        assert!(c.file("kept").is_none());
        assert!(!Cache::open(dir.clone()).has("kept"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_incomplete_song_leaves_nothing() {
        let dir = tmp("b");
        let c = Cache::open(dir.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(bytes::Bytes::from_static(b"abc")).unwrap();
        drop(tx); // dropped before all 10 bytes came
        assert!(!c.write("x", 10, rx));
        assert!(!c.has("x") && !dir.join("x.part").exists() && !dir.join("x.m4a").exists());
        assert!(!safe("..\\evil") && safe("dQw4w9WgXcQ"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
