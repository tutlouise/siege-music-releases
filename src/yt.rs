//! YouTube Music, through its own public API (rustypipe = Innertube, like NewPipe).
//! No sign-in, no browser, no ads: search, suggestions, albums / artists / playlists,
//! up-next radio and a song's audio-only stream.
use std::sync::Arc;

use rustypipe::client::RustyPipe;
use rustypipe::error::{Error, ExtractionError, UnavailabilityReason};
use rustypipe::model::{AlbumItem, AlbumType, ArtistId, ArtistItem, MusicPlaylistItem, Thumbnail, TrackItem, VideoItem};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: String,
    pub title: String,
    pub artist: String,
    #[serde(default)]
    pub album: String,
    pub secs: Option<u32>,
    /// For "Go to artist" / "Go to album".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_id: Option<String>,
}

/// The picture to show for a list of thumbnails: the smallest that is at least
/// `min` pixels wide (sharp enough, cheap to fetch), else the largest.
pub fn pick_thumb(v: &[Thumbnail], min: u32) -> String {
    let url = v
        .iter()
        .filter(|t| t.width >= min)
        .min_by_key(|t| t.width)
        .or_else(|| v.iter().max_by_key(|t| t.width))
        .map(|t| t.url.clone())
        .unwrap_or_default();
    as_jpeg(url)
}

/// Google's picture server sends some covers as PNG; "-rj" asks it for JPEG (all the
/// player decodes, and smaller).
fn as_jpeg(mut url: String) -> String {
    if url.contains("googleusercontent.com/") && url.contains('=') && !url.contains("-rj") {
        url.push_str("-rj");
    }
    url
}

fn names(a: &[ArtistId]) -> String {
    a.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", ")
}

impl Track {
    fn from_item(t: &TrackItem) -> Track {
        Track {
            id: t.id.clone(),
            title: t.name.clone(),
            artist: names(&t.artists),
            album: t.album.as_ref().map(|a| a.name.clone()).unwrap_or_default(),
            secs: t.duration,
            artist_id: t.artists.iter().find_map(|a| a.id.clone()),
            album_id: t.album.as_ref().map(|a| a.id.clone()),
        }
    }
}

/// What kind of non-song result: an album, an artist or a playlist.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Album,
    Artist,
    Playlist,
}

/// A search result that opens a page of songs.
#[derive(Clone, Debug)]
pub struct Item {
    pub kind: Kind,
    pub id: String,
    pub title: String,
    pub sub: String,
    /// Cover / avatar picture URL (may be empty).
    pub thumb: String,
}

fn album_item(a: &AlbumItem) -> Item {
    let kind = match a.album_type {
        AlbumType::Single => "Single",
        AlbumType::Ep => "EP",
        _ => "Album",
    };
    let mut sub = format!("{kind} · {}", names(&a.artists));
    if let Some(y) = a.year {
        sub = format!("{sub} · {y}");
    }
    Item { kind: Kind::Album, id: a.id.clone(), title: a.name.clone(), sub, thumb: pick_thumb(&a.cover, 200) }
}

fn artist_item(a: &ArtistItem) -> Item {
    Item {
        kind: Kind::Artist,
        sub: match a.subscriber_count {
            Some(n) if n >= 1_000_000 => format!("Artist · {:.1}M subscribers", n as f64 / 1e6),
            Some(n) if n >= 1_000 => format!("Artist · {}K subscribers", n / 1000),
            _ => "Artist".into(),
        },
        thumb: pick_thumb(&a.avatar, 200),
        id: a.id.clone(),
        title: a.name.clone(),
    }
}

fn playlist_item(p: &MusicPlaylistItem) -> Item {
    let mut sub = "Playlist".to_string();
    if let Some(c) = &p.channel {
        sub = format!("{sub} · {}", c.name);
    }
    if let Some(n) = p.track_count {
        sub = format!("{sub} · {n} songs");
    }
    Item { kind: Kind::Playlist, thumb: pick_thumb(&p.thumbnail, 200), id: p.id.clone(), title: p.name.clone(), sub }
}

/// A row on Home / Explore: songs to play, or albums / artists / playlists to open.
#[derive(Clone, Debug, Default)]
pub struct Shelf {
    pub title: String,
    pub tracks: Vec<Track>,
    pub items: Vec<Item>,
}

impl Shelf {
    fn songs(title: &str, t: &[TrackItem]) -> Shelf {
        Shelf { title: title.into(), tracks: t.iter().map(Track::from_item).collect(), items: Vec::new() }
    }
    fn things(title: &str, items: Vec<Item>) -> Shelf {
        Shelf { title: title.into(), tracks: Vec::new(), items }
    }
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty() && self.items.is_empty()
    }
}

/// A mood or genre on YouTube Music's Explore page.
#[derive(Clone, Debug)]
pub struct Genre {
    pub id: String,
    pub name: String,
    pub mood: bool,
    /// 0xRRGGBB
    pub color: u32,
}

/// An album, artist or playlist, opened.
#[derive(Clone, Debug)]
pub struct Page {
    pub title: String,
    pub sub: String,
    pub tracks: Vec<Track>,
    /// An artist's albums and singles.
    pub albums: Vec<Item>,
    /// Cover / avatar picture URL (may be empty).
    pub thumb: String,
    /// The YouTube mix made from this artist / playlist (a radio id), for "Mix".
    pub radio: Option<String>,
}

/// Is this playlist id one of YouTube's mixes (a radio, made on the fly)?
pub fn is_mix(id: &str) -> bool {
    id.starts_with("RD")
}

pub struct Audio {
    pub url: String,
    pub size: u64,
    /// How much louder than YouTube's reference level this song is (for volume levelling).
    pub loudness_db: Option<f32>,
    /// The song's length, for songs that came without one (Home's feed).
    pub secs: Option<u32>,
}

/// Turn a rustypipe error into one plain sentence for the status line.
pub fn friendly(e: &Error) -> String {
    match e {
        Error::Http(_) => "No internet connection (or YouTube can't be reached).".into(),
        Error::HttpStatus(429, _) => "YouTube is limiting requests right now. Try again in a minute.".into(),
        Error::HttpStatus(code, _) => format!("YouTube answered with error {code}. If this keeps happening, an update is needed."),
        Error::Extraction(ExtractionError::Unavailable { reason, .. }) => match reason {
            UnavailabilityReason::AgeRestricted => "This song is age-restricted and can't play without an account.",
            UnavailabilityReason::Geoblocked => "This song isn't available in your country.",
            UnavailabilityReason::Deleted | UnavailabilityReason::Private => "This song is no longer available.",
            UnavailabilityReason::Paid | UnavailabilityReason::Premium | UnavailabilityReason::MembersOnly => {
                "This song needs a paid YouTube account."
            }
            UnavailabilityReason::IpBan | UnavailabilityReason::VpnBan | UnavailabilityReason::Captcha => {
                "YouTube is blocking this connection (VPN, or too many requests)."
            }
            UnavailabilityReason::TryAgain => "YouTube said to try again later.",
            _ => "This song isn't available.",
        }
        .into(),
        Error::Extraction(ExtractionError::NotFound { .. }) => "Not found on YouTube Music.".into(),
        Error::Extraction(_) => "YouTube changed something - an update is needed.".into(),
        _ => format!("Something went wrong: {e}"),
    }
}

#[derive(Clone)]
pub struct Yt {
    rp: Arc<RustyPipe>,
    http: reqwest::Client,
}

impl Yt {
    pub fn new() -> Yt {
        // rustypipe's cache (client versions / deobfuscation data) - no account, no cookies
        let dir = std::env::temp_dir().join("siege-music");
        let _ = std::fs::create_dir_all(&dir);
        let rp = RustyPipe::builder().storage_dir(dir).build().unwrap_or_else(|_| RustyPipe::new());
        let http = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(15))
            .pool_idle_timeout(std::time::Duration::from_secs(300))
            .build()
            .unwrap_or_default();
        Yt { rp: Arc::new(rp), http }
    }

    pub async fn search(&self, q: &str) -> Result<(Vec<Track>, Option<String>), String> {
        let r = self.rp.query().music_search_tracks(q).await.map_err(|e| friendly(&e))?;
        Ok((r.items.items.iter().map(Track::from_item).collect(), r.corrected_query))
    }

    pub async fn search_items(&self, q: &str, kind: Kind) -> Result<Vec<Item>, String> {
        let qy = self.rp.query();
        Ok(match kind {
            Kind::Album => qy.music_search_albums(q).await.map_err(|e| friendly(&e))?.items.items.iter().map(album_item).collect(),
            Kind::Artist => qy.music_search_artists(q).await.map_err(|e| friendly(&e))?.items.items.iter().map(artist_item).collect(),
            Kind::Playlist => qy.music_search_playlists(q, false).await.map_err(|e| friendly(&e))?.items.items.iter().map(playlist_item).collect(),
        })
    }

    pub async fn suggest(&self, q: &str) -> Result<Vec<String>, String> {
        let r = self.rp.query().music_search_suggestion(q).await.map_err(|e| friendly(&e))?;
        Ok(r.terms.into_iter().take(7).collect())
    }

    pub async fn page(&self, kind: Kind, id: &str) -> Result<Page, String> {
        let qy = self.rp.query();
        match kind {
            Kind::Album => {
                let a = qy.music_album(id).await.map_err(|e| friendly(&e))?;
                let artist = names(&a.artists);
                let tracks = a
                    .tracks
                    .iter()
                    .map(|t| {
                        let mut tr = Track::from_item(t);
                        if tr.album.is_empty() {
                            tr.album = a.name.clone();
                        }
                        if tr.artist.is_empty() {
                            tr.artist = artist.clone();
                        }
                        if tr.album_id.is_none() {
                            tr.album_id = Some(a.id.clone());
                        }
                        if tr.artist_id.is_none() {
                            tr.artist_id = a.artist_id.clone();
                        }
                        tr
                    })
                    .collect::<Vec<_>>();
                let mut sub = artist;
                if let Some(y) = a.year {
                    sub = format!("{sub} · {y}");
                }
                sub = format!("{sub} · {} songs", tracks.len());
                Ok(Page { thumb: pick_thumb(&a.cover, 300), title: a.name, sub, tracks, albums: Vec::new(), radio: None })
            }
            Kind::Playlist if is_mix(id) => {
                // a mix isn't a stored playlist: it's made when asked for
                let tracks = self.mix(id).await?;
                let title = tracks.first().map(|t| format!("Mix - {}", t.title)).unwrap_or_else(|| "Mix".into());
                let sub = format!("Mix · {} songs", tracks.len());
                let thumb = tracks.first().map(|t| crate::art::video_thumb(&t.id)).unwrap_or_default();
                Ok(Page { thumb, title, sub, tracks, albums: Vec::new(), radio: Some(id.to_string()) })
            }
            Kind::Playlist => {
                let mut p = qy.music_playlist(id).await.map_err(|e| friendly(&e))?;
                // long playlists come in pages: fetch up to 300 songs
                let _ = p.tracks.extend_limit(self.rp.query(), 300).await;
                let tracks = p.tracks.items.iter().map(Track::from_item).collect::<Vec<_>>();
                let mut sub = p.channel.map(|c| c.name).unwrap_or_else(|| "Playlist".into());
                sub = format!("{sub} · {} songs", tracks.len());
                Ok(Page { thumb: pick_thumb(&p.thumbnail, 300), title: p.name, sub, tracks, albums: Vec::new(), radio: Some(format!("RDAMPL{id}")) })
            }
            Kind::Artist => {
                let a = qy.music_artist(id, false).await.map_err(|e| friendly(&e))?;
                Ok(Page {
                    thumb: pick_thumb(&a.header_image, 300),
                    title: a.name,
                    sub: "Top songs, albums and singles".into(),
                    tracks: a.tracks.iter().map(Track::from_item).collect(),
                    albums: a.albums.iter().map(album_item).collect(),
                    radio: a.radio_id,
                })
            }
        }
    }

    /// What YouTube Music shows under a song ("Related"): similar songs, playlists,
    /// artists and albums. Two requests (the song's details hold the related id).
    pub async fn related(&self, id: &str) -> Result<Vec<Shelf>, String> {
        let qy = self.rp.query();
        let d = qy.music_details(id).await.map_err(|e| friendly(&e))?;
        let rid = d.related_id.ok_or("No related songs for this one.")?;
        let r = qy.music_related(&rid).await.map_err(|e| friendly(&e))?;
        let shelves = vec![
            Shelf::songs("Similar songs", &r.tracks),
            Shelf::things("Playlists", r.playlists.iter().map(playlist_item).collect()),
            Shelf::things("Similar artists", r.artists.iter().map(artist_item).collect()),
            Shelf::things("Albums", r.albums.iter().map(album_item).collect()),
        ];
        Ok(shelves.into_iter().filter(|s| !s.is_empty()).collect())
    }

    /// The song's lyrics (src/lyrics.rs): LRCLIB's timed lines, else YouTube Music's text.
    pub async fn lyrics(&self, t: &Track) -> Option<crate::lyrics::Lyrics> {
        crate::lyrics::find(&self.http, &self.rp, t).await
    }

    /// YouTube Music's charts (worldwide).
    pub async fn charts(&self) -> Result<Vec<Shelf>, String> {
        let c = self.rp.query().music_charts(None).await.map_err(|e| friendly(&e))?;
        let shelves = vec![
            Shelf::songs("Top songs", &c.top_tracks),
            Shelf::songs("Trending", &c.trending_tracks),
            Shelf::things("Top artists", c.artists.iter().map(artist_item).collect()),
            Shelf::things("Chart playlists", c.playlists.iter().map(playlist_item).collect()),
        ];
        Ok(shelves.into_iter().filter(|s| !s.is_empty()).collect())
    }

    pub async fn genres(&self) -> Result<Vec<Genre>, String> {
        let g = self.rp.query().music_genres().await.map_err(|e| friendly(&e))?;
        Ok(g.into_iter().map(|g| Genre { id: g.id, name: g.name, mood: g.is_mood, color: g.color }).collect())
    }

    /// A mood / genre: its sections of playlists.
    pub async fn genre(&self, id: &str) -> Result<Vec<Shelf>, String> {
        let g = self.rp.query().music_genre(id).await.map_err(|e| friendly(&e))?;
        Ok(g.sections.iter().map(|s| Shelf::things(&s.name, s.playlists.iter().map(playlist_item).collect())).filter(|s| !s.is_empty()).collect())
    }

    pub async fn new_albums(&self) -> Result<Vec<Item>, String> {
        Ok(self.rp.query().music_new_albums().await.map_err(|e| friendly(&e))?.iter().map(album_item).collect())
    }

    /// All of YouTube (videos, podcasts, talks), not just music; played as audio.
    pub async fn search_videos(&self, q: &str) -> Result<Vec<Track>, String> {
        let r = self.rp.query().search::<VideoItem, _>(q).await.map_err(|e| friendly(&e))?;
        Ok(r.items
            .items
            .into_iter()
            .filter(|v| !v.is_live && !v.is_upcoming && !v.is_short)
            .map(|v| Track {
                id: v.id,
                title: v.name,
                artist: v.channel.map(|c| c.name).unwrap_or_default(),
                album: String::new(),
                secs: v.duration,
                artist_id: None, // a channel isn't a YouTube Music artist
                album_id: None,
            })
            .collect())
    }

    /// Songs like this one (YouTube Music's own "up next" radio), without the song itself.
    pub async fn radio(&self, id: &str) -> Result<Vec<Track>, String> {
        let r = self.rp.query().music_radio_track(id).await.map_err(|e| friendly(&e))?;
        Ok(r.items.iter().filter(|t| t.id != id).map(Track::from_item).collect())
    }

    /// A YouTube mix by its id (`RD...`): its songs, in order, the first one included.
    pub async fn mix(&self, radio_id: &str) -> Result<Vec<Track>, String> {
        let r = self.rp.query().music_radio(radio_id).await.map_err(|e| friendly(&e))?;
        let mut seen = std::collections::HashSet::new();
        Ok(r.items.iter().filter(|t| seen.insert(t.id.clone())).map(Track::from_item).collect())
    }

    /// Get ready for the first song: a visitor id, and an open connection for the
    /// stream lookup (saves ~0.1-0.3 s on the first click).
    pub async fn warm(&self) {
        let _ = self.rp.query().get_visitor_data(false).await;
        self.warm_http().await;
    }

    /// Keep the stream-lookup connection open (at most every 30 s; ~1 KB).
    pub async fn warm_http(&self) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static LAST: AtomicU64 = AtomicU64::new(0);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        if now.saturating_sub(LAST.swap(now, Ordering::Relaxed)) < 30 {
            return;
        }
        let _ = self.http.get("https://www.youtube.com/generate_204").header("User-Agent", VOS_UA).send().await;
    }

    /// The song's audio-only stream (AAC in MP4, itag 140).
    ///
    /// Asked for as YouTube's visionOS app (see `player_visionos`): its stream URLs play
    /// whole songs with no sign-in and no JavaScript challenge. rustypipe's own clients
    /// only get the first ~1 MB (about a minute) before YouTube answers 403.
    pub async fn audio(&self, id: &str) -> Result<Audio, String> {
        self.player(id, pick_audio).await
    }

    /// What the video window shows for a song: its music video when it has one (found
    /// by search: YouTube Music only links the two for signed-in users), else its own.
    ///
    /// A YouTube Music song is usually an "art track" (its picture is the album cover).
    /// The song's own lookup and the search run at once; a match's lookup follows.
    pub async fn video(&self, t: &Track) -> Result<Video, String> {
        let q = format!("{} {}", t.artist.split(", ").next().unwrap_or(""), t.title);
        let search = async { self.rp.query().music_search_videos(&q).await.ok() };
        let (own, found) = tokio::join!(self.player(&t.id, pick_picture), search);
        let own = own?;
        let mut mv = None;
        if own.art_track
            && let Some(found) = found
        {
            let cands = pick_music_video(t, own.secs, &found.items.items.iter().map(Found::from_item).collect::<Vec<_>>());
            // their lookups at once (each holds the full title, checked here)
            let look = |i: usize| {
                let id = cands.get(i).cloned();
                async move {
                    match id {
                        Some(id) => self.player(&id, pick_picture).await.ok(),
                        None => None,
                    }
                }
            };
            let (a, b, c) = tokio::join!(look(0), look(1), look(2));
            mv = [a, b, c]
                .into_iter()
                .enumerate()
                .filter_map(|(i, p)| p.filter(|p| !p.art_track && p.audio.is_some()).and_then(|p| Some((kind(t, &p.title, true)?, i, p))))
                .min_by_key(|(k, i, _)| (*k, *i))
                .map(|(_, _, p)| p);
        }
        if own.streams.is_empty() && mv.is_none() {
            return Err("This has no video we can show.".into());
        }
        Ok(Video { own, mv })
    }

    async fn player<T>(&self, id: &str, pick: fn(&serde_json::Value) -> Result<T, Fail>) -> Result<T, String> {
        let vd = self.rp.query().get_visitor_data(false).await.map_err(|e| friendly(&e))?;
        match player_visionos(&self.http, id, &vd, pick).await {
            Err(Fail::Bot) => {
                // that visitor id was flagged: get a fresh one and try once more
                self.rp.query().remove_visitor_data(&vd);
                let vd = self.rp.query().get_visitor_data(true).await.map_err(|e| friendly(&e))?;
                player_visionos(&self.http, id, &vd, pick).await.map_err(Fail::text)
            }
            r => r.map_err(Fail::text),
        }
    }
}

// ---- the stream lookup (YouTube's visionOS client) ----
// When YouTube changes something, these two lines are what usually needs updating.
const VOS_VERSION: &str = "1.02";
const VOS_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";

enum Fail {
    /// "Sign in to confirm you're not a bot": a new visitor id usually helps.
    Bot,
    Other(String),
}

impl Fail {
    fn text(self) -> String {
        match self {
            Fail::Bot => "YouTube wants a sign-in to confirm this isn't a bot. Try again in a minute.".into(),
            Fail::Other(s) => s,
        }
    }
}

async fn player_visionos<T>(http: &reqwest::Client, id: &str, visitor: &str, pick: fn(&serde_json::Value) -> Result<T, Fail>) -> Result<T, Fail> {
    let body = serde_json::json!({
        "context": { "client": {
            "clientName": "VISIONOS",
            "clientVersion": VOS_VERSION,
            "deviceMake": "Apple",
            "deviceModel": "RealityDevice17,1",
            "userAgent": VOS_UA,
            "osName": "visionOS",
            "osVersion": "26.5.23O471",
            "hl": "en",
            "gl": "US",
            "visitorData": visitor,
        }},
        "videoId": id,
        "contentCheckOk": true,
        "racyCheckOk": true,
    });
    let r = http
        .post("https://www.youtube.com/youtubei/v1/player?prettyPrint=false")
        .header("User-Agent", VOS_UA)
        .header("X-Goog-Visitor-Id", visitor)
        .header("X-YouTube-Client-Name", "101")
        .header("X-YouTube-Client-Version", VOS_VERSION)
        .header("Origin", "https://www.youtube.com")
        .json(&body)
        .send()
        .await
        .map_err(|_| Fail::Other("No internet connection (or YouTube can't be reached).".into()))?;
    let status = r.status();
    if status.as_u16() == 429 {
        return Err(Fail::Other("YouTube is limiting requests right now. Try again in a minute.".into()));
    }
    if !status.is_success() {
        return Err(Fail::Other(format!("YouTube answered with error {}.", status.as_u16())));
    }
    let v: serde_json::Value = r.json().await.map_err(|_| Fail::Other("YouTube sent an answer we couldn't read.".into()))?;
    pick(&v)
}

/// A video's picture: its H.264 streams (every GPU decodes H.264 in hardware), one per
/// height up to 1080p, the video window picks by the size it is shown at.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Picture {
    pub id: String,
    /// YouTube's full title
    pub title: String,
    pub secs: f64,
    /// (height, fps, url), smallest first
    pub streams: Vec<(u32, u32, String)>,
    /// Its audio (small AAC, for lining a music video up with the song by ear).
    pub audio: Option<String>,
    /// An "art track": the picture is just the album cover.
    pub art_track: bool,
    /// Its chapters, from the timestamps in its description: (start secs, title).
    pub chapters: Vec<(f64, String)>,
}

/// What the video window shows for a song: its music video, if one was found, else
/// its own picture (also the fallback when the music video can't be lined up).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Video {
    pub own: Picture,
    pub mv: Option<Picture>,
}

impl Video {
    /// The video window's `video` / `next` line (see src/bin/siege-music-video.rs).
    pub fn line(&self, verb: &str, song_id: &str, title: &str) -> String {
        let pic = |p: &Picture| serde_json::json!({ "id": p.id, "secs": p.secs, "streams": p.streams, "audio": p.audio, "chapters": p.chapters });
        let j = serde_json::json!({ "id": song_id, "title": title, "own": pic(&self.own), "mv": self.mv.as_ref().map(pic) });
        format!("{verb} {j}\n")
    }
}

fn pick_picture(v: &serde_json::Value) -> Result<Picture, Fail> {
    playable(v)?;
    let fmts = v["streamingData"]["adaptiveFormats"].as_array().ok_or_else(|| Fail::Other("This has no video.".into()))?;
    let mime = |f: &serde_json::Value, m: &str| f["mimeType"].as_str().is_some_and(|x| x.starts_with(m)) && f["url"].is_string();
    let mut streams: Vec<(u32, u32, String)> = Vec::new();
    for f in fmts.iter().filter(|f| mime(f, "video/mp4; codecs=\"avc1")) {
        let (h, fps) = (f["height"].as_u64().unwrap_or(0) as u32, f["fps"].as_u64().unwrap_or(30) as u32);
        if h == 0 || h > 1080 {
            continue;
        }
        let url = f["url"].as_str().unwrap_or_default().to_string();
        // one per height: 30 fps over 60 (half the decoding, and music videos rarely need more)
        match streams.iter_mut().find(|s| s.0 == h) {
            Some(s) if s.1 > 30 && fps <= 30 => *s = (h, fps, url),
            Some(_) => {}
            None => streams.push((h, fps, url)),
        }
    }
    streams.sort_by_key(|s| s.0);
    // HE-AAC 48 kbps (139) is plenty to hear by; 140 when there's no 139
    let audio = [139, 140].iter().find_map(|&itag| fmts.iter().find(|f| f["itag"].as_u64() == Some(itag) && mime(f, "audio/mp4"))).and_then(|f| f["url"].as_str()).map(String::from);
    let d = &v["videoDetails"];
    let secs = d["lengthSeconds"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0.0);
    Ok(Picture {
        id: d["videoId"].as_str().unwrap_or_default().to_string(),
        title: d["title"].as_str().unwrap_or_default().to_string(),
        secs,
        streams,
        audio,
        // YouTube Music's songs come from "<artist> - Topic" channels
        art_track: d["author"].as_str().is_some_and(|a| a.ends_with(" - Topic")),
        chapters: chapters(d["shortDescription"].as_str().unwrap_or_default(), secs),
    })
}

/// A timestamp at the start of `s` ("4:05", "01:04:05"): its seconds and length.
fn timestamp(s: &str) -> Option<(f64, usize)> {
    let b = s.as_bytes();
    let mut parts = Vec::new();
    let mut i = 0;
    loop {
        let st = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        let n = i - st;
        // the first part 1-2 digits, the rest exactly 2
        if n == 0 || n > 2 || (!parts.is_empty() && n != 2) {
            return None;
        }
        parts.push(s[st..i].parse::<u32>().ok()?);
        if parts.len() < 3 && i + 1 < b.len() && b[i] == b':' && b[i + 1].is_ascii_digit() {
            i += 1;
        } else {
            break;
        }
    }
    if parts.len() < 2 || b.get(i).is_some_and(|c| c.is_ascii_digit() || *c == b':') || parts[1..].iter().any(|&p| p >= 60) {
        return None;
    }
    Some((parts.iter().fold(0u32, |a, &p| a * 60 + p) as f64, i))
}

/// The first timestamp in a line that isn't part of a word or a number: (secs, start, end).
fn find_timestamp(line: &str) -> Option<(f64, usize, usize)> {
    line.char_indices()
        .filter(|&(i, c)| c.is_ascii_digit() && !line[..i].chars().next_back().is_some_and(|p| p.is_alphanumeric() || p == ':' || p == '.'))
        .find_map(|(i, _)| timestamp(&line[i..]).map(|(t, n)| (t, i, i + n)))
}

/// A video's chapters, by YouTube's rule for timestamps in a description: lines with one,
/// the first at 0:00, at least three, each at least 10 s long. YouTube's player shows
/// these on its scrub bar.
pub fn chapters(desc: &str, secs: f64) -> Vec<(f64, String)> {
    const AFTER: &[char] = &[' ', '\t', '-', '–', '—', ':', '|', '•', '·', ')', ']', '>', '~'];
    const BEFORE: &[char] = &[' ', '\t', '-', '–', '—', ':', '|', '•', '·', '(', '[', '<', '~'];
    let mut out: Vec<(f64, String)> = Vec::new();
    for line in desc.lines() {
        let Some((t, a, b)) = find_timestamp(line) else { continue };
        if out.is_empty() && t != 0.0 {
            continue; // before the list: a time mentioned in passing
        }
        if out.last().is_some_and(|l| t <= l.0) || (secs > 0.0 && t >= secs) {
            continue;
        }
        // "0:00 - 3:20 Title": a range; the title is what's left
        let mut after = line[b..].trim_start_matches(AFTER);
        if let Some((_, n)) = timestamp(after) {
            after = after[n..].trim_start_matches(AFTER);
        }
        let before = line[..a].trim_end_matches(BEFORE);
        let mut title = format!("{before} {after}").trim().trim_end_matches([' ', '-', '–', '—', ':', '|']).trim().to_string();
        if title.chars().count() > 80 {
            title = title.chars().take(79).collect::<String>() + "…";
        }
        out.push((t, title));
    }
    let end = if secs > 0.0 { secs } else { f64::INFINITY };
    let long_enough = out.windows(2).all(|w| w[1].0 - w[0].0 >= 10.0) && out.last().is_some_and(|l| end - l.0 >= 10.0);
    if out.len() < 3 || !long_enough {
        return Vec::new();
    }
    out
}

/// Lower case, letters and digits only, words split by one space.
fn plain(s: &str) -> String {
    s.chars().map(|c| if c.is_alphanumeric() { c.to_lowercase().next().unwrap_or(c) } else { ' ' }).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A title without its "(...)" / "[...]" parts.
fn bare(s: &str) -> String {
    let mut out = String::new();
    let mut depth = 0;
    for c in s.chars() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = (depth - 1).max(0),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    plain(&out)
}

/// A video search result, as much as `pick_music_video` reads.
struct Found {
    id: String,
    name: String,
    /// (channel id, name)
    artists: Vec<(Option<String>, String)>,
    secs: u32,
    video: bool,
}

impl Found {
    fn from_item(v: &TrackItem) -> Found {
        Found {
            id: v.id.clone(),
            name: v.name.clone(),
            artists: v.artists.iter().map(|a| (a.id.clone(), a.name.clone())).collect(),
            secs: v.duration.unwrap_or(0),
            video: v.track_type == rustypipe::model::TrackType::Video,
        }
    }
}

/// What a video is, by its title (YouTube's full title, or YouTube Music's shorter one):
/// 0 the music video, 1 a lyric video / visualizer / audio upload, None something else
/// (a live take, a cover, a remix, "(The TikTok Experience)": any word in brackets
/// that isn't the song's, its artists' or "official video"-ish), unless the song is one.
fn kind(t: &Track, title: &str, strict: bool) -> Option<u8> {
    const OTHER: [&str; 15] = ["live", "cover", "karaoke", "instrumental", "remix", "sped", "slowed", "reverb", "8d", "nightcore", "reaction", "teaser", "trailer", "acoustic", "extended"];
    const SECOND: [&str; 6] = ["lyric", "lyrics", "audio", "visualizer", "visualiser", "letra"];
    const FINE: [&str; 16] = ["official", "video", "music", "hd", "4k", "uhd", "remastered", "remaster", "explicit", "clean", "mv", "the", "a", "version", "original", "and"];
    const FEAT: [&str; 5] = ["ft", "feat", "featuring", "with", "x"];
    let song: Vec<String> = plain(&format!("{} {}", t.title, t.artist)).split(' ').map(String::from).collect();
    let known = |w: &str| song.iter().any(|s| s == w);
    let name = plain(title);
    let has = |w: &str| name.split(' ').any(|x| x == w) && !known(w);
    if OTHER.iter().any(|w| has(w)) {
        return None;
    }
    // the words in brackets, up to a featured artist
    let mut inside = String::new();
    let mut depth = 0;
    for c in title.chars() {
        match c {
            '(' | '[' => {
                depth += 1;
                inside.push(' ');
            }
            ')' | ']' => {
                depth = (depth - 1).max(0);
                inside.push('|');
            }
            _ if depth > 0 => inside.push(c),
            _ => {}
        }
    }
    for part in inside.split('|').filter(|_| strict) {
        for w in plain(part).split(' ').filter(|w| !w.is_empty()) {
            if FEAT.contains(&w) {
                break;
            }
            if !known(w) && !FINE.contains(&w) && !SECOND.contains(&w) {
                return None;
            }
        }
    }
    Some(if SECOND.iter().any(|w| has(w)) { 1 } else { 0 })
}

/// The song's music video among video search results: the same artist, the same title,
/// long enough to hold the song. Up to three, likeliest first (the caller checks their
/// full titles: YouTube Music shows shortened ones).
fn pick_music_video(t: &Track, secs: f64, found: &[Found]) -> Vec<String> {
    let title = bare(&t.title);
    if title.is_empty() {
        return Vec::new();
    }
    let artists: Vec<String> = t.artist.split(", ").map(plain).filter(|a| !a.is_empty()).collect();
    let mut out: Vec<(u8, usize, String)> = Vec::new();
    for (i, v) in found.iter().enumerate().filter(|(_, v)| v.video) {
        let by = v.artists.iter().any(|(id, name)| artists.contains(&plain(name)) || (id.is_some() && *id == t.artist_id));
        // "Artist - Title (Official Video)" or "Title"
        let same_title = format!(" {} ", plain(&v.name)).contains(&format!(" {title} "));
        let d = v.secs as f64;
        let fits = secs <= 0.0 || (d >= secs - 15.0 && d <= secs * 2.0 + 120.0);
        if by
            && same_title
            && fits
            && let Some(k) = kind(t, &v.name, false)
        {
            out.push((k, i, v.id.clone()));
        }
    }
    out.sort();
    out.into_iter().take(3).map(|c| c.2).collect()
}

fn playable(v: &serde_json::Value) -> Result<(), Fail> {
    let ps = &v["playabilityStatus"];
    let status = ps["status"].as_str().unwrap_or("");
    if status != "OK" {
        let reason = ps["reason"].as_str().unwrap_or("").to_string();
        let low = reason.to_lowercase();
        return Err(if low.contains("bot") {
            Fail::Bot
        } else if low.contains("age") {
            Fail::Other("This song is age-restricted and can't play without an account.".into())
        } else if low.contains("country") {
            Fail::Other("This song isn't available in your country.".into())
        } else if reason.is_empty() {
            Fail::Other("This song isn't available.".into())
        } else {
            Fail::Other(reason)
        });
    }
    Ok(())
}

/// The best AAC audio stream in a player answer, or why there is none.
fn pick_audio(v: &serde_json::Value) -> Result<Audio, Fail> {
    playable(v)?;
    let fmts = v["streamingData"]["adaptiveFormats"].as_array().ok_or_else(|| Fail::Other("This song has no audio stream.".into()))?;
    let aac = |f: &&serde_json::Value| f["mimeType"].as_str().is_some_and(|m| m.starts_with("audio/mp4")) && f["url"].is_string();
    let best = fmts
        .iter()
        .filter(aac)
        .find(|f| f["itag"].as_u64() == Some(140))
        .or_else(|| fmts.iter().filter(aac).max_by_key(|f| f["bitrate"].as_u64().unwrap_or(0)))
        .ok_or_else(|| Fail::Other("This song has no audio stream we can play.".into()))?;
    let size = best["contentLength"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0);
    if size == 0 {
        return Err(Fail::Other("This song has no audio stream we can play.".into()));
    }
    Ok(Audio {
        url: best["url"].as_str().unwrap_or_default().to_string(),
        size,
        loudness_db: best["loudnessDb"].as_f64().map(|x| x as f32),
        secs: best["approxDurationMs"].as_str().and_then(|s| s.parse::<u64>().ok()).map(|ms| ((ms + 500) / 1000) as u32),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_asked_as_jpeg() {
        assert_eq!(as_jpeg("https://yt3.googleusercontent.com/abc=s192".into()), "https://yt3.googleusercontent.com/abc=s192-rj");
        assert_eq!(as_jpeg("https://i.ytimg.com/vi/x/mqdefault.jpg".into()), "https://i.ytimg.com/vi/x/mqdefault.jpg");
    }

    #[test]
    fn picks_aac_140_and_reads_errors() {
        let ok = serde_json::json!({
            "playabilityStatus": { "status": "OK" },
            "streamingData": { "adaptiveFormats": [
                { "itag": 251, "mimeType": "audio/webm; codecs=\"opus\"", "url": "u251", "contentLength": "10", "bitrate": 160000 },
                { "itag": 140, "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"", "url": "u140", "contentLength": "5203271", "loudnessDb": 3.5, "approxDurationMs": "212766" },
                { "itag": 137, "mimeType": "video/mp4", "url": "v", "contentLength": "99" }
            ]}
        });
        let a = pick_audio(&ok).ok().unwrap();
        assert_eq!((a.url.as_str(), a.size, a.loudness_db, a.secs), ("u140", 5203271, Some(3.5), Some(213)));

        let bot = serde_json::json!({ "playabilityStatus": { "status": "LOGIN_REQUIRED", "reason": "Sign in to confirm you're not a bot" } });
        assert!(matches!(pick_audio(&bot), Err(Fail::Bot)));
        let gone = serde_json::json!({ "playabilityStatus": { "status": "ERROR", "reason": "Video unavailable" } });
        assert!(matches!(pick_audio(&gone), Err(Fail::Other(s)) if s == "Video unavailable"));
    }

    /// Live YouTube: `cargo test mixes_live -- --ignored`
    #[test]
    #[ignore]
    fn mixes_live() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let yt = Yt::new();
            let artist = yt.search_items("daft punk", Kind::Artist).await.unwrap().remove(0);
            let a = yt.page(Kind::Artist, &artist.id).await.unwrap();
            let radio = a.radio.expect("artist has a mix");
            let songs = yt.mix(&radio).await.unwrap();
            assert!(songs.len() >= 10, "artist mix: {} songs", songs.len());
            let pl = yt.search_items("phonk", Kind::Playlist).await.unwrap().remove(0);
            let p = yt.page(Kind::Playlist, &pl.id).await.unwrap();
            assert!(yt.mix(p.radio.as_deref().unwrap()).await.unwrap().len() >= 10);
            // a mix opened as a page
            let m = yt.page(Kind::Playlist, &radio).await.unwrap();
            assert!(m.title.starts_with("Mix - ") && m.tracks.len() >= 10, "{} {}", m.title, m.tracks.len());
        });
    }

    #[test]
    fn picks_h264_per_height_up_to_1080p() {
        let f = |itag: u32, codec: &str, h: u32, fps: u32| serde_json::json!({ "itag": itag, "mimeType": format!("video/{}; codecs=\"{codec}\"", if codec.starts_with("vp9") { "webm" } else { "mp4" }), "url": format!("u{itag}"), "height": h, "fps": fps });
        let v = |fmts: Vec<serde_json::Value>, author: &str| serde_json::json!({ "playabilityStatus": { "status": "OK" }, "videoDetails": { "videoId": "abc", "lengthSeconds": "202", "author": author }, "streamingData": { "adaptiveFormats": fmts } });
        let all = v(
            vec![
                f(299, "avc1.64002a", 1080, 60),
                f(137, "avc1.640028", 1080, 30),
                f(298, "avc1.4d4020", 720, 60),
                f(136, "avc1.4D401F", 720, 30),
                f(247, "vp9", 720, 30),
                f(135, "avc1.4D401E", 480, 30),
                f(266, "avc1.640033", 2160, 30),
                serde_json::json!({ "itag": 140, "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"", "url": "a140" }),
                serde_json::json!({ "itag": 139, "mimeType": "audio/mp4; codecs=\"mp4a.40.5\"", "url": "a139" }),
            ],
            "The Weeknd - Topic",
        );
        let p = pick_picture(&all).ok().unwrap();
        let s: Vec<(u32, u32, &str)> = p.streams.iter().map(|s| (s.0, s.1, s.2.as_str())).collect();
        assert_eq!(s, vec![(480, 30, "u135"), (720, 30, "u136"), (1080, 30, "u137")]);
        assert_eq!((p.id.as_str(), p.secs, p.audio.as_deref(), p.art_track), ("abc", 202.0, Some("a139"), true));
        let only60 = pick_picture(&v(vec![f(298, "avc1.4d4020", 720, 60)], "TheWeekndVEVO")).ok().unwrap();
        assert_eq!((only60.streams[0].1, only60.art_track, only60.audio), (60, false, None));
        assert!(pick_picture(&v(vec![f(247, "vp9", 720, 30)], "x")).ok().unwrap().streams.is_empty());
    }

    #[test]
    fn finds_the_music_video_among_results() {
        let track = Track { id: "atv".into(), title: "Blinding Lights".into(), artist: "The Weeknd".into(), album: String::new(), secs: Some(202), artist_id: Some("UCw".into()), album_id: None };
        let item = |id: &str, name: &str, artist: &str, secs: u32| Found { id: id.into(), name: name.into(), artists: vec![(None, artist.into())], secs, video: true };
        let found = vec![
            item("ugc", "Blinding Lights (Lyrics)", "7clouds", 200),
            item("live", "Blinding Lights (Live)", "The Weeknd", 230),
            item("lyric", "The Weeknd - Blinding Lights (Official Lyric Video)", "The Weeknd", 202),
            item("omv", "The Weeknd - Blinding Lights (Official Video)", "The Weeknd", 263),
        ];
        assert_eq!(pick_music_video(&track, 202.0, &found), vec!["omv", "lyric"], "the music video first");
        assert!(pick_music_video(&track, 202.0, &found[..2]).is_empty());
        let other = vec![item("x", "Save Your Tears", "The Weeknd", 215), item("short", "Blinding Lights", "The Weeknd", 60)];
        assert!(pick_music_video(&track, 202.0, &other).is_empty());
        // a live song may have a live video
        let live = Track { title: "Blinding Lights (Live)".into(), ..track.clone() };
        assert_eq!(pick_music_video(&live, 230.0, &found)[0], "live");
        // full YouTube titles
        assert_eq!(kind(&track, "The Weeknd - Blinding Lights (Official Video)", true), Some(0));
        // YouTube Music's short names get only the word check: the full title decides
        assert_eq!(kind(&track, "Blinding Lights (Digital Remaster)", false), Some(0));
        assert_eq!(kind(&track, "Blinding Lights (Digital Remaster)", true), None);
        assert_eq!(kind(&track, "The Weeknd - Blinding Lights (Official Lyric Video)", true), Some(1));
        assert_eq!(kind(&track, "The Weeknd - Blinding Lights (The Tik Tok Experience) ft. Major Lazer", true), None);
        assert_eq!(kind(&track, "The Weeknd - Blinding Lights (Official Audio)", true), Some(1));
        assert_eq!(kind(&track, "The Weeknd - Blinding Lights [Official Music Video] (feat. Someone Else)", true), Some(0));
        let stay = Track { title: "STAY".into(), artist: "The Kid LAROI, Justin Bieber".into(), ..track.clone() };
        assert_eq!(kind(&stay, "The Kid LAROI, Justin Bieber - STAY (Official Video)", true), Some(0));
        assert_eq!(kind(&stay, "The Kid LAROI, Justin Bieber - Stay (Official Lyric Video)", true), Some(1));
    }

    /// Live YouTube: `cargo test --release music_videos_live -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn music_videos_live() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let yt = Yt::new();
            for q in ["blinding lights the weeknd", "bad guy billie eilish", "levitating dua lipa", "get lucky daft punk", "bohemian rhapsody queen", "clair de lune debussy", "as it was harry styles", "hotline bling drake"] {
                let t = yt.search(q).await.unwrap().0.remove(0);
                let t0 = std::time::Instant::now();
                let v = yt.video(&t).await;
                let ms = t0.elapsed().as_millis();
                match v {
                    Ok(v) => println!("{q}: {} ({:.0}s, art {}) -> {:?} in {ms} ms", t.id, v.own.secs, v.own.art_track, v.mv.as_ref().map(|m| (m.id.clone(), m.secs, m.streams.iter().map(|s| s.0).collect::<Vec<_>>()))),
                    Err(e) => println!("{q}: {e}"),
                }
            }
        });
    }

    #[test]
    fn video_line_is_one_line_of_json() {
        let v = Video {
            own: Picture { id: "atv".into(), title: String::new(), secs: 202.0, streams: vec![(720, 25, "u1".into())], audio: Some("a1".into()), art_track: true, chapters: vec![(0.0, "Intro".into()), (30.0, "Verse".into())] },
            mv: Some(Picture { id: "omv".into(), title: String::new(), secs: 263.0, streams: vec![(1080, 24, "u2".into())], audio: Some("a2".into()), art_track: false, chapters: Vec::new() }),
        };
        let l = v.line("video", "atv", "Blinding Lights - The Weeknd");
        assert!(l.starts_with("video {") && l.ends_with("}\n") && l.matches('\n').count() == 1);
        let j: serde_json::Value = serde_json::from_str(&l[6..]).unwrap();
        assert_eq!(j["mv"]["streams"][0][2], "u2");
        assert_eq!(j["own"]["audio"], "a1");
        assert_eq!(j["own"]["chapters"][1], serde_json::json!([30.0, "Verse"]));
    }

    /// Live YouTube: `cargo test --release chapters_live -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn chapters_live() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let yt = Yt::new();
            let mut with = 0;
            for v in yt.search_videos("full album tracklist").await.unwrap().iter().take(6) {
                let p = yt.player(&v.id, pick_picture).await.unwrap();
                println!("{} {} ({:.0}s): {} chapters", v.id, v.title, p.secs, p.chapters.len());
                for (t, n) in p.chapters.iter().take(4) {
                    println!("    {t:>6.0}  {n}");
                }
                with += !p.chapters.is_empty() as usize;
            }
            assert!(with > 0, "no chapters found in any of them");
        });
    }

    #[test]
    fn reads_chapters_like_youtube() {
        let desc = "Tracklist (out 12:30 on Friday):\n0:00 Intro\n1:15 - Song Two (feat. Someone)\n[3:05] Third\n04:40 – 5:30 Fourth | Live\nFifth Song 1:02:03\n\nhttps://x.com/a?t=1:00";
        let c = chapters(desc, 4000.0);
        let want: Vec<(f64, &str)> = vec![(0.0, "Intro"), (75.0, "Song Two (feat. Someone)"), (185.0, "Third"), (280.0, "Fourth | Live"), (3723.0, "Fifth Song")];
        assert_eq!(c.iter().map(|(t, s)| (*t, s.as_str())).collect::<Vec<_>>(), want);
        // not chapters: fewer than three, a short one, no 0:00, a time past the end
        assert!(chapters("0:00 a\n1:00 b", 300.0).is_empty());
        assert!(chapters("0:00 a\n0:05 b\n1:00 c", 300.0).is_empty());
        assert!(chapters("0:10 a\n1:00 b\n2:00 c", 300.0).is_empty());
        assert!(chapters("0:00 a\n1:00 b\n2:00 c\n2:05 d", 300.0).is_empty());
        // a time past the end is left out
        assert_eq!(chapters("0:00 a\n1:00 b\n2:00 c\n9:00 d", 300.0).len(), 3);
        // a version number or a bare number isn't a timestamp
        assert_eq!(find_timestamp("v1.2:30 x"), None);
        assert_eq!(find_timestamp("at 123:45"), None);
        assert_eq!(find_timestamp("1:2"), None);
        assert_eq!(find_timestamp("1:75 x"), None);
        assert_eq!(find_timestamp("(1:05:09)"), Some((3909.0, 1, 8)));
    }
}
