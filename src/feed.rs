//! The Home feed, like YouTube's: a grid of cards made from what you play (mixes of
//! your recent songs, songs like them, songs to play again) and YouTube Music's own
//! public home page (no sign-in), which also brings the mood chips (Relax, Workout...)
//! and more rows as you scroll.
//!
//! The home page is asked for directly from YouTube Music's web API (`browse`
//! `FEmusic_home`, the WEB_REMIX client), like `yt::player_visionos` does for streams.
//! The answer's visitor id goes with each "more" request: YouTube ties the next page
//! to it.
use std::collections::HashSet;

use serde_json::Value;

use crate::yt::{Item, Kind, Track};

// When YouTube changes something, these two lines are what usually needs updating.
const WEB_REMIX_VERSION: &str = "1.20241127.01.00";
const WEB_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// A song on YouTube Music's home, with its line of numbers ("391M plays").
#[derive(Clone, Debug)]
pub struct Song {
    pub track: Track,
    pub meta: String,
}

/// One row of YouTube Music's home: songs, or albums / playlists / artists.
#[derive(Clone, Debug, Default)]
pub struct Section {
    pub title: String,
    pub songs: Vec<Song>,
    pub items: Vec<Item>,
}

/// A mood chip on YouTube Music's home (Relax, Workout...): its own home page.
#[derive(Clone, Debug, PartialEq)]
pub struct Mood {
    pub name: String,
    pub params: String,
}

/// One page of YouTube Music's home.
#[derive(Clone, Debug, Default)]
pub struct Home {
    pub moods: Vec<Mood>,
    pub sections: Vec<Section>,
    /// The next page: (continuation token, visitor id).
    pub next: Option<(String, String)>,
}

/// YouTube Music's home (`params`: a mood chip's), or its next page.
pub async fn home(http: &reqwest::Client, params: Option<&str>, next: Option<(&str, &str)>) -> Result<Home, String> {
    let visitor = next.map(|n| n.1).unwrap_or("");
    let mut client = serde_json::json!({ "clientName": "WEB_REMIX", "clientVersion": WEB_REMIX_VERSION, "hl": "en", "gl": "US" });
    if !visitor.is_empty() {
        client["visitorData"] = visitor.into();
    }
    let mut body = serde_json::json!({ "context": { "client": client } });
    match next {
        Some((token, _)) => body["continuation"] = token.into(),
        None => {
            body["browseId"] = "FEmusic_home".into();
            if let Some(p) = params {
                body["params"] = p.into();
            }
        }
    }
    let mut req = http
        .post("https://music.youtube.com/youtubei/v1/browse?prettyPrint=false")
        .header("User-Agent", WEB_UA)
        .header("Origin", "https://music.youtube.com")
        .header("X-YouTube-Client-Name", "67")
        .header("X-YouTube-Client-Version", WEB_REMIX_VERSION)
        .json(&body);
    if !visitor.is_empty() {
        req = req.header("X-Goog-Visitor-Id", visitor);
    }
    let r = req.send().await.map_err(|_| "No internet connection (or YouTube can't be reached).".to_string())?;
    if !r.status().is_success() {
        return Err(format!("YouTube answered with error {}.", r.status().as_u16()));
    }
    let v: Value = r.json().await.map_err(|_| "YouTube sent an answer we couldn't read.".to_string())?;
    Ok(parse_home(&v, visitor))
}

/// Read a home answer (the first page or a "more" page). `visitor`: the one the
/// request was made with (a first page brings its own).
pub fn parse_home(v: &Value, visitor: &str) -> Home {
    let first = &v["contents"]["singleColumnBrowseResultsRenderer"]["tabs"][0]["tabRenderer"]["content"]["sectionListRenderer"];
    let more = &v["continuationContents"]["sectionListContinuation"];
    let list = if first.is_object() { first } else { more };
    let visitor = v["responseContext"]["visitorData"].as_str().map(url_decode).filter(|s| !s.is_empty()).unwrap_or_else(|| visitor.to_string());
    let moods = list["header"]["chipCloudRenderer"]["chips"]
        .as_array()
        .map(|chips| {
            chips
                .iter()
                .filter_map(|c| {
                    let c = &c["chipCloudChipRenderer"];
                    let name = text(&c["text"]);
                    let params = c["navigationEndpoint"]["browseEndpoint"]["params"].as_str()?.to_string();
                    // podcasts aren't music
                    (!name.is_empty() && name != "Podcasts").then_some(Mood { name, params })
                })
                .collect()
        })
        .unwrap_or_default();
    let sections = list["contents"]
        .as_array()
        .map(|secs| secs.iter().filter_map(section).filter(|s| !s.songs.is_empty() || !s.items.is_empty()).collect())
        .unwrap_or_default();
    let next = list["continuations"][0]["nextContinuationData"]["continuation"].as_str().map(|t| (url_decode(t), visitor.clone()));
    Home { moods, sections, next }
}

fn section(s: &Value) -> Option<Section> {
    let r = s.get("musicCarouselShelfRenderer").or_else(|| s.get("musicImmersiveCarouselShelfRenderer"))?;
    let h = &r["header"];
    let title = text(&h["musicCarouselShelfBasicHeaderRenderer"]["title"]);
    let title = if title.is_empty() { text(&h["musicImmersiveCarouselShelfBasicHeaderRenderer"]["title"]) } else { title };
    let mut sec = Section { title, ..Default::default() };
    for it in r["contents"].as_array()? {
        if let Some(x) = it.get("musicResponsiveListItemRenderer") {
            sec.songs.extend(list_song(x));
        } else if let Some(x) = it.get("musicTwoRowItemRenderer") {
            match two_row(x) {
                Some(Either::Song(s)) => sec.songs.push(s),
                Some(Either::Item(i)) => sec.items.push(i),
                None => {}
            }
        }
    }
    Some(sec)
}

enum Either {
    Song(Song),
    Item(Item),
}

/// A song row ("Quick picks", "Trending songs"): title / artists • plays / album.
fn list_song(x: &Value) -> Option<Song> {
    let cols = x["flexColumns"].as_array()?;
    let col = |i: usize| &cols.get(i).unwrap_or(&Value::Null)["musicResponsiveListItemFlexColumnRenderer"]["text"]["runs"];
    let id = x["playlistItemData"]["videoId"].as_str().or_else(|| col(0)[0]["navigationEndpoint"]["watchEndpoint"]["videoId"].as_str())?.to_string();
    let title = runs_text(col(0));
    let (artist, artist_id, meta) = byline(col(1));
    let album_run = col(2).as_array().and_then(|r| r.first());
    let album = album_run.and_then(|r| r["text"].as_str()).unwrap_or_default().to_string();
    let album_id = album_run.and_then(|r| r["navigationEndpoint"]["browseEndpoint"]["browseId"].as_str()).map(str::to_string);
    let secs = x["fixedColumns"][0]["musicResponsiveListItemFixedColumnRenderer"]["text"]["runs"][0]["text"].as_str().and_then(parse_secs);
    Some(Song { track: Track { id, title, artist, album, secs, artist_id, album_id }, meta })
}

/// A card: an album, playlist or artist to open, or a video to play.
fn two_row(x: &Value) -> Option<Either> {
    let title = text(&x["title"]);
    let nav = &x["navigationEndpoint"];
    if let Some(id) = nav["watchEndpoint"]["videoId"].as_str() {
        let (artist, artist_id, meta) = byline(&x["subtitle"]["runs"]);
        let track = Track { id: id.to_string(), title, artist, album: String::new(), secs: None, artist_id, album_id: None };
        return Some(Either::Song(Song { track, meta }));
    }
    let b = &nav["browseEndpoint"];
    let id = b["browseId"].as_str()?;
    let kind = match b["browseEndpointContextSupportedConfigs"]["browseEndpointContextMusicConfig"]["pageType"].as_str()? {
        "MUSIC_PAGE_TYPE_ALBUM" => Kind::Album,
        "MUSIC_PAGE_TYPE_PLAYLIST" => Kind::Playlist,
        "MUSIC_PAGE_TYPE_ARTIST" => Kind::Artist,
        _ => return None, // podcasts, audiobooks
    };
    let id = if kind == Kind::Playlist { id.strip_prefix("VL").unwrap_or(id) } else { id };
    let thumbs = &x["thumbnailRenderer"]["musicThumbnailRenderer"]["thumbnail"]["thumbnails"];
    let thumb = thumbs.as_array().and_then(|t| t.last()).and_then(|t| t["url"].as_str()).map(|u| sized(u, 320)).unwrap_or_default();
    Some(Either::Item(Item { kind, id: id.to_string(), title, sub: text(&x["subtitle"]), thumb }))
}

/// "Artist, Artist • 12M plays": the artists (and the first one's id), and the rest.
fn byline(runs: &Value) -> (String, Option<String>, String) {
    let Some(runs) = runs.as_array() else { return Default::default() };
    let mut artist = String::new();
    let mut id = None;
    let mut meta = String::new();
    let mut in_meta = false;
    for r in runs {
        let t = r["text"].as_str().unwrap_or_default();
        if t.trim() == "\u{2022}" {
            in_meta = !artist.is_empty();
            if in_meta && !meta.is_empty() {
                meta.push_str(" \u{2022} ");
            }
            continue;
        }
        let browse = &r["navigationEndpoint"]["browseEndpoint"];
        let is_artist = browse["browseEndpointContextSupportedConfigs"]["browseEndpointContextMusicConfig"]["pageType"].as_str() == Some("MUSIC_PAGE_TYPE_ARTIST");
        if in_meta {
            meta.push_str(t);
        } else {
            if is_artist && id.is_none() {
                id = browse["browseId"].as_str().map(str::to_string);
            }
            artist.push_str(t);
        }
    }
    // "Song • Artist" (a video card): the kind word isn't the artist
    for kind in ["Song", "Video", "Single", "EP", "Album"] {
        if artist == kind && !meta.is_empty() {
            let rest = std::mem::take(&mut meta);
            match rest.split_once(" \u{2022} ") {
                Some((a, m)) => {
                    artist = a.to_string();
                    meta = m.to_string();
                }
                None => artist = rest,
            }
            break;
        }
    }
    (artist.trim().to_string(), id, meta.trim().to_string())
}

fn runs_text(runs: &Value) -> String {
    runs.as_array().map(|r| r.iter().filter_map(|x| x["text"].as_str()).collect::<String>()).unwrap_or_default()
}

fn text(v: &Value) -> String {
    runs_text(&v["runs"])
}

fn parse_secs(s: &str) -> Option<u32> {
    s.split(':').try_fold(0u32, |acc, p| p.trim().parse::<u32>().ok().map(|n| acc * 60 + n))
}

fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(x) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or(""), 16)
        {
            out.push(x);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// Ask Google's picture server for a picture `px` wide (keeping its shape), as JPEG:
/// big enough for a card, no bigger.
pub fn sized(url: &str, px: u32) -> String {
    if !url.contains("googleusercontent.com/") {
        return url.to_string();
    }
    let Some(eq) = url.rfind('=') else { return url.to_string() };
    let (base, opts) = (&url[..eq], &url[eq + 1..]);
    let num = |p: &str, c: char| p.strip_prefix(c).and_then(|n| n.parse::<u32>().ok());
    let w = opts.split('-').find_map(|p| num(p, 'w'));
    let h = opts.split('-').find_map(|p| num(p, 'h'));
    let (nw, nh) = match (w, h) {
        (Some(w), Some(h)) if w > 0 => (px, (h as u64 * px as u64 / w as u64) as u32),
        _ => (px, px),
    };
    format!("{base}=w{nw}-h{nh}-l90-rj")
}

// ---------- the feed: what Home shows ----------

/// What a card does when clicked.
#[derive(Clone, Debug, PartialEq)]
pub enum Play {
    /// Play this song (and its mix).
    Song(Track),
    /// A mix made from this song.
    Mix(Track),
    /// Open an album / playlist / artist.
    Open(Kind, String),
}

/// Where a card came from (what the chips filter on).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum From {
    Mix,
    /// You played it (history, liked songs).
    Again,
    /// Like something you played.
    Related,
    /// YouTube Music's home.
    Home,
    Charts,
}

#[derive(Clone, Debug)]
pub struct Card {
    pub play: Play,
    pub title: String,
    pub channel: String,
    pub meta: String,
    /// Picture URL (16:9 video thumbnail, or a square cover).
    pub thumb: String,
    pub secs: Option<u32>,
    pub from: From,
}

impl Card {
    pub fn song(t: &Track, meta: &str, from: From) -> Card {
        Card { play: Play::Song(t.clone()), title: t.title.clone(), channel: t.artist.clone(), meta: meta.to_string(), thumb: crate::art::video_thumb(&t.id), secs: t.secs, from }
    }

    /// "Mix - <song>", like YouTube's mix cards; the channel line names the artists in it.
    pub fn mix(seed: &Track, like: &[Track]) -> Card {
        let mut names: Vec<&str> = Vec::new();
        for a in std::iter::once(seed.artist.as_str()).chain(like.iter().map(|t| t.artist.as_str())) {
            let a = a.split(", ").next().unwrap_or(a);
            if !a.is_empty() && !names.contains(&a) && names.len() < 3 {
                names.push(a);
            }
        }
        let channel = if names.is_empty() { String::new() } else { format!("{} and more", names.join(", ")) };
        Card { play: Play::Mix(seed.clone()), title: format!("Mix - {}", seed.title), channel, meta: String::new(), thumb: crate::art::video_thumb(&seed.id), secs: None, from: From::Mix }
    }

    pub fn item(it: &Item, from: From) -> Card {
        Card { play: Play::Open(it.kind, it.id.clone()), title: it.title.clone(), channel: it.sub.clone(), meta: String::new(), thumb: it.thumb.clone(), secs: None, from }
    }

    /// What makes two cards the same (one song, one mix seed, one page).
    fn key(&self) -> String {
        match &self.play {
            Play::Song(t) => format!("s:{}", t.id),
            Play::Mix(t) => format!("m:{}", t.id),
            Play::Open(_, id) => format!("o:{id}"),
        }
    }
}

/// What Home is made from.
#[derive(Default)]
pub struct Inputs<'a> {
    /// Recently played, newest first.
    pub history: &'a [Track],
    pub liked: &'a [Track],
    /// Songs like each seed (in `seeds` order).
    pub related: Vec<&'a [Track]>,
    /// YouTube Music's home rows.
    pub home: &'a [Section],
    /// The charts' songs.
    pub charts: &'a [Track],
}

/// The songs Home builds mixes and "more like this" from: recent songs, one per artist,
/// then (little or nothing played yet) the charts' top songs.
pub fn seeds(history: &[Track], charts: &[Track], n: usize) -> Vec<Track> {
    let mut out: Vec<Track> = Vec::new();
    for t in history.iter().chain(charts) {
        if out.len() >= n {
            break;
        }
        if !out.iter().any(|s| s.id == t.id || (!s.artist.is_empty() && s.artist == t.artist)) {
            out.push(t.clone());
        }
    }
    out
}

/// The grid of cards: mixes, songs like yours, songs to play again, YouTube Music's
/// picks and the charts, taken in turn so every row is a mix of them (like YouTube's
/// home), each song once.
pub fn compose(inp: &Inputs, seeds: &[Track]) -> Vec<Card> {
    let heard: HashSet<&str> = inp.history.iter().map(|t| t.id.as_str()).collect();
    let mixes: Vec<Card> = seeds.iter().enumerate().map(|(i, s)| Card::mix(s, inp.related.get(i).copied().unwrap_or(&[]))).collect();
    // songs like each seed, taken across seeds in turn
    let mut related = Vec::new();
    let longest = inp.related.iter().map(|r| r.len()).max().unwrap_or(0);
    for k in 0..longest {
        for r in &inp.related {
            if let Some(t) = r.get(k).filter(|t| !heard.contains(t.id.as_str())) {
                related.push(Card::song(t, &t.album, From::Related));
            }
        }
    }
    let again: Vec<Card> = inp.history.iter().skip(1).chain(inp.liked.iter()).take(40).map(|t| Card::song(t, &t.album, From::Again)).collect();
    let home: Vec<Card> = inp.home.iter().flat_map(|s| s.songs.iter()).map(|s| Card::song(&s.track, if s.track.album.is_empty() { &s.meta } else { &s.track.album }, From::Home)).collect();
    let charts: Vec<Card> = inp.charts.iter().map(|t| Card::song(t, &t.album, From::Charts)).collect();

    // one turn: which stream gives the next card
    let turn = [From::Mix, From::Related, From::Home, From::Related, From::Again, From::Charts, From::Related, From::Home];
    let mut streams = [mixes.into_iter(), related.into_iter(), again.into_iter(), home.into_iter(), charts.into_iter()];
    let idx = |f: From| match f {
        From::Mix => 0,
        From::Related => 1,
        From::Again => 2,
        From::Home => 3,
        From::Charts => 4,
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    loop {
        let mut any = false;
        for f in turn {
            // an empty stream gives its turn to the next one that has cards
            let mut pick = None;
            for j in 0..streams.len() {
                let s = (idx(f) + j) % streams.len();
                for c in streams[s].by_ref() {
                    if seen.insert(c.key()) {
                        pick = Some(c);
                        break;
                    }
                }
                if pick.is_some() {
                    break;
                }
            }
            if let Some(c) = pick {
                out.push(c);
                any = true;
            }
        }
        if !any {
            return out;
        }
    }
}

/// A chip above Home: what the grid shows.
#[derive(Clone, Debug, PartialEq)]
pub enum Chip {
    All,
    Mixes,
    /// Songs you played.
    Again,
    /// Songs you haven't played.
    New,
    /// One artist you play.
    Artist(String),
    /// A YouTube Music mood (its own page of rows).
    Mood(Mood),
}

impl Chip {
    pub fn label(&self) -> &str {
        match self {
            Chip::All => "All",
            Chip::Mixes => "Mixes",
            Chip::Again => "Listen again",
            Chip::New => "New to you",
            Chip::Artist(a) => a,
            Chip::Mood(m) => &m.name,
        }
    }
}

/// Does `c` show under `chip`? (`heard`: ids of songs you played. A mood's cards are a
/// list of their own: all of them show.)
pub fn keep(c: &Card, chip: &Chip, heard: &HashSet<String>) -> bool {
    let song_id = match &c.play {
        Play::Song(t) | Play::Mix(t) => Some(t.id.as_str()),
        Play::Open(..) => None,
    };
    match chip {
        Chip::All | Chip::Mood(_) => true,
        Chip::Mixes => c.from == From::Mix || matches!(&c.play, Play::Open(Kind::Playlist, id) if crate::yt::is_mix(id)),
        Chip::Again => matches!(c.play, Play::Song(_)) && song_id.is_some_and(|id| heard.contains(id)),
        Chip::New => matches!(c.play, Play::Song(_)) && song_id.is_some_and(|id| !heard.contains(id)),
        Chip::Artist(a) => {
            let a = a.to_lowercase();
            c.channel.to_lowercase().split(", ").any(|x| x == a) || c.channel.to_lowercase().starts_with(&a)
        }
    }
}

/// The chips for Home: All, Mixes, then (once you've played songs) Listen again,
/// New to you and the artists you play most, then YouTube Music's moods.
pub fn chips(history: &[Track], moods: &[Mood]) -> Vec<Chip> {
    let mut out = vec![Chip::All, Chip::Mixes];
    if !history.is_empty() {
        out.push(Chip::Again);
        out.push(Chip::New);
        let mut counts: Vec<(String, usize)> = Vec::new();
        for t in history {
            let a = t.artist.split(", ").next().unwrap_or("").trim();
            if a.is_empty() {
                continue;
            }
            match counts.iter_mut().find(|(n, _)| n == a) {
                Some((_, c)) => *c += 1,
                None => counts.push((a.to_string(), 1)),
            }
        }
        // most played first; ties keep the most recent first (stable sort)
        counts.sort_by_key(|x| std::cmp::Reverse(x.1));
        out.extend(counts.into_iter().take(4).map(|(a, _)| Chip::Artist(a)));
    }
    out.extend(moods.iter().cloned().map(Chip::Mood));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tr(id: &str, artist: &str) -> Track {
        Track { id: id.into(), title: id.to_uppercase(), artist: artist.into(), album: String::new(), secs: None, artist_id: None, album_id: None }
    }

    #[test]
    fn reads_the_home_page() {
        let v: Value = serde_json::from_str(include_str!("testdata/ytm_home.json")).unwrap();
        let h = parse_home(&v, "");
        // chips: Podcasts left out
        assert!(!h.moods.is_empty() && h.moods.iter().all(|m| m.name != "Podcasts" && !m.params.is_empty()), "{:?}", h.moods);
        assert_eq!(h.moods[0].name, "Relax");
        assert_eq!(h.sections.len(), 2, "{:?}", h.sections.iter().map(|s| &s.title).collect::<Vec<_>>());
        let pl = &h.sections[0].items[0];
        assert_eq!((pl.kind, pl.title.as_str()), (Kind::Playlist, "R&B Hits 2026"));
        assert!(!pl.id.starts_with("VL"), "{}", pl.id);
        assert!(pl.thumb.contains("=w320-h320-l90-rj"), "{}", pl.thumb);
        let (tok, vd) = h.next.expect("a next page");
        assert!(!tok.contains('%') && !tok.is_empty());
        assert!(!vd.is_empty() && !vd.contains('%'), "{vd}");
    }

    #[test]
    fn reads_more_rows() {
        let v: Value = serde_json::from_str(include_str!("testdata/ytm_home_more.json")).unwrap();
        let h = parse_home(&v, "VISITOR");
        assert!(h.next.is_none());
        let titles: Vec<&str> = h.sections.iter().map(|s| s.title.as_str()).collect();
        // podcasts left out: their row is empty and dropped
        assert_eq!(titles, ["New releases", "Trending songs for you"]);
        let album = &h.sections[0].items[0];
        assert_eq!(album.kind, Kind::Album);
        assert!(album.id.starts_with("MPREb_"));
        let s = &h.sections[1].songs[0];
        assert_eq!(s.track.artist, "Anuel AA");
        assert_eq!(s.meta, "12M plays");
        assert!(s.track.artist_id.as_deref().is_some_and(|a| a.starts_with("UC")));
        assert!(s.track.album_id.as_deref().is_some_and(|a| a.starts_with("MPREb_")));
        assert_eq!(s.track.id.len(), 11);
    }

    #[test]
    fn sizes_google_pictures() {
        assert_eq!(sized("https://yt3.googleusercontent.com/abc=w226-h226-l90-rj", 320), "https://yt3.googleusercontent.com/abc=w320-h320-l90-rj");
        assert_eq!(sized("https://lh3.googleusercontent.com/x=w1440-h600-p-l90-rj", 960), "https://lh3.googleusercontent.com/x=w960-h400-l90-rj");
        assert_eq!(sized("https://i.ytimg.com/vi/x/mqdefault.jpg", 320), "https://i.ytimg.com/vi/x/mqdefault.jpg");
    }

    #[test]
    fn bylines() {
        let v: Value = serde_json::json!([{ "text": "Song" }, { "text": " \u{2022} " }, { "text": "Daft Punk" }, { "text": " \u{2022} " }, { "text": "1.2B views" }]);
        assert_eq!(byline(&v), ("Daft Punk".to_string(), None, "1.2B views".to_string()));
        assert_eq!(parse_secs("3:45"), Some(225));
        assert_eq!(parse_secs("1:02:03"), Some(3723));
        assert_eq!(url_decode("ab%3D%3D"), "ab==");
    }

    #[test]
    fn seeds_one_per_artist_or_the_charts() {
        let h = [tr("a", "X"), tr("b", "X"), tr("c", "Y")];
        assert_eq!(seeds(&h, &[tr("z", "Z")], 5).iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["a", "c", "z"]);
        assert_eq!(seeds(&h, &[tr("z", "Z")], 2).iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["a", "c"]);
        assert_eq!(seeds(&[], &[tr("z", "Z"), tr("y", "Y")], 1).len(), 1);
    }

    #[test]
    fn compose_mixes_streams_and_dedupes() {
        let history = [tr("a", "X"), tr("b", "Y")];
        let rel_a = [tr("r1", "X"), tr("b", "Y"), tr("r2", "Q")];
        let home = [Section { title: "Quick picks".into(), songs: vec![Song { track: tr("h1", "H"), meta: "1M plays".into() }, Song { track: tr("r1", "X"), meta: String::new() }], items: Vec::new() }];
        let charts = [tr("c1", "C")];
        let seeds = seeds(&history, &charts, 4);
        let inp = Inputs { history: &history, liked: &[], related: vec![&rel_a, &[]], home: &home, charts: &charts };
        let cards = compose(&inp, &seeds);
        let keys: Vec<String> = cards.iter().map(|c| c.key()).collect();
        // first a mix, then songs like yours, YouTube Music's picks...
        assert_eq!(keys[0], "m:a");
        assert_eq!(keys[1], "s:r1");
        assert_eq!(keys[2], "s:h1");
        // each card once; a song you played isn't offered as "like yours"
        let uniq: HashSet<&String> = keys.iter().collect();
        assert_eq!(uniq.len(), keys.len());
        assert!(cards.iter().filter(|c| c.from == From::Related).all(|c| c.title != "B"));
        assert!(keys.contains(&"m:b".to_string()) && keys.contains(&"s:c1".to_string()) && keys.contains(&"s:r2".to_string()));
        // the mix names the artists in it
        assert_eq!(cards[0].channel, "X, Y, Q and more");
        assert_eq!(cards[0].title, "Mix - A");
    }

    #[test]
    fn chips_filter_the_grid() {
        let history = [tr("a", "Daft Punk"), tr("b", "Justice"), tr("c", "Daft Punk")];
        let moods = [Mood { name: "Relax".into(), params: "p".into() }];
        let chips = chips(&history, &moods);
        let labels: Vec<&str> = chips.iter().map(|c| c.label()).collect();
        assert_eq!(labels, ["All", "Mixes", "Listen again", "New to you", "Daft Punk", "Justice", "Relax"]);
        assert_eq!(super::chips(&[], &moods).iter().map(|c| c.label()).collect::<Vec<_>>(), ["All", "Mixes", "Relax"]);

        let heard: HashSet<String> = history.iter().map(|t| t.id.clone()).collect();
        let mix = Card::mix(&history[0], &[]);
        let again = Card::song(&history[1], "", From::Again);
        let fresh = Card::song(&tr("n", "Daft Punk, Pharrell"), "", From::Related);
        let pl = Card::item(&Item { kind: Kind::Playlist, id: "RDCLAKxyz".into(), title: "Mix".into(), sub: String::new(), thumb: String::new() }, From::Home);
        let album = Card::item(&Item { kind: Kind::Album, id: "MPREb_1".into(), title: "A".into(), sub: "Album".into(), thumb: String::new() }, From::Home);
        let all = [&mix, &again, &fresh, &pl, &album];
        let shown = |chip: &Chip| all.iter().filter(|c| keep(c, chip, &heard)).map(|c| c.title.clone()).collect::<Vec<_>>();
        assert_eq!(shown(&Chip::All).len(), 5);
        assert_eq!(shown(&Chip::Mixes), ["Mix - A", "Mix"]);
        assert_eq!(shown(&Chip::Again), ["B"]);
        assert_eq!(shown(&Chip::New), ["N"]);
        assert_eq!(shown(&Chip::Artist("Daft Punk".into())), ["Mix - A", "N"]);
    }
}
