//! The network side: one thread with a small async runtime. The window sends it
//! `Cmd`s and gets `Msg`s back (then a repaint), so the window never waits on YouTube.
//!
//! Speed: finding a song's stream (one YouTube request, ~0.3-0.6 s) is the slow part
//! of starting it, so the window asks for it ahead of time (`Prefetch`: the top search
//! result, a row the mouse rests on, the next song in the queue) and the answer is
//! kept for a while; a click then only waits for the first piece of audio.
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::deck::{self, Slot};
use crate::downloads::{self, Progress};
use bytes::Bytes;

use crate::stream::{self, Stream};
use crate::together::{self, Heard, Note, Room};
use crate::yt::{Audio, Genre, Item, Kind, Page, Shelf, Track, Video, Yt};

pub enum Cmd {
    Search { q: String, token: u64 },
    SearchItems { q: String, kind: Kind, token: u64 },
    Suggest { q: String },
    Page { kind: Kind, id: String },
    Radio { id: String, token: u64 },
    /// A YouTube mix by its id (an artist's or a playlist's), answered as `Msg::Mix`.
    Mix { radio_id: String, title: String, token: u64 },
    /// Search all of YouTube (not just music).
    SearchVideos { q: String, token: u64 },
    /// Rows for Home / Explore, answered as `Msg::Shelves { key }`.
    Shelves { key: String, what: ShelfReq },
    Genres,
    /// Find the song's stream now, so playing it later starts faster.
    Prefetch { id: String },
    /// Resolve and start a song. `reuse` replays a stream already in memory (repeat);
    /// `local` plays a downloaded file.
    Load { track: Track, token: u64, start_at: f64, reuse: Option<(Arc<Stream>, f32)>, local: Option<PathBuf>, level: bool },
    /// Save a song to `dir/name`, paced to `cap` bytes/s (0 = no cap).
    Download { track: Track, dir: PathBuf, name: String, progress: Arc<Progress> },
    /// Listen together: join this session (None: leave).
    Room(Option<Room>),
    /// Tell the session something.
    Say { room: Room, note: Note },
    /// What the video window shows for this song (its music video, or its own picture).
    /// `next`: for the song after this one, so the window can get it ready.
    Video { track: Track, next: bool },
    /// YouTube Music's home page (`params`: a mood chip's), or its next page
    /// (`next`: continuation token, visitor id). Answered as `Msg::Home { key }`.
    Home { key: String, params: Option<String>, next: Option<(String, String)> },
    /// The song's lyrics, answered as `Msg::Lyrics`.
    Lyrics { track: Track },
}

pub enum ShelfReq {
    /// What YouTube Music shows under this song.
    Related(String),
    Charts,
    Genre(String),
    NewAlbums,
}

pub enum Msg {
    Songs { token: u64, items: Vec<Track>, corrected: Option<String> },
    Items { token: u64, kind: Kind, items: Vec<Item> },
    SearchFailed { token: u64, error: String },
    Suggest { q: String, terms: Vec<String> },
    Page { kind: Kind, id: String, page: Page },
    PageFailed { kind: Kind, id: String, error: String },
    Radio { token: u64, result: Result<Vec<Track>, String> },
    Mix { token: u64, title: String, result: Result<Vec<Track>, String> },
    Videos { token: u64, items: Vec<Track> },
    Shelves { key: String, shelves: Vec<Shelf> },
    ShelvesFailed { key: String },
    Genres(Result<Vec<Genre>, String>),
    /// `secs`: the song's length per YouTube (None for files and replays).
    Loaded { token: u64, slot: Arc<Slot>, resolve_ms: u64, secs: Option<u32> },
    LoadFailed { token: u64, track: Track, error: String },
    Downloaded { track: Track, name: String, bytes: u64 },
    DownloadFailed { track: Track, error: String },
    Error(String),
    Media(crate::smtc::Button),
    /// Listen together: a note from a friend.
    Heard(Heard),
    /// Listen together: connected to the relay (or lost it).
    RoomUp(bool),
    Video { id: String, next: bool, video: Result<Arc<Video>, String> },
    Home { key: String, home: Result<crate::feed::Home, String> },
    /// None: no source has them (or none could be reached).
    Lyrics { id: String, lyrics: Option<Arc<crate::lyrics::Lyrics>> },
}

/// Volume levelling: turn loud songs down to YouTube's reference level (never up).
fn level_gain(loudness_db: Option<f32>) -> f32 {
    match loudness_db {
        Some(db) if db > 0.0 => 10f32.powf(-db / 20.0).max(0.25),
        _ => 1.0,
    }
}

/// Stream URLs stay valid for hours; reuse an answer for 30 minutes.
const RESOLVED_FOR: Duration = Duration::from_secs(30 * 60);

/// Songs resolved ahead of time: the stream answer, and maybe the first 64 KiB of audio
/// (at most 12 heads kept, under 1 MB).
#[derive(Clone, Default)]
struct Resolved(Arc<Mutex<Answers>>, Arc<Mutex<Heads>>);

type Answers = HashMap<String, (Instant, Arc<Audio>)>;
type Heads = VecDeque<(String, Bytes)>;

impl Resolved {
    fn get(&self, id: &str) -> Option<Arc<Audio>> {
        let m = self.0.lock().unwrap();
        m.get(id).filter(|(t, _)| t.elapsed() < RESOLVED_FOR).map(|(_, a)| a.clone())
    }
    fn put(&self, id: &str, a: Arc<Audio>) {
        let mut m = self.0.lock().unwrap();
        if m.len() > 200 {
            m.retain(|_, (t, _)| t.elapsed() < RESOLVED_FOR);
        }
        m.insert(id.to_string(), (Instant::now(), a));
    }
    fn head(&self, id: &str) -> Option<Bytes> {
        self.1.lock().unwrap().iter().find(|(i, _)| i == id).map(|(_, b)| b.clone())
    }
    fn put_head(&self, id: &str, b: Bytes) {
        let mut h = self.1.lock().unwrap();
        h.retain(|(i, _)| i != id);
        h.push_back((id.to_string(), b));
        while h.len() > 12 {
            h.pop_front();
        }
    }
    /// The cached answer, or ask YouTube (and remember it).
    async fn audio(&self, yt: &Yt, id: &str) -> Result<Arc<Audio>, String> {
        if let Some(a) = self.get(id) {
            return Ok(a);
        }
        let a = Arc::new(yt.audio(id).await?);
        self.put(id, a.clone());
        Ok(a)
    }
    fn forget(&self, id: &str) {
        self.0.lock().unwrap().remove(id);
        self.1.lock().unwrap().retain(|(i, _)| i != id);
    }
}

/// Video lookups (src/yt.rs `video`: two or three YouTube requests), kept for 30 minutes.
/// Asked for twice at once (the next song got ready, then it starts), they share one.
#[derive(Clone, Default)]
struct Videos(Arc<Mutex<HashMap<String, (Instant, VideoCell)>>>);

type VideoCell = Arc<tokio::sync::OnceCell<Result<Arc<Video>, String>>>;

impl Videos {
    async fn get(&self, yt: &Yt, t: &Track) -> Result<Arc<Video>, String> {
        let cell = {
            let mut m = self.0.lock().unwrap();
            m.retain(|_, (at, c)| at.elapsed() < RESOLVED_FOR && !matches!(c.get(), Some(Err(_))));
            m.entry(t.id.clone()).or_insert_with(|| (Instant::now(), VideoCell::default())).1.clone()
        };
        cell.get_or_init(|| async { yt.video(t).await.map(Arc::new) }).await.clone()
    }
}

/// A song search; someone searching is about to click a song, so the stream-lookup
/// connection is kept warm alongside.
async fn search_warm(yt: &Yt, q: &str) -> Result<(Vec<Track>, Option<String>), String> {
    let y = yt.clone();
    tokio::spawn(async move { y.warm_http().await });
    yt.search(q).await
}

pub fn start(tx: Sender<Msg>, wake: impl Fn() + Send + Sync + Clone + 'static) -> tokio::sync::mpsc::UnboundedSender<Cmd> {
    let (cmd_tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Cmd>();
    std::thread::Builder::new()
        .name("engine".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
            let handle = rt.handle().clone();
            rt.block_on(async move {
                let yt = Yt::new();
                let resolved = Resolved::default();
                let videos = Videos::default();
                {
                    let y = yt.clone();
                    tokio::spawn(async move { y.warm().await });
                }
                // one HTTP client for all song streams: kept-alive connections make later starts faster
                let client = reqwest::Client::builder()
                    .connect_timeout(Duration::from_secs(10))
                    .timeout(Duration::from_secs(20))
                    .build()
                    .unwrap_or_default();
                // listen together: the one open connection to the relay
                let mut room_task: Option<tokio::task::AbortHandle> = None;
                while let Some(cmd) = rx.recv().await {
                    if let Cmd::Room(room) = cmd {
                        if let Some(t) = room_task.take() {
                            t.abort();
                        }
                        if let Some(room) = room {
                            let c = client.clone(); // (the shared one: a second client costs ~3 MB)
                            let (t1, w1, t2, w2) = (tx.clone(), wake.clone(), tx.clone(), wake.clone());
                            let heard = move |h: Heard| {
                                let _ = t1.send(Msg::Heard(h));
                                w1();
                            };
                            let up = move |u: bool| {
                                let _ = t2.send(Msg::RoomUp(u));
                                w2();
                            };
                            room_task = Some(tokio::spawn(together::listen(c, room, heard, up)).abort_handle());
                        }
                        continue;
                    }
                    let (yt, tx, wake, client, handle, resolved, videos) =
                        (yt.clone(), tx.clone(), wake.clone(), client.clone(), handle.clone(), resolved.clone(), videos.clone());
                    tokio::spawn(async move {
                        let msg = match cmd {
                            Cmd::Room(_) => return,
                            Cmd::Video { track, next } => {
                                let t0 = Instant::now();
                                let video = videos.get(&yt, &track).await;
                                crate::selftest::log(&format!("video lookup {} next={next}: {} ms, music video {:?}", track.id, t0.elapsed().as_millis(), video.as_ref().ok().and_then(|v| v.mv.as_ref()).map(|m| &m.id)));
                                Msg::Video { id: track.id, next, video }
                            }
                            Cmd::Home { key, params, next } => {
                                let home = crate::feed::home(&client, params.as_deref(), next.as_ref().map(|(t, v)| (t.as_str(), v.as_str()))).await;
                                Msg::Home { key, home }
                            }
                            Cmd::Say { room, note } => match together::say(&client, &room, &note).await {
                                Ok(()) => return,
                                Err(e) => Msg::Error(e),
                            },
                            Cmd::Search { q, token } => match search_warm(&yt, &q).await {
                                Ok((items, corrected)) => Msg::Songs { token, items, corrected },
                                Err(error) => Msg::SearchFailed { token, error },
                            },
                            Cmd::SearchItems { q, kind, token } => match yt.search_items(&q, kind).await {
                                Ok(items) => Msg::Items { token, kind, items },
                                Err(error) => Msg::SearchFailed { token, error },
                            },
                            Cmd::Suggest { q } => match yt.suggest(&q).await {
                                Ok(terms) => Msg::Suggest { q, terms },
                                Err(e) => {
                                    crate::selftest::log(&format!("suggest {q:?}: {e}"));
                                    return; // suggestions are a nicety: stay quiet
                                }
                            },
                            Cmd::Page { kind, id } => match yt.page(kind, &id).await {
                                Ok(page) => Msg::Page { kind, id, page },
                                Err(error) => Msg::PageFailed { kind, id, error },
                            },
                            Cmd::SearchVideos { q, token } => match yt.search_videos(&q).await {
                                Ok(items) => Msg::Videos { token, items },
                                Err(error) => Msg::SearchFailed { token, error },
                            },
                            Cmd::Shelves { key, what } => {
                                let r = match what {
                                    ShelfReq::Related(id) => yt.related(&id).await,
                                    ShelfReq::Charts => yt.charts().await,
                                    ShelfReq::Genre(id) => yt.genre(&id).await,
                                    ShelfReq::NewAlbums => yt.new_albums().await.map(|items| vec![Shelf { title: "New releases".into(), tracks: Vec::new(), items }]),
                                };
                                match r {
                                    Ok(shelves) => Msg::Shelves { key, shelves },
                                    Err(_) => Msg::ShelvesFailed { key }, // a nicety: the row just doesn't show
                                }
                            }
                            Cmd::Lyrics { track } => {
                                let t0 = Instant::now();
                                let lyrics = yt.lyrics(&track).await.map(Arc::new);
                                crate::selftest::log(&format!("lyrics {}: {} ms, {:?}", track.id, t0.elapsed().as_millis(), lyrics.as_ref().map(|l| (&l.source, l.synced, l.lines.len()))));
                                Msg::Lyrics { id: track.id, lyrics }
                            }
                            Cmd::Genres => Msg::Genres(yt.genres().await),
                            Cmd::Radio { id, token } => Msg::Radio { token, result: yt.radio(&id).await },
                            Cmd::Mix { radio_id, title, token } => Msg::Mix { token, title, result: yt.mix(&radio_id).await },
                            Cmd::Prefetch { id } => {
                                if let Ok(a) = resolved.audio(&yt, &id).await
                                    && resolved.head(&id).is_none()
                                        && let Some(h) = stream::fetch_head(&client, &a.url, a.size).await {
                                            resolved.put_head(&id, h);
                                        }
                                return; // nothing to show
                            }
                            Cmd::Load { track, token, start_at, reuse, local, level } => {
                                let t0 = Instant::now();
                                let got = match (reuse, local) {
                                    (Some((s, g)), _) => Ok((s, g, None)),
                                    (None, Some(path)) => match Stream::from_file(&path) {
                                        Ok(s) => Ok((s, 1.0, None)),
                                        Err(e) => Err(format!("Couldn't open the downloaded file: {e}")),
                                    },
                                    (None, None) => resolved.audio(&yt, &track.id).await.map(|a| {
                                        let g = if level { level_gain(a.loudness_db) } else { 1.0 };
                                        (Stream::start(&handle, client, a.url.clone(), a.size, resolved.head(&track.id)), g, a.secs)
                                    }),
                                };
                                match got {
                                    Ok((stream, gain, secs)) => {
                                        let resolve_ms = t0.elapsed().as_millis() as u64;
                                        Msg::Loaded { token, slot: deck::spawn(token, stream, start_at, gain), resolve_ms, secs }
                                    }
                                    Err(error) => {
                                        resolved.forget(&track.id);
                                        Msg::LoadFailed { token, track, error }
                                    }
                                }
                            }
                            Cmd::Download { track, dir, name, progress } => {
                                let res = match resolved.audio(&yt, &track.id).await {
                                    Ok(a) => downloads::fetch_to_file(&client, &a.url, a.size, &dir, &name, progress).await,
                                    Err(e) => Err(e),
                                };
                                match res {
                                    Ok(bytes) => Msg::Downloaded { track, name, bytes },
                                    Err(error) => {
                                        resolved.forget(&track.id);
                                        Msg::DownloadFailed { track, error }
                                    }
                                }
                            }
                        };
                        let _ = tx.send(msg);
                        wake();
                    });
                }
            });
        })
        .expect("engine thread");
    cmd_tx
}
