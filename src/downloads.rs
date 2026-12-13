//! Downloads: save songs (one, or a whole playlist / album / Liked songs) as .m4a
//! files in `Music\Siege Music`, to play with no internet and start instantly.
//!
//! One song downloads at a time, in 512 KiB ranged pieces, paced to a speed cap
//! (default 2 MiB/s) so a download never fills the connection while you game.
//! A song is written to a unique partial file and renamed only once complete, so a
//! half-finished file is never mistaken for a song. What has been downloaded is
//! listed in `%APPDATA%\siege-music\downloads.json`; a file deleted by hand simply
//! counts as not downloaded.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;
use serde::{Deserialize, Serialize};

use crate::stream::PIECE;
use crate::yt::Track;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub track: Track,
    /// File name inside the downloads folder.
    pub file: String,
    pub bytes: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Index {
    /// The folder songs are saved in.
    #[serde(default)]
    pub dir: PathBuf,
    /// Song id -> its file.
    #[serde(default)]
    pub songs: HashMap<String, Entry>,
    #[serde(skip)]
    pub(crate) store: Option<crate::storage::Store>,
}

/// `Music\Siege Music` in the user's profile.
pub fn default_dir() -> PathBuf {
    let home = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    home.join("Music").join("Siege Music")
}

fn index_path() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("siege-music").join("downloads.json")
}

/// "Artist - Title.m4a" without characters Windows forbids in file names.
pub fn file_name(t: &Track) -> String {
    let raw = if t.artist.is_empty() { t.title.clone() } else { format!("{} - {}", t.artist, t.title) };
    let mut s: String = raw
        .chars()
        .map(|c| if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control() { '_' } else { c })
        .collect();
    s = s.trim().trim_end_matches(['.', ' ']).to_string();
    // keep paths well under Windows' 260-character limit
    if s.chars().count() > 120 {
        s = s.chars().take(120).collect::<String>().trim_end_matches(['.', ' ']).to_string();
    }
    if s.is_empty() {
        s = t.id.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(*c, '-' | '_')).take(120).collect();
        if s.is_empty() { s = "Song".into(); }
    }
    // reserved device names (CON, NUL, COM1 ...) can't be file names
    let stem = s.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT")) && stem.len() == 4 && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        s = format!("_{s}");
    }
    format!("{s}.m4a")
}

fn safe_name(name: &str) -> bool {
    name.strip_suffix(".m4a").is_some_and(|base| !base.is_empty())
        && !name.contains(['/', '\\', ':', '\0'])
        && Path::new(name).file_name().is_some_and(|f| f == name)
}

/// MoveFileW refuses to replace an existing file, even one created while
/// the song was downloading. Both paths are local and NUL-terminated.
fn finish(part: &Path, dest: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    let from: Vec<_> = part.as_os_str().encode_wide().chain([0]).collect();
    let to: Vec<_> = dest.as_os_str().encode_wide().chain([0]).collect();
    unsafe { windows::Win32::Storage::FileSystem::MoveFileW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr())) }
        .map_err(|e| format!("Couldn't finish the download: {e}"))
}

impl Index {
    pub fn load() -> Index {
        Index::load_from(&index_path())
    }

    pub fn load_from(path: &Path) -> Index {
        let (mut ix, store) = crate::storage::Store::load::<Index>(path);
        if ix.dir.as_os_str().is_empty() {
            ix.dir = default_dir();
        }
        ix.store = Some(store);
        ix
    }

    pub fn save(&self) -> Result<(), String> {
        self.store.as_ref().map_or(Ok(()), |file| file.save(self))
    }

    /// The song's file, if it is downloaded and still there.
    pub fn file(&self, id: &str) -> Option<PathBuf> {
        let e = self.songs.get(id)?;
        if !safe_name(&e.file) || e.bytes == 0 { return None; }
        let p = self.dir.join(&e.file);
        std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_file() && m.len() == e.bytes).then_some(p)
    }

    pub fn has(&self, id: &str) -> bool {
        self.file(id).is_some()
    }

    /// A file name in the folder that no other downloaded song uses.
    pub fn free_name(&self, t: &Track) -> String {
        let base = file_name(t);
        let used = |n: &str| self.songs.iter().any(|(id, e)| id != &t.id && e.file.eq_ignore_ascii_case(n))
            || std::fs::symlink_metadata(self.dir.join(n)).is_ok();
        if !used(&base) {
            return base;
        }
        let stem = base.trim_end_matches(".m4a");
        (2..).map(|n| format!("{stem} ({n}).m4a")).find(|n| !used(n)).unwrap()
    }

    pub fn add(&mut self, t: &Track, file: String, bytes: u64) {
        self.songs.insert(t.id.clone(), Entry { track: t.clone(), file, bytes });
    }

    /// Delete the song's file and forget it.
    pub fn remove(&mut self, id: &str) -> Result<(), String> {
        let Some(e) = self.songs.get(id) else { return Ok(()) };
        if !safe_name(&e.file) { return Err("Invalid download filename".into()); }
        let path = self.dir.join(&e.file);
        match std::fs::symlink_metadata(&path) {
            Ok(m) if !m.is_file() || m.len() != e.bytes => return Err("Download changed on disk".into()),
            Ok(_) => std::fs::remove_file(path).map_err(|e| format!("Couldn't remove download: {e}"))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("Couldn't check download: {e}")),
        }
        self.songs.remove(id);
        Ok(())
    }

    /// Downloaded songs, most recently downloaded last (insertion order isn't kept by
    /// the map, so this sorts by title for a stable list).
    pub fn tracks(&self) -> Vec<Track> {
        let mut v: Vec<Track> = self.songs.keys().filter(|id| self.has(id)).map(|id| self.songs[id].track.clone()).collect();
        v.sort_by_cached_key(|t| (t.artist.to_lowercase(), t.title.to_lowercase(), t.id.clone()));
        v
    }

    /// Total bytes of downloaded songs.
    #[cfg(test)]
    pub fn total_bytes(&self) -> u64 {
        self.songs.iter().filter(|(id, _)| self.has(id)).map(|(_, e)| e.bytes).fold(0, u64::saturating_add)
    }
}

/// Progress of the song being downloaded, shared with the window.
#[derive(Default)]
pub struct Progress {
    pub cap: AtomicU64,
    pub done: AtomicU64,
    pub total: AtomicU64,
    pub cancel: AtomicBool,
    /// Wait between pieces while this is set (a game is running).
    pub hold: AtomicBool,
}

impl Progress {
    pub fn fraction(&self) -> f32 {
        let t = self.total.load(Ordering::Relaxed);
        if t == 0 { 0.0 } else { self.done.load(Ordering::Relaxed) as f32 / t as f32 }
    }
}

/// Download one song's audio (`url`, `total` bytes) to `dir/name`, at most
/// `cap_bytes_per_sec` (0 = no cap). Returns the bytes written.
pub async fn fetch_to_file(
    client: &reqwest::Client,
    url: &str,
    total: u64,
    dir: &Path,
    name: &str,
    progress: Arc<Progress>,
) -> Result<u64, String> {
    use tokio::io::AsyncWriteExt;
    if total == 0 || !safe_name(name) { return Err("Invalid download".into()); }
    if progress.cancel.load(Ordering::Relaxed) { return Err("cancelled".into()); }
    tokio::fs::create_dir_all(dir).await.map_err(|e| format!("Couldn't make the downloads folder: {e}"))?;
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let (part, mut f) = loop {
        let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
        let part = dir.join(format!(".siege-{}-{serial}.part", std::process::id()));
        match tokio::fs::OpenOptions::new().create_new(true).write(true).open(&part).await {
            Ok(file) => break (part, file),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Couldn't write the file: {e}")),
        }
    };
    progress.total.store(total, Ordering::Relaxed);
    progress.done.store(0, Ordering::Relaxed);
    let sep = if url.contains('?') { '&' } else { '?' };
    let mut t0 = Instant::now();
    let mut pos = 0u64;
    let mut base = 0u64; // pacing counts from here (reset after a pause)
    let mut cap = progress.cap.load(Ordering::Relaxed);
    let res: Result<(), String> = async {
        while pos < total {
            if progress.hold.load(Ordering::Relaxed) {
                while progress.hold.load(Ordering::Relaxed) && !progress.cancel.load(Ordering::Relaxed) {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                (t0, base) = (Instant::now(), pos); // no catch-up burst after the pause
            }
            if progress.cancel.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            let end = pos.saturating_add(PIECE).min(total) - 1;
            let bytes = get_range(client, url, sep, pos, end).await?;
            if progress.cancel.load(Ordering::Relaxed) { return Err("cancelled".into()); }
            f.write_all(&bytes).await.map_err(|e| format!("Couldn't write the file: {e}"))?;
            pos += bytes.len() as u64;
            progress.done.store(pos, Ordering::Relaxed);
            while let Some(wait) = pace(pos - base, t0.elapsed(), cap) {
                if progress.cancel.load(Ordering::Relaxed) { return Err("cancelled".into()); }
                if progress.hold.load(Ordering::Relaxed) || progress.cap.load(Ordering::Relaxed) != cap { break; }
                tokio::time::sleep(wait.min(Duration::from_millis(200))).await;
            }
            let new_cap = progress.cap.load(Ordering::Relaxed);
            if cap != new_cap { (cap, base, t0) = (new_cap, pos, Instant::now()); }
        }
        f.flush().await.map_err(|e| e.to_string())?;
        Ok(())
    }
    .await;
    drop(f);
    let result = res.and_then(|_| {
        if progress.cancel.load(Ordering::Relaxed) { return Err("cancelled".into()); }
        finish(&part, &dir.join(name))?;
        Ok(pos)
    });
    if result.is_err() { let _ = tokio::fs::remove_file(&part).await; }
    result
}

async fn get_range(client: &reqwest::Client, url: &str, sep: char, start: u64, end: u64) -> Result<Bytes, String> {
    let mut tries = 0u64;
    loop {
        tries += 1;
        let got = async {
            let r = client.get(format!("{url}{sep}range={start}-{end}")).send().await?.error_for_status()?;
            r.bytes().await
        }
        .await;
        match got {
            Ok(b) if b.len() as u64 == end - start + 1 => return Ok(b),
            Ok(_) if tries >= 3 => return Err("the download ended early".into()),
            Err(e) if tries >= 3 => {
                return Err(match e.status() {
                    Some(s) => format!("YouTube stopped answering ({})", s.as_u16()),
                    None => "the connection dropped".into(),
                });
            }
            _ => tokio::time::sleep(Duration::from_millis(500 * tries)).await,
        }
    }
}

/// How long to wait so that `sent` bytes after `elapsed` stay under the cap.
pub fn pace(sent: u64, elapsed: Duration, cap_bytes_per_sec: u64) -> Option<Duration> {
    if cap_bytes_per_sec == 0 {
        return None;
    }
    let should_take = Duration::from_secs_f64(sent as f64 / cap_bytes_per_sec as f64);
    should_take.checked_sub(elapsed).filter(|d| !d.is_zero())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(artist: &str, title: &str) -> Track {
        Track { id: "abc".into(), title: title.into(), artist: artist.into(), album: String::new(), secs: None, artist_id: None, album_id: None }
    }

    #[test]
    fn file_names_are_safe() {
        assert_eq!(file_name(&t("AC/DC", "Back in Black")), "AC_DC - Back in Black.m4a");
        assert_eq!(file_name(&t("", "What? *Now*")), "What_ _Now_.m4a");
        assert_eq!(file_name(&t("", "CON")), "_CON.m4a");
        assert_eq!(file_name(&t("", "...")), "abc.m4a");
        assert!(file_name(&t("x", &"y".repeat(400))).chars().count() <= 124);
    }

    #[test]
    fn download_paths_and_collisions_never_replace_unrelated_files() {
        let dir = std::env::temp_dir().join(format!("siege-music-collision-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut ix = Index::load_from(&dir.join("downloads.json"));
        ix.dir = dir.clone();
        let mut song = t("", "..");
        song.id = "../x:bad?id".into();
        assert!(safe_name(&file_name(&song)));
        assert!(!safe_name("../song.m4a"));
        assert!(!safe_name("C:\\music.m4a"));
        assert!(!safe_name("stream:m.m4a"));
        let song = t("Artist", "Track");
        let original = dir.join(file_name(&song));
        std::fs::write(&original, b"owner").unwrap();
        let name = ix.free_name(&song);
        assert_eq!(name, "Artist - Track (2).m4a");
        let part = dir.join("working.part");
        std::fs::write(&part, b"player").unwrap();
        assert!(finish(&part, &original).is_err());
        assert_eq!(std::fs::read(&original).unwrap(), b"owner");
        let target = dir.join(&name);
        finish(&part, &target).unwrap();
        ix.add(&song, name, 6);
        assert!(ix.has("abc"));
        std::fs::write(&target, b"different").unwrap();
        assert!(ix.remove("abc").is_err());
        assert!(ix.songs.contains_key("abc"));
        assert!(!ix.has("abc"));
        assert_eq!(ix.total_bytes(), 0);
        assert!(target.exists());
        ix.add(&song, "..\\other.m4a".into(), 1);
        assert!(ix.remove("abc").is_err());
        assert!(ix.file("abc").is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pacing_keeps_under_cap() {
        // 2 MiB sent in 0.5 s with a 2 MiB/s cap: wait the other 0.5 s
        let w = pace(2 * 1048576, Duration::from_millis(500), 2 * 1048576).unwrap();
        assert!((w.as_secs_f64() - 0.5).abs() < 1e-6);
        assert!(pace(1048576, Duration::from_secs(2), 2 * 1048576).is_none()); // already slow enough
        assert!(pace(1 << 30, Duration::ZERO, 0).is_none()); // no cap
    }

    #[test]
    fn index_tracks_files_and_names() {
        let dir = std::env::temp_dir().join(format!("siege-music-dl-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut ix = Index::load_from(&dir.join("downloads.json"));
        ix.dir = dir.join("songs");
        std::fs::create_dir_all(&ix.dir).unwrap();
        let a = t("A", "Song");
        let name = ix.free_name(&a);
        std::fs::write(ix.dir.join(&name), b"x").unwrap();
        ix.add(&a, name.clone(), 1);
        assert!(ix.has("abc"));
        // another song with the same artist/title gets its own file name
        let mut b = t("A", "Song");
        b.id = "def".into();
        assert_eq!(ix.free_name(&b), "A - Song (2).m4a");
        ix.save().unwrap();
        let back = Index::load_from(&dir.join("downloads.json"));
        assert!(back.has("abc"));
        // deleted by hand: not downloaded any more
        std::fs::remove_file(ix.dir.join(&name)).unwrap();
        assert!(!ix.has("abc"));
        assert!(ix.tracks().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
