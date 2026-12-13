//! Bring a Spotify library over, song by song: `siege-music --import-spotify <path>`.
//!
//! Spotify doesn't let other apps read your library without a developer key, so this
//! reads an export of it instead:
//!
//! * **Exportify** (exportify.net, instant): one CSV per playlist, "Liked Songs" too.
//!   A folder of CSVs, one CSV, or the .zip it downloads.
//! * **Spotify's own data export** (Account > Privacy > Download your data, takes a few
//!   days): `YourLibrary.json` (liked songs) and `Playlist1.json`, ... in a folder/.zip.
//!
//! Each song is looked up on YouTube Music (title + artist), the best result is picked
//! by title, artist and length, and the songs land in your liked songs / playlists of
//! the same name (running it again only adds what's missing; an open player picks the
//! changes up by itself). Every pick is written to
//! a report (`spotify-import-report.csv`) with how sure it was, so wrong picks are easy
//! to find. Answers are cached, so a second run is quick.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::library::{self, Library};
use crate::yt::{Track, Yt};

/// One song as Spotify knows it.
#[derive(Clone, Debug, PartialEq)]
pub struct SpotSong {
    pub title: String,
    /// All artists, as Spotify lists them ("A, B").
    pub artist: String,
    pub album: String,
    pub secs: Option<u32>,
}

/// A list from the export: `None` = liked songs.
#[derive(Debug, PartialEq)]
pub struct SpotList {
    pub name: Option<String>,
    pub songs: Vec<SpotSong>,
}

// ---------------- reading the export ----------------

/// Every list in a file, folder or .zip.
pub fn read_export(path: &Path) -> Result<Vec<SpotList>, String> {
    if path.is_dir() {
        let mut files: Vec<PathBuf> = std::fs::read_dir(path)
            .map_err(|e| format!("Can't read {}: {e}", path.display()))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .collect();
        files.sort();
        let mut out = Vec::new();
        for f in files {
            if f.is_dir() {
                out.extend(read_export(&f)?); // zips often hold one folder
            } else if is_export_file(&f) {
                out.extend(read_file(&f)?);
            }
        }
        return Ok(out);
    }
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if ext == "zip" {
        let dir = std::env::temp_dir().join(format!("siege-music-import-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        // Windows' own unzip (.NET, through PowerShell): unlike tar.exe it keeps file
        // names with emoji / other scripts (playlist names often have them)
        let ok = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", "Add-Type -AssemblyName System.IO.Compression.FileSystem; [IO.Compression.ZipFile]::ExtractToDirectory($env:SM_ZIP, $env:SM_DIR)"])
            .env("SM_ZIP", path)
            .env("SM_DIR", &dir)
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
            || std::process::Command::new("tar").arg("-xf").arg(path).arg("-C").arg(&dir).status().map(|s| s.success()).unwrap_or(false);
        if !ok {
            return Err(format!("Couldn't open {}. Unzip it and pass the folder instead.", path.display()));
        }
        let r = read_export(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        return r;
    }
    read_file(path)
}

fn is_export_file(f: &Path) -> bool {
    let name = f.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
    name.ends_with(".csv") || name == "yourlibrary.json" || (name.starts_with("playlist") && name.ends_with(".json"))
}

fn read_file(f: &Path) -> Result<Vec<SpotList>, String> {
    let text = std::fs::read_to_string(f).map_err(|e| format!("Can't read {}: {e}", f.display()))?;
    let text = text.trim_start_matches('\u{feff}');
    let name = f.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
    if name.ends_with(".csv") {
        let stem = f.file_stem().and_then(|s| s.to_str()).unwrap_or("Spotify").replace('_', " ");
        let liked = stem.trim().eq_ignore_ascii_case("liked songs");
        let songs = parse_exportify(text)?;
        Ok(vec![SpotList { name: if liked { None } else { Some(stem.trim().to_string()) }, songs }])
    } else if name == "yourlibrary.json" {
        parse_your_library(text).map(|l| vec![l])
    } else {
        parse_playlists_json(text)
    }
}

/// Exportify's CSV: columns found by their header names.
pub fn parse_exportify(text: &str) -> Result<Vec<SpotSong>, String> {
    let rows = parse_csv(text);
    let Some(head) = rows.first() else { return Ok(Vec::new()) };
    let col = |names: &[&str]| head.iter().position(|h| names.iter().any(|n| h.trim().eq_ignore_ascii_case(n)));
    let title = col(&["Track Name"]).ok_or("This CSV has no \"Track Name\" column (is it an Exportify file?)")?;
    let artist = col(&["Artist Name(s)", "Artist Names", "Artist Name"]).ok_or("This CSV has no \"Artist Name(s)\" column")?;
    let album = col(&["Album Name"]);
    let ms = col(&["Duration (ms)", "Track Duration (ms)"]);
    let get = |r: &Vec<String>, i: Option<usize>| i.and_then(|i| r.get(i)).map(|s| s.trim().to_string()).unwrap_or_default();
    Ok(rows[1..]
        .iter()
        .filter(|r| !get(r, Some(title)).is_empty())
        .map(|r| SpotSong {
            title: get(r, Some(title)),
            artist: get(r, Some(artist)).replace(';', ", "),
            album: get(r, album),
            secs: get(r, ms).parse::<u64>().ok().map(|m| ((m + 500) / 1000) as u32),
        })
        .collect())
}

/// RFC 4180 CSV: quoted fields may hold commas, quotes ("") and line breaks.
pub fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let (mut row, mut field) = (Vec::new(), String::new());
    let (mut quoted, mut chars) = (false, text.chars().peekable());
    while let Some(c) = chars.next() {
        match (quoted, c) {
            (true, '"') if chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            (true, '"') => quoted = false,
            (true, c) => field.push(c),
            (false, '"') => quoted = true,
            (false, ',') => row.push(std::mem::take(&mut field)),
            (false, '\r') => {}
            (false, '\n') => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            (false, c) => field.push(c),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows.retain(|r| !(r.len() == 1 && r[0].trim().is_empty()));
    rows
}

#[derive(Deserialize)]
struct YourLibrary {
    #[serde(default)]
    tracks: Vec<LibTrack>,
}

#[derive(Deserialize)]
struct LibTrack {
    #[serde(default)]
    artist: String,
    #[serde(default)]
    album: String,
    #[serde(default)]
    track: String,
}

pub fn parse_your_library(text: &str) -> Result<SpotList, String> {
    let l: YourLibrary = serde_json::from_str(text).map_err(|e| format!("YourLibrary.json: {e}"))?;
    let songs = l
        .tracks
        .into_iter()
        .filter(|t| !t.track.is_empty())
        .map(|t| SpotSong { title: t.track, artist: t.artist, album: t.album, secs: None })
        .collect();
    Ok(SpotList { name: None, songs })
}

#[derive(Deserialize)]
struct PlaylistsFile {
    #[serde(default)]
    playlists: Vec<PlFile>,
}

#[derive(Deserialize)]
struct PlFile {
    #[serde(default)]
    name: String,
    #[serde(default)]
    items: Vec<PlItem>,
}

#[derive(Deserialize)]
struct PlItem {
    track: Option<PlTrack>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlTrack {
    #[serde(default)]
    track_name: String,
    #[serde(default)]
    artist_name: String,
    #[serde(default)]
    album_name: String,
}

pub fn parse_playlists_json(text: &str) -> Result<Vec<SpotList>, String> {
    let f: PlaylistsFile = serde_json::from_str(text).map_err(|e| format!("Playlist file: {e}"))?;
    Ok(f.playlists
        .into_iter()
        .map(|p| SpotList {
            name: Some(if p.name.trim().is_empty() { "Spotify playlist".into() } else { p.name }),
            songs: p
                .items
                .into_iter()
                .filter_map(|i| i.track) // podcast episodes and local files have no track
                .filter(|t| !t.track_name.is_empty())
                .map(|t| SpotSong { title: t.track_name, artist: t.artist_name, album: t.album_name, secs: None })
                .collect(),
        })
        .collect())
}

// ---------------- matching ----------------

/// Lowercase words, without "feat. ..." and without version notes that YouTube writes
/// differently ("- Remastered 2011", "(Radio Edit)" stays as words but brackets go).
fn words(s: &str) -> Vec<String> {
    let mut s = s.to_lowercase();
    'cut: loop {
        for m in ["feat.", "feat ", "ft.", "ft ", "featuring "] {
            let found = s.match_indices(m).map(|(i, _)| i).find(|&i| {
                i == 0 || !s[..i].chars().next_back().is_some_and(char::is_alphanumeric)
            });
            if let Some(i) = found {
                // "(feat. X)" / "[feat. X]": the whole bracket; "- feat. X)" / "feat. X": to the bracket or the end
                let open = s[..i].trim_end().ends_with(['(', '[']);
                let start = if open { s[..i].trim_end().len() - 1 } else { i };
                let end = s[i..].find([')', ']']).map(|j| i + j + 1).unwrap_or(s.len());
                s.replace_range(start..end, " ");
                continue 'cut;
            }
        }
        break;
    }
    s.chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .map(str::to_string)
        .collect()
}

/// The title without what follows " - " (Spotify: "Song - Remastered 2011", "Song - Live").
fn base_title(s: &str) -> &str {
    s.split(" - ").next().unwrap_or(s)
}

/// Words that mark a different recording when only one side has them.
const VERSION_WORDS: [&str; 9] = ["live", "remix", "acoustic", "instrumental", "karaoke", "cover", "sped", "slowed", "nightcore"];

fn overlap(a: &[String], b: &[String]) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let hit = a.iter().filter(|w| b.contains(w)).count() as f64;
    // how much of each side the other covers, averaged
    (hit / a.len() as f64 + hit / b.len() as f64) / 2.0
}

/// How well a YouTube Music result fits a Spotify song, 0..1.
pub fn score(s: &SpotSong, t: &Track) -> f64 {
    // titles compared without version notes and with them; the better one counts
    let (st, tt) = (words(base_title(&s.title)), words(base_title(&t.title)));
    let (sall, tall) = (words(&s.title), words(&t.title));
    let same = |a: &[String], b: &[String]| if a == b { 1.0 } else { overlap(a, b) };
    let mut title = same(&st, &tt).max(same(&sall, &tall));
    // "Song (Live)" for "Song": a different recording
    for v in VERSION_WORDS {
        let (a, b) = (sall.iter().any(|w| w == v), tall.iter().any(|w| w == v));
        if a != b {
            title -= 0.35;
        }
    }
    let first = s.artist.split(", ").next().unwrap_or(&s.artist);
    let (sa, ta) = (words(first), words(&t.artist));
    let artist = if !sa.is_empty() && sa.iter().all(|w| ta.contains(w)) { 1.0 } else { overlap(&sa, &ta) };
    let length = match (s.secs, t.secs) {
        (Some(a), Some(b)) => {
            let d = a.abs_diff(b);
            if d <= 3 {
                1.0
            } else if d <= 10 {
                0.7
            } else if d <= 30 {
                0.3
            } else {
                0.0
            }
        }
        _ => 0.6, // unknown: neutral
    };
    let total = (0.45 * title.max(0.0) + 0.3 * artist + 0.25 * length).clamp(0.0, 1.0);
    // a different artist is never a sure pick (covers, "Wedding DJ's" uploads)
    if artist < 1.0 { total.min(SURE - 0.01) } else { total }
}

/// Below this a pick is left out (and listed as "not found").
const MIN_SCORE: f64 = 0.55;
/// At or above this a pick is "sure"; between the two it is "check".
const SURE: f64 = 0.8;

#[derive(Clone, Serialize, Deserialize)]
struct Pick {
    track: Option<Track>,
    score: f64,
}

fn key(s: &SpotSong) -> String {
    format!("{}|{}|{}", s.title.to_lowercase(), s.artist.to_lowercase(), s.secs.unwrap_or(0))
}

/// Find one song: search "title artist", score the results, keep the best. If that
/// isn't a sure pick, search again with the whole title (version notes like "Radio
/// Edit" included) and keep the better of both.
async fn find(yt: &Yt, s: &SpotSong) -> Result<Pick, String> {
    let first = s.artist.split(", ").next().unwrap_or(&s.artist);
    let best_of = |found: Vec<Track>| found.into_iter().map(|t| (score(s, &t), t)).max_by(|a, b| a.0.total_cmp(&b.0));
    let (found, _) = yt.search(&format!("{} {}", base_title(&s.title), first)).await?;
    let mut best = best_of(found);
    let full = s.title.replace(" - ", " ");
    if best.as_ref().is_none_or(|b| b.0 < SURE) && full != base_title(&s.title)
        && let Ok((found, _)) = yt.search(&format!("{full} {first}")).await
            && let Some(b2) = best_of(found)
                && best.as_ref().is_none_or(|b| b2.0 > b.0) {
                    best = Some(b2);
                }
    Ok(match best {
        Some((sc, t)) if sc >= MIN_SCORE => Pick { track: Some(t), score: sc },
        Some((sc, _)) => Pick { track: None, score: sc },
        None => Pick { track: None, score: 0.0 },
    })
}

// ---------------- the run ----------------

fn data_dir() -> PathBuf {
    library::default_path().parent().map(Path::to_path_buf).unwrap_or_else(std::env::temp_dir)
}

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.to_string() }
}

/// `--import-spotify <path> [--dry-run]`. Returns a process exit code.
pub fn run(args: &[String]) -> i32 {
    let Some(path) = args.iter().skip(1).find(|a| !a.starts_with("--")) else {
        println!("Usage: siege-music --import-spotify <Exportify folder/.zip/.csv or Spotify data export folder> [--dry-run]");
        return 2;
    };
    let dry = args.iter().any(|a| a == "--dry-run");
    let lists = match read_export(Path::new(path)) {
        Ok(l) => l,
        Err(e) => {
            println!("{e}");
            return 1;
        }
    };
    let total: usize = lists.iter().map(|l| l.songs.len()).sum();
    if total == 0 {
        println!("No songs found in {path}. Pass an Exportify .zip/.csv folder, or the folder with YourLibrary.json.");
        return 1;
    }
    println!(
        "Found {} lists, {total} songs. Looking each one up on YouTube Music...",
        lists.len()
    );

    // unique songs, looked up 4 at a time; answers cached between runs
    let cache_path = data_dir().join("spotify-import-cache.json");
    let mut cache: HashMap<String, Pick> =
        std::fs::read(&cache_path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let mut todo: Vec<SpotSong> = Vec::new();
    for s in lists.iter().flat_map(|l| &l.songs) {
        if !cache.contains_key(&key(s)) && !todo.iter().any(|t| key(t) == key(s)) {
            todo.push(s.clone());
        }
    }
    if !todo.is_empty() {
        let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(r) => r,
            Err(e) => {
                println!("{e}");
                return 1;
            }
        };
        let n = todo.len();
        let found: Vec<(String, Result<Pick, String>)> = rt.block_on(async move {
            let yt = Yt::new();
            let gate = Arc::new(tokio::sync::Semaphore::new(4));
            let mut set = tokio::task::JoinSet::new();
            for s in todo {
                let (yt, gate) = (yt.clone(), gate.clone());
                set.spawn(async move {
                    let _p = gate.acquire_owned().await;
                    let mut r = find(&yt, &s).await;
                    if r.is_err() {
                        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                        r = find(&yt, &s).await; // one retry (a blip, or "slow down")
                    }
                    (key(&s), r)
                });
            }
            let mut out = Vec::with_capacity(n);
            while let Some(r) = set.join_next().await {
                if let Ok(r) = r {
                    out.push(r);
                    if out.len() % 25 == 0 || out.len() == n {
                        println!("  {}/{n}", out.len());
                    }
                }
            }
            out
        });
        let mut failed = 0;
        for (k, r) in found {
            match r {
                Ok(p) => {
                    cache.insert(k, p);
                }
                Err(_) => failed += 1, // not cached: tried again next run
            }
        }
        if failed > 0 {
            println!("{failed} lookups failed (network/YouTube); run the same command again to retry them.");
        }
        let _ = std::fs::create_dir_all(data_dir());
        let _ = std::fs::write(&cache_path, serde_json::to_vec(&cache).unwrap_or_default());
    }

    // put them in the library + write the report
    let mut lib = if dry { Library::default() } else { Library::load() };
    let mut report = String::from(
        "list,position,spotify_title,spotify_artist,spotify_album,spotify_secs,youtube_id,youtube_title,youtube_artist,youtube_secs,score,verdict\n",
    );
    let (mut sure, mut check, mut missing) = (0, 0, 0);
    for l in &lists {
        let list_name = l.name.clone().unwrap_or_else(|| "Liked songs".into());
        let mut picked: Vec<Track> = Vec::new();
        for (i, s) in l.songs.iter().enumerate() {
            let p = cache.get(&key(s));
            let verdict = match p {
                Some(Pick { track: Some(_), score }) if *score >= SURE => "sure",
                Some(Pick { track: Some(_), .. }) => "check",
                Some(_) => "not found",
                None => "lookup failed",
            };
            match verdict {
                "sure" => sure += 1,
                "check" => check += 1,
                _ => missing += 1,
            }
            let t = p.and_then(|p| p.track.as_ref());
            if let Some(t) = t
                && !picked.iter().any(|x| x.id == t.id) {
                    picked.push(t.clone());
                }
            let cols = [
                csv_field(&list_name),
                (i + 1).to_string(),
                csv_field(&s.title),
                csv_field(&s.artist),
                csv_field(&s.album),
                s.secs.map(|x| x.to_string()).unwrap_or_default(),
                t.map(|t| t.id.clone()).unwrap_or_default(),
                csv_field(t.map(|t| t.title.as_str()).unwrap_or("")),
                csv_field(t.map(|t| t.artist.as_str()).unwrap_or("")),
                t.and_then(|t| t.secs).map(|x| x.to_string()).unwrap_or_default(),
                format!("{:.2}", p.map(|p| p.score).unwrap_or(0.0)),
                verdict.to_string(),
            ];
            report.push_str(&cols.join(","));
            report.push('\n');
        }
        match &l.name {
            None => {
                // Spotify order (newest first), then what was liked here already
                let mut liked = picked;
                liked.extend(lib.liked.iter().cloned());
                let mut seen = std::collections::HashSet::new();
                liked.retain(|t| seen.insert(t.id.clone()));
                lib.liked = liked;
            }
            Some(name) => {
                let i = match lib.playlists.iter().position(|p| p.name == *name) {
                    Some(i) => i,
                    None => lib.create(name),
                };
                for t in picked {
                    lib.add(i, t);
                }
            }
        }
    }
    let report_path = data_dir().join("spotify-import-report.csv");
    let _ = std::fs::create_dir_all(data_dir());
    let _ = std::fs::write(&report_path, report);
    if !dry
        && let Err(e) = lib.save() {
            println!("{e}");
            return 1;
        }
    println!(
        "Done: {sure} sure, {check} worth a check, {missing} not found (of {total}).{}",
        if dry { " Dry run: nothing saved." } else { "" }
    );
    println!("Report: {}", report_path.display());
    0
}


#[cfg(test)]
mod tests {
    use super::*;

    fn yt(title: &str, artist: &str, secs: u32) -> Track {
        Track { id: "x".into(), title: title.into(), artist: artist.into(), album: String::new(), secs: Some(secs), artist_id: None, album_id: None }
    }
    fn sp(title: &str, artist: &str, secs: Option<u32>) -> SpotSong {
        SpotSong { title: title.into(), artist: artist.into(), album: String::new(), secs }
    }

    #[test]
    fn drops_featured_artists() {
        let w = |s: &str| words(s).join(" ");
        assert_eq!(w("Get Lucky (feat. Pharrell Williams and Nile Rodgers)"), "get lucky");
        assert_eq!(w("Get Lucky (Radio Edit - feat. Pharrell Williams)"), "get lucky radio edit");
        assert_eq!(w("Swimming Pools ft. Kendrick"), "swimming pools");
        assert_eq!(w("Left Foot"), "left foot"); // "ft" inside a word stays
    }

    #[test]
    fn csv_quotes_commas_and_lines() {
        let rows = parse_csv("a,b\r\n\"x, y\",\"say \"\"hi\"\"\nthere\"\n");
        assert_eq!(rows, vec![vec!["a", "b"], vec!["x, y", "say \"hi\"\nthere"]]);
    }

    #[test]
    fn reads_exportify() {
        let csv = "\u{feff}Track URI,Track Name,Artist Name(s),Album Name,Duration (ms)\nspotify:track:1,One More Time,Daft Punk,Discovery,320357\n,,,,\n";
        let songs = parse_exportify(csv.trim_start_matches('\u{feff}')).unwrap();
        assert_eq!(songs, vec![sp("One More Time", "Daft Punk", Some(320)).with_album("Discovery")]);
    }

    #[test]
    fn reads_spotify_json() {
        let lib = r#"{"tracks":[{"artist":"Daft Punk","album":"Discovery","track":"Digital Love","uri":"spotify:track:2"}],"albums":[]}"#;
        assert_eq!(parse_your_library(lib).unwrap().songs[0].title, "Digital Love");
        let pl = r#"{"playlists":[{"name":"Gym","items":[{"track":{"trackName":"Stronger","artistName":"Kanye West","albumName":"Graduation","trackUri":"u"},"episode":null},{"track":null,"episode":{"episodeName":"pod"}}]}]}"#;
        let l = parse_playlists_json(pl).unwrap();
        assert_eq!((l[0].name.as_deref(), l[0].songs.len()), (Some("Gym"), 1));
    }

    #[test]
    fn scores_pick_the_right_recording() {
        let s = sp("Get Lucky (feat. Pharrell Williams & Nile Rodgers) - Radio Edit", "Daft Punk, Pharrell Williams", Some(248));
        let right = score(&s, &yt("Get Lucky (Radio Edit) (feat. Pharrell Williams and Nile Rodgers)", "Daft Punk, Pharrell Williams", 248));
        let live = score(&s, &yt("Get Lucky (Live)", "Daft Punk", 300));
        let other = score(&s, &yt("Lucky", "Britney Spears", 205));
        assert!(right >= SURE, "right {right}");
        assert!(live < right && live < SURE, "live {live}");
        assert!(other < MIN_SCORE, "other {other}");
        // same song by someone else: at most "check"
        assert!(score(&sp("Cha Cha Slide", "DJ Casper", Some(222)), &yt("Cha Cha Slide", "Wedding DJ's", 223)) < SURE);
        // remaster note on Spotify only
        assert!(score(&sp("Dreams - 2004 Remaster", "Fleetwood Mac", Some(257)), &yt("Dreams", "Fleetwood Mac", 258)) >= SURE);
    }

    impl SpotSong {
        fn with_album(mut self, a: &str) -> Self {
            self.album = a.into();
            self
        }
    }
}
