//! The interface and the playback rules.
//!
//! Layout (youtube.com's, dark theme): the top bar with the search box, the guide on
//! the left (Home, Explore, your library and playlists; full or the mini rail), the page
//! (Home's grid of cards, the watch page, search results, channel and playlist pages)
//! and YouTube Music's player bar along the bottom. The drawing is in `app/`: `look`
//! (colours and small pieces), `shell` (bars, guide), `home`, `watch` and `lists`.
//!
//! Playback: clicking a song in a list plays it and lines up the rest of that list
//! ("Next from ..."); "Play next" / "Add to queue" go into your own queue, which always
//! plays first. When everything has played, Autoplay keeps going with YouTube Music's
//! radio for the last song. A song played on its own (or "Start mix", or an artist's
//! / playlist's Mix button) plays as a YouTube mix: the queue panel then shows it whole,
//! played songs included, like YouTube's mix panel. The next song is fetched and decoded ~25 s before the end
//! of the current one, so it starts on the very next sample.
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use egui::{Align2, Color32, CornerRadius, Rect, RichText, Stroke, Ui, Vec2, pos2, vec2};

mod find;
mod home;
mod keys;
mod lists;
mod look;
#[cfg(test)]
mod regression;
mod session;
mod shell;
use session::SleepTimer;
mod undo;
mod watch;
use undo::Undo;

use look::*;

use crate::art::Art;
use crate::deck::{self, Deck, Slot};
use crate::downloads::{self, Progress};
use crate::engine::{self, Cmd, Msg, ShelfReq};
use crate::library::Library;
use crate::selftest::{self, Auto};
use crate::settings::{Repeat, Settings};
use crate::smtc::{Button, Smtc};
use crate::together::{Heard, Note, Room, unix_ms};
use crate::yt::{Genre, Item, Kind, Page, Shelf, Track};

// ---------- state ----------

#[derive(Clone, PartialEq, Debug)]
enum View {
    Home,
    Search,
    Page(Kind, String),
    Liked,
    Downloads,
    Playlist(usize),
    Recent,
    Explore,
    /// A mood / genre: (id, name)
    Genre(String, String),
    /// The song playing, big, with its mix / queue and related songs.
    Watch,
    Queue,
    /// "You": history, your playlists.
    Library,
}

/// Where a list of songs on screen comes from (what "Play" lines up).
#[derive(Clone, PartialEq, Debug)]
enum Src {
    Search,
    Local,
    Page(Kind, String),
    Liked,
    Downloads,
    Playlist(usize),
    Recent,
    UserQueue,
    UpNext,
    /// The mix's songs already played, then the one playing.
    Mix,
    Videos,
    /// A Home / Explore row: (shelves key, row index)
    Shelf(String, usize),
}

enum Act {
    Play(Src, usize),
    /// Play this song and the YouTube mix made from it.
    StartMix(Track),
    PlayNext(Track),
    Queue(Track),
    AddTo(usize, Track),
    NewPlaylistWith(Track),
    Like(Track),
    Download(Track),
    Undownload(String),
    Open(Kind, String),
    Remove(Src, usize),
    Move(Src, usize, isize),
    /// A song clicked on a page: do this, then show the watch page (the song playing
    /// pauses / resumes instead).
    Click(Track, Box<Act>),
    /// Copy the song's link.
    Share(Track),
    /// Play a list from the top (`true`: shuffled).
    PlayList(Src, usize, bool),
    /// A mix by its radio id, with its title.
    PlayMix(String, String),
    DownloadAll(Vec<Track>),
    /// Save these songs as your own playlist, with this name.
    SaveAs(String, Vec<Track>),
    QueueAll(Vec<Track>),
    DeletePlaylist(usize),
    ClearHistory,
    ClearQueue(bool),
    SaveQueue,
    Toggle,
    VideoWindow,
}

struct Loading {
    track: Track,
    start_at: f64,
    seek_to: Option<f64>,
    token: u64,
}

/// A YouTube mix playing, shown whole like YouTube's panel: the songs already played
/// (`done`, oldest first), the one playing, then Up next. Autoplay keeps it going.
#[derive(Debug)]
struct Mix {
    title: String,
    done: Vec<Track>,
}

impl Mix {
    fn new(title: String) -> Mix {
        Mix { title, done: Vec::new() }
    }

    fn of(t: &Track) -> Mix {
        Mix::new(format!("Mix - {}", t.title))
    }

    /// `t` finished (or was skipped past): it stays in the list, above the one playing.
    fn played(&mut self, t: Track) {
        if self.done.last().is_some_and(|x| x.id == t.id) {
            return;
        }
        self.done.push(t);
        if self.done.len() > 200 {
            self.done.remove(0);
        }
    }

    /// Go back to played song `i`: it is returned, and the songs after it (the one
    /// playing included) go back in front of Up next, in order.
    fn back_to(&mut self, i: usize, now: Option<Track>, up_next: &mut VecDeque<Track>) -> Option<Track> {
        if i >= self.done.len() {
            return None;
        }
        let mut after = self.done.split_off(i);
        let t = after.remove(0);
        after.extend(now);
        for x in after.into_iter().rev() {
            up_next.push_front(x);
        }
        Some(t)
    }
}

struct Preload {
    track: Track,
    token: u64,
    slot: Option<Arc<Slot>>,
    /// Came from the user's queue (else from Up next / repeat).
    from_user: bool,
    repeat_one: bool,
}

/// The video (src/bin/siege-music-video.rs): its own process, so the player never loads
/// a graphics driver. Inside the watch page's player area (a child window of ours), or
/// popped out in its own window. Fed the song's clock over a pipe; tells us about clicks
/// and keys on its stdout.
struct VideoWin {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    /// its stdout, a line at a time (read on a thread)
    out: Receiver<String>,
    /// the song whose video is shown (or being looked up)
    for_id: String,
    /// what we last told it: (playing, pos, when)
    told: Option<(bool, f64, Instant)>,
    /// the song after this one, told to it to get ready
    next_for: String,
    /// inside our window (else popped out)
    embedded: bool,
    /// what we last told it: shown, and where (physical client pixels)
    shown: bool,
    rect: Option<(i32, i32, i32, i32)>,
    full: bool,
}

/// Listen together (src/together.rs): the session we're in.
struct Together {
    room: Room,
    /// tells our notes from friends'
    me: u64,
    /// started it: answers newcomers with where the session is
    host: bool,
    /// connected to the relay
    up: bool,
    /// (time, sender) of the newest note sent or followed: older notes are stale
    last: (u64, u64),
    /// what we last told or followed: (song, playing, pos, when) - a change from it is news
    told: Option<(String, bool, f64, Instant)>,
    /// following a note: the next settled state is the note's, not news
    quiet: bool,
    want_say: bool,
    said_at: Instant,
    /// where the session should be (song, pos, when), for a few drift checks after a change
    target: Option<(String, f64, Instant)>,
    checks: u8,
    next_check: Instant,
    /// the next song a note lined up at the front of the queue
    lined_up: Option<String>,
    friends: HashSet<u64>,
}

struct DlJob {
    track: Track,
    progress: Arc<Progress>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Tab {
    Songs,
    /// All of YouTube, not just music
    Videos,
    Albums,
    Artists,
    Playlists,
    Library,
}

impl Tab {
    fn kind(self) -> Option<Kind> {
        match self {
            Tab::Songs | Tab::Videos | Tab::Library => None,
            Tab::Albums => Some(Kind::Album),
            Tab::Artists => Some(Kind::Artist),
            Tab::Playlists => Some(Kind::Playlist),
        }
    }
}

/// Games during which downloads wait (so they never cost you ping).
const GAMES: &[&str] = &[
    "escapefromtarkov.exe",
    "escapefromtarkov_be.exe",
    "rainbowsix.exe",
    "rainbowsix_be.exe",
    "rainbowsix_vulkan.exe",
    "cs2.exe",
    "valorant-win64-shipping.exe",
    "r5apex.exe",
    "fortniteclient-win64-shipping.exe",
    "cod.exe",
];

fn game_running() -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return false };
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut found = false;
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            let name = String::from_utf16_lossy(&e.szExeFile[..n]).to_ascii_lowercase();
            if GAMES.contains(&name.as_str()) {
                found = true;
                break;
            }
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
        found
    }
}

/// A small fast random generator for shuffling (no crate needed).
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn shuffle<T>(&mut self, v: &mut [T]) {
        for i in (1..v.len()).rev() {
            let j = (self.next() % (i as u64 + 1)) as usize;
            v.swap(i, j);
        }
    }
}

pub struct App {
    ctx: egui::Context,
    cmd: tokio::sync::mpsc::UnboundedSender<Cmd>,
    msgs: Receiver<Msg>,
    msg_tx: Sender<Msg>,
    events: Receiver<deck::Event>,
    deck: Deck,
    art: Art,
    lib: Library,
    /// playlists.json's time as we last read/wrote it: a newer one (the Spotify import) is reloaded
    lib_stamp: Option<std::time::SystemTime>,
    lib_checked: Instant,
    dl: downloads::Index,
    /// downloads that failed this session (for the selftest)
    dl_failed: usize,
    /// the song (token) already handed to the disk cache
    kept: Option<u64>,
    together: Option<Together>,
    video: Option<VideoWin>,
    video_tried: bool,
    /// a session link seen on the clipboard: offer to join
    offer: Option<Room>,
    offered: String,
    room_input: String,
    /// the song changed by itself (it ended): a guest doesn't announce that
    auto_advanced: bool,
    set: Settings,
    smtc: Option<Smtc>,
    smtc_timeline_at: Instant,
    test: Option<(selftest::Shared, Receiver<Auto>)>,
    rng: Rng,

    // navigation
    view: View,
    back: Vec<View>,
    // search
    query: String,
    typed_at: Option<Instant>,
    searched: HashMap<Tab, String>,
    tab: Tab,
    songs: Vec<Track>,
    videos: Vec<Track>,
    /// Home / Explore rows by key (`rel:<song>`, `charts`, `genre:<id>`, `new`), with when they came
    shelves: HashMap<String, (Instant, Vec<Shelf>)>,
    shelf_wait: HashSet<String>,
    /// lyrics by song id, with when they came (None: none found); this run only
    lyrics: HashMap<String, (Instant, Option<Arc<crate::lyrics::Lyrics>>)>,
    lyrics_wait: HashSet<String>,
    /// the watch page's side panel shows the lyrics (else up next)
    side_lyrics: bool,
    /// the lyric line last scrolled into view (song id, line): it scrolls when that changes
    lyric_seen: Option<(String, usize)>,
    genres: Vec<Genre>,
    genres_asked: bool,
    genres_failed: bool,
    items: HashMap<Tab, Vec<Item>>,
    corrected: Option<String>,
    searching: HashMap<Tab, u64>,
    search_errors: HashMap<Tab, String>,
    local_hits: Vec<Track>,
    filter: String,
    filtered_rows: Option<(Src, String, Vec<usize>)>,
    collection: Option<find::Collection>,
    suggest: Vec<String>,
    suggest_for: String,
    focus_search: bool,
    pages: HashMap<(Kind, String), Page>,
    page_wait: HashSet<(Kind, String)>,
    // playback
    now: Option<Track>,
    now_slot: Option<Arc<Slot>>,
    /// Paused at start-up on the last song: Play resumes it from here.
    resume_at: Option<f64>,
    loading: Option<Loading>,
    preload: Option<Preload>,
    token: u64,
    paused: bool,
    user_q: VecDeque<Track>,
    up_next: VecDeque<Track>,
    up_next_name: String,
    /// The list the music came from, for Repeat all.
    context: Vec<Track>,
    unshuffled: Option<Vec<String>>,
    played: Vec<Track>,
    radio_for: Option<(String, u64)>,
    waiting_radio: bool,
    sleep: SleepTimer,
    checkpoint: Instant,
    mix: Option<Mix>,
    /// the mix asked for (radio id), until it comes
    mix_wait: Option<u64>,
    /// the mix song the panel last scrolled to
    mix_scrolled: Option<String>,
    fails: u32,
    seek_preview: Option<f32>,
    vol_before_mute: f32,
    hovered_since: Option<(String, Instant)>,
    prefetched: HashMap<String, Instant>,
    // downloads
    dl_queue: VecDeque<Track>,
    dl_active: Option<DlJob>,
    gaming: bool,
    game_checked: Instant,
    // ui
    home: home::HomeState,
    /// The watch page's player area this frame (where the video goes).
    watch_rect: Option<Rect>,
    /// The guide shown over the watch page (hidden there by default, like YouTube).
    watch_guide: bool,
    /// The watch page's mix / queue panel open.
    panel_open: bool,
    /// An artist page's tab: Home, Songs, Albums.
    artist_tab: u8,
    /// Artists' round pictures seen in results (artist id -> URL).
    avatars: HashMap<String, String>,
    /// The search suggestions open (and the pointer over them).
    suggest_open: bool,
    suggest_hover: bool,
    /// Tests: the page scrolling by itself (points a second, since when).
    test_scroll: Option<(f32, Instant)>,
    /// The equalizer / listen-together panel open (it would be under the video).
    top_popup_open: bool,
    /// The video program couldn't start: don't try every frame.
    video_failed: bool,
    /// The window is minimized: no clock ticks, nothing drawn.
    pub hidden: bool,
    renaming: Option<(usize, String)>,
    status: Option<(String, Instant)>,
    undo: Option<Box<Undo>>,
    close: bool,
    /// Updates from GitHub (src/update.rs); `upd_seen`: the state last acted on.
    upd: crate::update::Updater,
    upd_seen: u64,
    /// The update last announced (one snackbar per new build, not one per check).
    upd_told: String,
    /// When to look for an update next (the automatic check).
    upd_next: Instant,
    /// When to hand back the memory touched only while starting (or before minimizing):
    /// once, 20 s after the start and 2 s after each minimize
    trim_at: Option<Instant>,
    was_hidden: bool,
    dirty_at: Option<Instant>,
    full_size: Option<Vec2>,
    hwnd: Option<isize>,
    // selftest bookkeeping
    clicked_at: HashMap<u64, Instant>,
    starts: Vec<(u64, u64, u64, u64)>,
    resolve_ms: HashMap<u64, u64>,
    advanced: Vec<u64>,
    frames: u64,
    max_frame_ms: f64,
}

impl App {
    pub fn new(ctx: egui::Context, test: Option<(selftest::Shared, Receiver<Auto>)>) -> App {
        Self::init(ctx, test, None)
    }

    fn init(ctx: egui::Context, test: Option<(selftest::Shared, Receiver<Auto>)>, commands: Option<tokio::sync::mpsc::UnboundedSender<Cmd>>) -> App {
        style(&ctx);
        let (msg_tx, msgs) = channel();
        let c2 = ctx.clone();
        let cmd = commands.unwrap_or_else(|| engine::start(msg_tx.clone(), move || c2.request_repaint()));
        let (ev_tx, events) = channel();
        let c3 = ctx.clone();
        let deck = Deck::new(ev_tx, move || c3.request_repaint());
        // a test run never reads or writes the owner's settings, playlists or downloads
        let testing = test.is_some();
        let mut set = if testing { Settings::default() } else { Settings::load() };
        let mut lib = if testing { Library::default() } else { Library::load() };
        // screenshots of a lived-in Home: a test run can borrow a history and a library
        // (read only, from files the test names; never the owner's)
        if testing && !cfg!(test) {
            if let Some(p) = std::env::var_os("SIEGE_MUSIC_TEST_HISTORY")
                && let Some(s) = std::fs::read(p).ok().and_then(|b| serde_json::from_slice::<Settings>(&b).ok())
            {
                set.history = s.history;
            }
            if let Some(p) = std::env::var_os("SIEGE_MUSIC_TEST_LIBRARY") {
                lib = Library::load_from(std::path::Path::new(&p));
            }
        }
        let dl = if testing { downloads::Index::default() } else { downloads::Index::load() };
        deck.set_volume(if testing { 0.0 } else { set.volume });
        deck.set_eq(set.eq_on, set.eq);
        if !testing || std::env::var_os("SIEGE_MUSIC_TEST_CACHE").is_some() {
            crate::cache::get().set_limit(set.cache_mb as u64 * 1048576);
        }
        let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1) | 1;
        let upd = {
            let c = ctx.clone();
            crate::update::Updater::new(move || c.request_repaint())
        };
        let mut app = App {
            art: Art::new(ctx.clone()),
            ctx,
            cmd,
            msgs,
            msg_tx,
            events,
            deck,
            lib_stamp: lib_file_time(),
            lib_checked: Instant::now(),
            lib,
            dl,
            dl_failed: 0,
            kept: None,
            together: None,
            video: None,
            video_tried: false,
            offer: None,
            offered: String::new(),
            room_input: String::new(),
            auto_advanced: false,
            smtc: None,
            smtc_timeline_at: Instant::now(),
            test,
            rng: Rng(seed),
            view: View::Home,
            back: Vec::new(),
            query: String::new(),
            typed_at: None,
            searched: HashMap::new(),
            tab: Tab::Songs,
            songs: Vec::new(),
            items: HashMap::new(),
            videos: Vec::new(),
            shelves: HashMap::new(),
            shelf_wait: HashSet::new(),
            lyrics: HashMap::new(),
            lyrics_wait: HashSet::new(),
            side_lyrics: false,
            lyric_seen: None,
            genres: Vec::new(),
            genres_asked: false,
            genres_failed: false,
            corrected: None,
            searching: HashMap::new(),
            search_errors: HashMap::new(),
            local_hits: Vec::new(),
            filter: String::new(),
            filtered_rows: None,
            collection: None,
            suggest: Vec::new(),
            suggest_for: String::new(),
            focus_search: false,
            pages: HashMap::new(),
            page_wait: HashSet::new(),
            now: None,
            now_slot: None,
            resume_at: None,
            loading: None,
            preload: None,
            token: 0,
            paused: true,
            user_q: VecDeque::new(),
            up_next: VecDeque::new(),
            up_next_name: String::new(),
            context: Vec::new(),
            unshuffled: None,
            played: Vec::new(),
            radio_for: None,
            waiting_radio: false,
            sleep: SleepTimer::Off,
            checkpoint: Instant::now(),
            mix: None,
            mix_wait: None,
            mix_scrolled: None,
            fails: 0,
            seek_preview: None,
            vol_before_mute: 0.7,
            hovered_since: None,
            prefetched: HashMap::new(),
            dl_queue: VecDeque::new(),
            dl_active: None,
            gaming: false,
            game_checked: Instant::now() - Duration::from_secs(60),
            home: home::HomeState::default(),
            watch_rect: None,
            watch_guide: false,
            panel_open: true,
            artist_tab: 0,
            avatars: HashMap::new(),
            suggest_open: false,
            suggest_hover: false,
            test_scroll: None,
            top_popup_open: false,
            video_failed: false,
            hidden: false,
            renaming: None,
            status: None,
            undo: None,
            close: false,
            upd,
            upd_seen: 0,
            upd_told: String::new(),
            // the first look a little after the start, out of the way of the first song
            upd_next: Instant::now() + Duration::from_secs(20),
            trim_at: Some(Instant::now() + Duration::from_secs(20)),
            was_hidden: false,
            dirty_at: None,
            full_size: None,
            hwnd: None,
            clicked_at: HashMap::new(),
            starts: Vec::new(),
            resolve_ms: HashMap::new(),
            advanced: Vec::new(),
            frames: 0,
            max_frame_ms: 0.0,
            set,
        };
        // listen-together test: two test players in one session
        if testing && !cfg!(test) && let Some(room) = std::env::var("SIEGE_MUSIC_TEST_ROOM").ok().as_deref().and_then(Room::parse) {
            if std::env::var("SIEGE_MUSIC_TEST_ROLE").is_ok_and(|r| r == "host") {
                app.enter_room(room, true);
            } else {
                app.join_session(room);
            }
        }
        // carry on where you left off: last song paused at its spot, the queue as it was
        if !testing {
            app.restore_session();
            if app.set.mini {
                app.set.mini = false;
                app.toggle_mini();
            }
            if app.set.on_top {
                app.ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(egui::WindowLevel::AlwaysOnTop));
            }
        }
        if !testing {
            let warning = [&app.set.store, &app.lib.store, &app.dl.store].into_iter()
                .filter_map(|s| s.as_ref()).find_map(|s| s.warning.clone());
            if let Some(warning) = warning { app.say(warning); }
        }
        app
    }

    pub fn wants_close(&self) -> bool {
        self.close
    }

    pub fn on_exit(&mut self) {
        if self.test.is_some() {
            return;
        }
        self.save_settings();
        if let Some(j) = &self.dl_active {
            j.progress.cancel.store(true, Ordering::Relaxed);
        }
        crate::cache::get().save_if_changed();
        self.close_video();
    }

    fn download_update(&mut self) {
        self.say(match crate::update::open_download() {
            Ok(()) => "Close Siege Music before running SiegeMusicSetup.exe",
            Err(e) => e,
        });
    }

    /// The automatic check, and a snackbar line when the updater gets somewhere.
    fn update_tick(&mut self) {
        if self.test.is_some() {
            return;
        }
        if self.set.update_check {
            let now = Instant::now();
            if now >= self.upd_next {
                self.upd.check(true);
                self.upd_next = now + Duration::from_secs(6 * 3600);
            }
            self.ctx.request_repaint_after(self.upd_next.saturating_duration_since(now));
        }
        let (st, g) = self.upd.state();
        if g == self.upd_seen {
            return;
        }
        self.upd_seen = g;
        use crate::update::State;
        match st {
            State::Ready(f) if f.version != self.upd_told => {
                self.upd_told = f.version.clone();
                self.say(format!("Update ready: {}", f.version));
            }
            State::Failed(e) => self.say(e),
            _ => {}
        }
    }

    pub fn attach_window(&mut self, hwnd: isize) {
        self.hwnd = Some(hwnd);
        if self.test.is_some() {
            return; // media keys belong to the owner's real player
        }
        let (tx, ctx) = (self.msg_tx.clone(), self.ctx.clone());
        self.smtc = Smtc::new(hwnd, move |b| {
            let _ = tx.send(Msg::Media(b));
            ctx.request_repaint();
        })
        .ok();
    }

    fn save_settings(&mut self) {
        self.snapshot();
        self.checkpoint = Instant::now();
        match self.set.save() {
            Ok(()) => self.dirty_at = None,
            Err(e) => {
                self.say(format!("Couldn't save playback settings: {e}"));
                self.dirty_at = Some(Instant::now() + Duration::from_secs(25));
            }
        }
        self.set.context.clear();
        self.set.queue.clear();
        self.set.unshuffled = None;
        self.set.mix_done.clear();
    }

    fn dirty(&mut self) {
        self.dirty_at.get_or_insert_with(Instant::now);
    }

    fn say(&mut self, s: impl Into<String>) {
        self.undo = None;
        self.status = Some((s.into(), Instant::now()));
    }

    fn save_lib(&mut self) {
        self.invalidate_library();
        if self.test.is_some() {
            return;
        }
        if let Err(e) = self.lib.save() {
            self.say(e);
            return;
        }
        self.lib_stamp = lib_file_time();
    }

    /// Pick up playlists written by someone else (the Spotify import), once a second.
    fn watch_lib(&mut self) {
        if self.test.is_some() || self.lib_checked.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.lib_checked = Instant::now();
        let t = lib_file_time();
        if t.is_some() && t != self.lib_stamp {
            let updated = Library::load();
            if let Some(warning) = updated.store.as_ref().and_then(|s| s.warning.clone()) {
                self.say(warning);
                self.lib_stamp = t;
                return;
            }
            self.lib = updated;
            self.renaming = None;
            self.invalidate_library();
            self.lib_stamp = t;
            self.say("Playlists updated");
        }
    }

    fn go(&mut self, v: View) {
        if self.view != v {
            self.filter.clear();
            if v != View::Search { self.typed_at = None; }
            if !matches!(v, View::Playlist(i) if self.renaming.as_ref().is_some_and(|(ri, _)| *ri == i)) {
                self.renaming = None;
            }
            self.mix_scrolled = None;
            if matches!(v, View::Page(Kind::Artist, _)) {
                self.artist_tab = 0;
            }
            self.watch_guide = false;
            self.suggest_open = false;
            let old = std::mem::replace(&mut self.view, v);
            // the watch page isn't a place to go back to twice in a row
            if !(old == View::Watch && self.back.last() == Some(&View::Watch)) {
                self.back.push(old);
            }
            if self.back.len() > 50 {
                self.back.remove(0);
            }
        }
        if let View::Page(kind, id) = &self.view {
            let key = (*kind, id.clone());
            if !self.pages.contains_key(&key) && self.page_wait.insert(key) {
                let _ = self.cmd.send(Cmd::Page { kind: *kind, id: id.clone() });
            }
        }
    }

    fn go_back(&mut self) {
        if let Some(v) = self.back.pop() {
            self.renaming = None;
            self.mix_scrolled = None;
            self.typed_at = None;
            self.suggest_open = false;
            self.filter.clear();
            self.view = v;
            self.watch_guide = false;
        }
    }

    // ---------- search ----------

    fn search(&mut self, tab: Tab) {
        let q = self.query.trim().to_string();
        self.go(View::Search);
        if tab == Tab::Library {
            self.suggest_open = false;
            self.find_local();
            return;
        }
        if q.is_empty() || (self.searched.get(&tab) == Some(&q) && !self.search_errors.contains_key(&tab)) {
            return;
        }
        self.searched.insert(tab, q.clone());
        self.search_errors.remove(&tab);
        self.token += 1;
        let token = self.token;
        self.searching.insert(tab, token);
        let command = match (tab, tab.kind()) {
            (Tab::Videos, _) => {
                self.videos.clear();
                Cmd::SearchVideos { q, token }
            }
            (_, Some(kind)) => {
                self.items.remove(&tab);
                Cmd::SearchItems { q, kind, token }
            }
            _ => {
                self.songs.clear();
                self.corrected = None;
                Cmd::Search { q, token }
            }
        };
        if self.cmd.send(command).is_err() {
            self.searching.remove(&tab);
            self.search_errors.insert(tab, "Search unavailable".into());
        }
    }

    // ---------- playback ----------

    fn level(&self) -> bool {
        self.set.level
    }

    /// Start `t` now (dropping what played).
    fn start(&mut self, t: Track, start_at: f64) {
        self.forget_queue_undo();
        let start_at = start_at.max(0.0);
        self.drop_preload();
        if self.now_slot.take().is_some() {
            self.deck.stop();
        }
        self.waiting_radio = false;
        self.mix_wait = None;
        self.radio_for = None;
        self.resume_at = None;
        self.set.resume_next = false;
        self.seek_preview = None;
        self.paused = false;
        self.token += 1;
        let local = self.local_file(&t.id);
        if self.cmd.send(Cmd::Load { track: t.clone(), token: self.token, start_at, reuse: None, local, level: self.level() }).is_err() {
            self.loading = None;
            self.now = Some(t);
            self.resume_at = Some(start_at);
            self.pause();
            self.say("Playback unavailable. Restart Siege Music");
            return;
        }
        self.now = Some(t.clone());
        self.loading = Some(Loading { track: t, token: self.token, start_at, seek_to: None });
        if self.test.is_some() {
            self.clicked_at.insert(self.token, Instant::now());
        }
        self.dirty();
    }

    /// A downloaded or cached copy of the song (plays at once, no network).
    fn local_file(&self, id: &str) -> Option<std::path::PathBuf> {
        self.dl.file(id).or_else(|| if self.use_cache() { crate::cache::get().file(id) } else { None })
    }

    fn is_local(&self, id: &str) -> bool {
        self.dl.has(id) || (self.use_cache() && crate::cache::get().has(id))
    }

    /// The selftest measures the network path and never touches the owner's cache
    /// (unless a cache test asks for it, with its own LOCALAPPDATA).
    fn use_cache(&self) -> bool {
        self.test.is_none() || std::env::var_os("SIEGE_MUSIC_TEST_CACHE").is_some()
    }

    /// After 30 s of a streamed song: keep it in the disk cache (written once, from
    /// what was downloaded to play it). Checked each frame; cheap.
    fn keep_in_cache(&mut self) {
        let Some(slot) = &self.now_slot else { return };
        if self.kept == Some(slot.token) || self.deck.pos() < 30.0 {
            return;
        }
        self.kept = Some(slot.token);
        if !self.use_cache() {
            return;
        }
        if let Some(t) = &self.now
            && !self.dl.has(&t.id)
        {
            crate::cache::get().keep(&t.id, slot.stream());
        }
    }

    fn drop_preload(&mut self) {
        if self.preload.take().is_some() {
            self.deck.clear_next();
        }
    }

    /// Play song `i` of a list and line up the rest of it.
    fn play_list(&mut self, name: &str, list: Vec<Track>, i: usize) {
        let Some(t) = list.get(i).cloned() else { return };
        self.set.autoplay_ids.clear();
        self.context = list.clone();
        let rest: Vec<Track> = if self.set.shuffle {
            let mut r: Vec<Track> = list.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, t)| t.clone()).collect();
            self.unshuffled = Some(r.iter().map(|t| t.id.clone()).collect());
            self.rng.shuffle(&mut r);
            r
        } else {
            self.unshuffled = None;
            list[i + 1..].to_vec()
        };
        self.up_next = rest.into();
        self.up_next_name = name.to_string();
        self.radio_for = None;
        self.mix = None;
        self.mix_wait = None;
        self.push_played();
        self.start(t, 0.0);
        self.dirty();
    }

    /// Play one song and the YouTube mix made from it (asked for at once, alongside
    /// the song, so the list fills while it starts).
    fn play_single(&mut self, t: Track) {
        self.set.autoplay_ids.clear();
        self.context.clear();
        self.up_next.clear();
        self.unshuffled = None;
        self.push_played();
        let m = Mix::of(&t);
        self.up_next_name = m.title.clone();
        self.mix = Some(m);
        self.mix_wait = None;
        self.radio_for = None;
        self.start(t, 0.0);
        if self.set.autoplay {
            self.ask_radio();
        }
        self.dirty();
    }

    /// A mix by its id (an artist's, a playlist's): it plays when its songs come.
    fn play_mix(&mut self, radio_id: String, title: String) {
        self.token += 1;
        self.mix_wait = Some(self.token);
        self.say(format!("Starting {title}..."));
        if self.cmd.send(Cmd::Mix { radio_id, title, token: self.token }).is_err() {
            self.mix_wait = None;
            self.say("Couldn’t load mix");
        }
    }

    fn push_played(&mut self) {
        if self.loading.is_none() && let Some(n) = self.now.clone() {
            if let Some(m) = &mut self.mix {
                m.played(n.clone());
            }
            self.played.push(n);
            if self.played.len() > 200 {
                self.played.remove(0);
            }
        }
    }

    fn remember_recent(&mut self, t: &Track) {
        self.invalidate_library();
        self.set.history.retain(|x| x.id != t.id);
        self.set.history.insert(0, t.clone());
        self.set.history.truncate(60);
    }

    /// What plays after the current song (without taking it).
    fn upcoming(&self) -> Option<(Track, bool)> {
        if let Some(t) = self.user_q.front() {
            return Some((t.clone(), true));
        }
        if let Some(t) = self.up_next.front() {
            return Some((t.clone(), false));
        }
        None
    }

    /// Take the next song off the queues.
    fn take_next(&mut self) -> Option<Track> {
        if let Some(t) = self.user_q.pop_front() {
            return Some(t);
        }
        if self.up_next.is_empty() && self.set.repeat == Repeat::All && !self.context.is_empty() {
            let mut all = self.context.clone();
            if self.set.shuffle {
                self.unshuffled = Some(all.iter().map(|t| t.id.clone()).collect());
                self.rng.shuffle(&mut all);
            }
            self.up_next = all.into();
        }
        let t = self.up_next.pop_front()?;
        self.set.autoplay_ids.remove(&t.id);
        Some(t)
    }

    fn next(&mut self) {
        self.resume_at = None;
        // ready and waiting: switch on the next sample
        self.mix_wait = None;
        self.set.resume_next = false;
        if let Some(p) = &self.preload
            && p.slot.is_some() && !p.repeat_one
            && self.upcoming().is_some_and(|(t, u)| t.id == p.track.id && u == p.from_user)
        {
            let tok = p.token;
            if self.deck.skip_to_next() {
                if self.test.is_some() {
                    self.clicked_at.insert(tok, Instant::now());
                }
                self.paused = false;
                self.advanced_to(tok, false);
                return;
            }
        }
        match self.take_next() {
            Some(t) => {
                self.push_played();
                self.start(t, 0.0);
            }
            None => {
                self.drop_preload();
                self.deck.stop();
                self.now_slot = None;
                self.loading = None;
                self.paused = true;
                if self.set.autoplay && self.now.is_some() {
                    self.waiting_radio = true;
                    self.paused = false;
                    self.ask_radio();
                    self.say("Finding more songs like this...");
                }
            }
        }
        self.dirty();
    }

    fn prev(&mut self) {
        let mix_back = self.mix.as_ref().is_some_and(|m| !m.done.is_empty());
        if self.shown_pos() > 3.0 || (self.played.is_empty() && !mix_back) {
            self.seek(0.0);
            return;
        }
        // in a mix: one song back up the list
        if let Some(m) = &mut self.mix
            && !m.done.is_empty() {
                let i = m.done.len() - 1;
                if let Some(t) = m.back_to(i, self.now.take(), &mut self.up_next) {
                    if self.played.last().is_some_and(|p| p.id == t.id) {
                        self.played.pop();
                    }
                    self.start(t, 0.0);
                    self.dirty();
                }
                return;
            }
        if let Some(t) = self.played.pop() {
            if let Some(n) = self.now.take() {
                self.user_q.push_front(n);
            }
            self.start(t, 0.0);
        }
    }

    fn toggle(&mut self) {
        self.mix_wait = None;
        if self.loading.is_some() {
            self.paused = !self.paused;
            self.dirty();
        } else if self.waiting_radio {
            self.pause();
        } else if self.set.resume_next || (self.now.is_none() && self.upcoming().is_some()) {
            self.next();
        } else if self.now_slot.is_some() {
            if self.paused {
                self.paused = false;
                self.deck.set_paused(false);
                self.dirty();
            } else {
                self.pause();
            }
        } else if let Some(t) = self.now.clone() {
            self.start(t, self.resume_at.unwrap_or(0.0));
        } else if self.view == View::Search && self.searched.get(&self.tab).is_some_and(|q| q == self.query.trim()) {
            match self.tab {
                Tab::Songs => self.apply(Act::Play(Src::Search, 0)),
                Tab::Videos => self.apply(Act::Play(Src::Videos, 0)),
                Tab::Library => self.apply(Act::Play(Src::Local, 0)),
                _ => {}
            }
        }
    }

    fn seek(&mut self, secs: f64) {
        if !secs.is_finite() { return; }
        let dur = self.duration();
        let secs = if dur > 0.0 { secs.clamp(0.0, (dur - 0.05).max(0.0)) } else { secs.max(0.0) };
        self.set.resume_next = false;
        if let Some(load) = &mut self.loading {
            load.seek_to = Some(secs);
        } else if self.now_slot.is_some() {
            self.deck.seek(secs);
        } else if self.now.is_some() {
            self.resume_at = Some(secs);
        }
        self.dirty();
    }

    fn duration(&self) -> f64 {
        self.now.as_ref().and_then(|t| t.secs).unwrap_or(0) as f64
    }

    fn ask_radio(&mut self) {
        let Some(n) = self.now.as_ref() else { return };
        if self.radio_for.as_ref().is_some_and(|(id, _)| id == &n.id) {
            return;
        }
        self.token += 1;
        self.radio_for = Some((n.id.clone(), self.token));
        if self.cmd.send(Cmd::Radio { id: n.id.clone(), token: self.token }).is_err() {
            self.radio_result(self.token, Err("Player unavailable".into()));
        }
    }

    fn set_shuffle(&mut self, on: bool) {
        if self.set.shuffle == on { return; }
        self.set.shuffle = on;
        if on {
            let mut v: Vec<Track> = self.up_next.drain(..).collect();
            self.unshuffled = Some(v.iter().map(|t| t.id.clone()).collect());
            self.rng.shuffle(&mut v);
            self.up_next = v.into();
        } else if let Some(orig) = self.unshuffled.take() {
            session::restore_order(&mut self.up_next, &orig);
        }
        self.drop_preload();
        self.dirty();
    }

    /// Keep the next song fetched and decoded before this one ends.
    fn keep_preloaded(&mut self) {
        let Some(now) = self.now.clone() else { return };
        if self.now_slot.is_none() || self.loading.is_some() || self.sleep == SleepTimer::EndOfSong {
            return;
        }
        let dur = self.duration();
        let left = dur - self.deck.pos();
        let want: Option<(Track, bool, bool)> = if self.set.repeat == Repeat::One {
            Some((now.clone(), false, true))
        } else {
            self.upcoming().map(|(t, u)| (t, u, false))
        };
        // the waiting song is no longer what comes next: drop it
        if let Some(p) = &self.preload {
            let still = want.as_ref().is_some_and(|(t, u, r1)| t.id == p.track.id && *r1 == p.repeat_one && *u == p.from_user);
            if !still {
                self.drop_preload();
            }
        }
        if self.paused { return; }
        let Some((t, from_user, repeat_one)) = want else { return };
        // resolve the next song's stream early (cheap), fetch + decode it ~25 s before the end
        if !repeat_one { self.prefetch(&t.id); }
        if self.preload.is_none() && dur > 0.0 && left < 25.0 {
            self.token += 1;
            let reuse = if repeat_one { self.now_slot.as_ref().map(|s| (s.stream().clone(), s.gain())) } else { None };
            let local = if reuse.is_none() { self.local_file(&t.id) } else { None };
            let _ = self.cmd.send(Cmd::Load { track: t.clone(), token: self.token, start_at: 0.0, reuse, local, level: self.level() });
            self.preload = Some(Preload { track: t, token: self.token, slot: None, from_user, repeat_one });
        }
    }

    fn take_messages(&mut self) {
        while let Ok(m) = self.msgs.try_recv() {
            match m {
                Msg::SearchFailed { token, error } => {
                    if let Some((&tab, _)) = self.searching.iter().find(|(_, t)| **t == token) {
                        self.searching.remove(&tab);
                        self.search_errors.insert(tab, error);
                    }
                }
                Msg::Songs { token, items, corrected } => {
                    if self.searching.get(&Tab::Songs) != Some(&token) {
                        continue; // an older search
                    }
                    self.searching.remove(&Tab::Songs);
                    self.corrected = corrected;
                    // the top results are the likeliest clicks: get their streams ready
                    for t in items.iter().take(3) {
                        self.prefetch(&t.id);
                    }
                    self.songs = items;
                }
                Msg::Items { token, kind, items } => {
                    let tab = match kind {
                        Kind::Album => Tab::Albums,
                        Kind::Artist => Tab::Artists,
                        Kind::Playlist => Tab::Playlists,
                    };
                    if self.searching.get(&tab) != Some(&token) {
                        continue;
                    }
                    self.searching.remove(&tab);
                    self.items.insert(tab, items);
                }
                Msg::Suggest { q, terms } => {
                    if self.tab != Tab::Library && q == self.query.trim() {
                        self.suggest_for = q;
                        self.suggest = terms;
                    }
                }
                Msg::Videos { token, items } => {
                    if self.searching.get(&Tab::Videos) != Some(&token) {
                        continue;
                    }
                    self.searching.remove(&Tab::Videos);
                    for t in items.iter().take(3) {
                        self.prefetch(&t.id);
                    }
                    self.videos = items;
                }
                Msg::Shelves { key, shelves } => {
                    self.shelf_wait.remove(&key);
                    self.shelves.insert(key, (Instant::now(), shelves));
                }
                Msg::ShelvesFailed { key } => {
                    // try again in 5 minutes, not every frame
                    self.shelf_wait.remove(&key);
                    self.shelves.insert(key, (Instant::now() - Duration::from_secs(25 * 60), Vec::new()));
                }
                Msg::Lyrics { id, lyrics } => {
                    self.lyrics_wait.remove(&id);
                    // a few KB a song: keep the last 50
                    if self.lyrics.len() >= 50
                        && let Some(old) = self.lyrics.iter().min_by_key(|(_, (at, _))| *at).map(|(k, _)| k.clone())
                    {
                        self.lyrics.remove(&old);
                    }
                    self.lyrics.insert(id, (Instant::now(), lyrics));
                }
                Msg::Genres(result) => {
                    self.genres = result.unwrap_or_default();
                    self.genres_failed = self.genres.is_empty();
                }
                Msg::Page { kind, id, page } => {
                    self.page_wait.remove(&(kind, id.clone()));
                    // "Play" starts with the first songs: have them ready
                    for t in page.tracks.iter().take(2) {
                        self.prefetch(&t.id);
                    }
                    self.pages.insert((kind, id), page);
                }
                Msg::PageFailed { kind, id, error } => {
                    self.page_wait.remove(&(kind, id));
                    self.say(error);
                }
                Msg::Radio { token, result } => self.radio_result(token, result),
                Msg::Mix { token, title, result } => {
                    if self.mix_wait != Some(token) { continue; }
                    self.mix_wait = None;
                    if self.status.as_ref().is_some_and(|s| s.0.starts_with("Starting")) {
                        self.status = None;
                    }
                    let items = match result {
                        Ok(items) => items,
                        Err(e) => {
                            self.say(format!("Couldn't start the mix: {e}"));
                            continue;
                        }
                    };
                    let mut items: VecDeque<Track> = items.into();
                    let Some(first) = items.pop_front() else {
                        self.say("This mix is empty.");
                        continue;
                    };
                    self.set.autoplay_ids.clear();
                    self.context.clear();
                    self.unshuffled = None;
                    if self.set.shuffle {
                        let mut v: Vec<Track> = items.drain(..).collect();
                        self.unshuffled = Some(v.iter().map(|t| t.id.clone()).collect());
                        self.rng.shuffle(&mut v);
                        items = v.into();
                    }
                    self.up_next = items;
                    self.push_played();
                    self.mix = Some(Mix::new(title.clone()));
                    self.up_next_name = title;
                    self.radio_for = None;
                    self.start(first, 0.0);
                    self.dirty();
                }
                Msg::Loaded { token, slot, resolve_ms, secs } => {
                    if self.test.is_some() { self.resolve_ms.insert(token, resolve_ms); }
                    // a song that came without its length (Home's feed) gets YouTube's
                    if let Some(s) = secs {
                        for t in self.loading.iter_mut().filter(|l| l.token == token).map(|l| &mut l.track).chain(self.preload.iter_mut().filter(|p| p.token == token).map(|p| &mut p.track)) {
                            t.secs = t.secs.or(Some(s));
                        }
                    }
                    if self.loading.as_ref().is_some_and(|l| l.token == token) {
                        let l = self.loading.take().unwrap();
                        self.deck.play_now(slot.clone(), self.paused, l.seek_to);
                        self.now_slot = Some(slot);
                        self.remember_recent(&l.track);
                        self.now = Some(l.track);
                        self.keep_radio_filled();
                    } else if self.preload.as_ref().is_some_and(|p| p.token == token) {
                        self.deck.set_next(slot.clone());
                        if let Some(p) = &mut self.preload {
                            p.slot = Some(slot);
                        }
                    } else {
                        slot.stop(); // superseded
                    }
                }
                Msg::LoadFailed { token, track, error } => {
                    if self.loading.as_ref().is_some_and(|l| l.token == token) {
                        self.loading = None;
                        self.now = Some(track.clone());
                        self.failed(&track, &error);
                    }
                    // Keep a failed preload as a placeholder until the song is due.
                    // A speculative network failure must not delete queue entries.
                }
                Msg::Downloaded { track, name, bytes } => {
                    self.dl_active = None;
                    self.dl.add(&track, name, bytes);
                    self.set.failed_downloads.retain(|t| t.id != track.id);
                    if self.dl_queue.is_empty() {
                        self.say(format!("Downloaded \"{}\"", track.title));
                    }
                    self.save_downloads();
                }
                Msg::DownloadFailed { track, error } => {
                    self.dl_active = None;
                    if error != "cancelled" {
                        self.dl_failed += 1;
                        self.set.failed_downloads.retain(|t| t.id != track.id);
                        self.set.failed_downloads.push(track.clone());
                        self.say(format!("Couldn't download \"{}\": {error}", track.title));
                    }
                    self.dirty();
                }
                Msg::Error(e) => {
                    self.say(e);
                }
                Msg::Home { key, home } => self.took_home(key, home),
                Msg::Heard(h) => self.hear(h),
                Msg::Video { id, next, video } => self.video_url(id, next, video),
                Msg::RoomUp(u) => {
                    if let Some(tg) = &mut self.together {
                        tg.up = u;
                    }
                }
                Msg::Media(b) => match b {
                    Button::Play => {
                        if self.paused { self.toggle(); }
                    }
                    Button::Pause | Button::Stop => self.pause(),
                    Button::Toggle => self.toggle(),
                    Button::Next => self.next(),
                    Button::Prev => self.prev(),
                    Button::Seek(s) => self.seek(s),
                },
            }
        }
        while let Ok(e) = self.events.try_recv() {
            match e {
                deck::Event::Started(token) => {
                    if self.now_slot.as_ref().is_some_and(|s| s.token == token) {
                        self.fails = 0;
                    }
                    let clicked = self.clicked_at.remove(&token);
                    if let Some(c) = clicked {
                        let slot = self.now_slot.as_ref().filter(|s| s.token == token).or(self.preload.as_ref().and_then(|p| p.slot.as_ref()));
                        let first_piece = slot.and_then(|s| s.stream().first_piece_ms()).unwrap_or(0);
                        self.starts.push((token, c.elapsed().as_millis() as u64, self.resolve_ms.get(&token).copied().unwrap_or(0), first_piece));
                    }
                }
                deck::Event::Advanced { to } => self.advanced_to(to, true),
                deck::Event::Finished { token, error } => {
                    if self.now_slot.as_ref().is_some_and(|s| s.token == token) {
                        self.now_slot = None;
                        if self.sleep == SleepTimer::EndOfSong {
                            self.finish_for_sleep();
                            continue;
                        }
                        if self.paused {
                            self.set.resume_next = true;
                            self.dirty();
                            continue;
                        }
                        match error {
                            Some(e) => {
                                let t = self.now.clone();
                                if let Some(t) = t {
                                    self.failed(&t, &e);
                                }
                            }
                            None if self.set.repeat == Repeat::One => {
                                if let Some(t) = self.now.clone() {
                                    self.start(t, 0.0);
                                }
                            }
                            None => {
                                self.auto_advanced = true;
                                self.next();
                            }
                        }
                    }
                }
            }
        }
    }

    // ---------- the video window ----------

    /// Pop the video out into its own window, or back into the watch page.
    fn toggle_video(&mut self) {
        match &self.video {
            None => self.spawn_video(false),
            Some(v) if v.embedded => {
                self.video_say("parent 0\nshow 1\n".into());
                if let Some(v) = &mut self.video {
                    v.embedded = false;
                    v.shown = true;
                }
            }
            Some(_) => {
                let Some(h) = self.hwnd else { return };
                self.video_say(format!("parent {h}\n"));
                if let Some(v) = &mut self.video {
                    v.embedded = true;
                    v.rect = None; // placed again by video_place
                    v.shown = true;
                }
                self.go(View::Watch);
            }
        }
    }

    /// Start the video program: inside our window (`embedded`), or in its own.
    fn spawn_video(&mut self, embedded: bool) {
        let exe = std::env::current_exe().map(|p| p.with_file_name("siege-music-video.exe")).unwrap_or_default();
        let mut cmd = std::process::Command::new(&exe);
        let embedded = embedded && self.hwnd.is_some();
        if embedded && let Some(h) = self.hwnd {
            cmd.args(["--parent", &h.to_string()]);
        }
        let child = cmd.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).spawn();
        match child {
            Ok(mut child) => {
                let Some(stdin) = child.stdin.take() else { return };
                let (tx, out) = channel();
                if let Some(stdout) = child.stdout.take() {
                    let ctx = self.ctx.clone();
                    let _ = std::thread::Builder::new().name("video-out".into()).spawn(move || {
                        use std::io::BufRead;
                        for line in std::io::BufReader::new(stdout).lines() {
                            let Ok(line) = line else { break };
                            if tx.send(line).is_err() {
                                break;
                            }
                            ctx.request_repaint();
                        }
                    });
                }
                self.video = Some(VideoWin { child, stdin, out, for_id: String::new(), told: None, next_for: String::new(), embedded, shown: !embedded, rect: None, full: false });
            }
            Err(e) => self.say(format!("Couldn't start the video ({}): {e}", exe.display())),
        }
    }

    /// What the video said: clicks and keys on the picture work like YouTube's player.
    fn video_events(&mut self) {
        let mut lines = Vec::new();
        if let Some(v) = &self.video {
            while let Ok(l) = v.out.try_recv() {
                lines.push(l);
            }
        }
        for l in lines {
            let (what, arg) = l.split_once(' ').unwrap_or((l.as_str(), ""));
            match what {
                "click" => self.toggle(),
                // the scrub bar on the picture
                "seek" => {
                    if let Ok(s) = arg.parse::<f64>() {
                        self.seek(s.max(0.0));
                    }
                }
                "full" => {
                    if let Some(v) = &mut self.video {
                        v.full = arg == "1";
                    }
                }
                "key" => match arg {
                        "space" | "k" => self.toggle(),
                        "j" => self.seek(self.shown_pos() - 10.0),
                        "l" => self.seek(self.shown_pos() + 10.0),
                        "left" => self.seek(self.shown_pos() - 5.0),
                        "right" => self.seek(self.shown_pos() + 5.0),
                        "up" => self.set_volume(self.set.volume + 0.05),
                        "down" => self.set_volume(self.set.volume - 0.05),
                        "m" => self.mute(),
                        "n" => self.next(),
                        "p" => self.prev(),
                    _ => {}
                },
                // `ready <id>`: the picture is up (it covers the cover we draw);
                // `none <why>`: no picture for this song (the cover stays). Either way
                // the video window showed or hid itself: what it uncovers is drawn again.
                "ready" | "none" => self.redraw_all(),
                _ => {}
            }
        }
    }

    /// After the frame is drawn: the video inside the watch page goes where the player
    /// area is (told only when that changes), and hides on other pages, in the mini
    /// player and under the search suggestions or a top-bar panel. It's started the
    /// first time the watch page shows and kept, so coming back is instant.
    fn video_place(&mut self) {
        // (any menu or popup counts: the video is its own window, drawn over everything here)
        let covered = (self.suggest_open && !self.suggest.is_empty()) || self.top_popup_open || egui::Popup::is_any_open(&self.ctx);
        let want = self.view == View::Watch && !self.set.mini && !covered;
        let area = self.watch_video_rect().filter(|r| r.width() > 40.0 && r.height() > 24.0);
        let playing_something = self.now.is_some() || self.loading.is_some();
        if want && area.is_some() && self.video.is_none() && playing_something && self.hwnd.is_some() && !self.video_failed {
            self.spawn_video(true);
            if self.video.is_none() {
                self.video_failed = true; // (no video program next to the player: stop trying)
            }
        }
        let ppp = self.ctx.pixels_per_point();
        let mut say = String::new();
        if let Some(v) = &mut self.video
            && v.embedded
        {
            let show = want && area.is_some() && playing_something;
            if let Some(r) = area.filter(|_| show) {
                let pr = ((r.left() * ppp).round() as i32, (r.top() * ppp).round() as i32, (r.width() * ppp).round() as i32, (r.height() * ppp).round() as i32);
                if v.rect != Some(pr) {
                    v.rect = Some(pr);
                    say.push_str(&format!("rect {} {} {} {}\n", pr.0, pr.1, pr.2, pr.3));
                }
            }
            if v.shown != show {
                v.shown = show;
                say.push_str(&format!("show {}\n", show as u8));
            }
        }
        if !say.is_empty() {
            self.video_say(say);
            self.redraw_all();
        }
    }

    /// The video window moved, showed or hid: draw the whole window again next frame.
    fn redraw_all(&self) {
        crate::raster::REDRAW_ALL.store(true, std::sync::atomic::Ordering::Relaxed);
        self.ctx.request_repaint();
    }

    fn close_video(&mut self) {
        if let Some(mut v) = self.video.take() {
            drop(v.stdin); // it closes when its input ends
            let _ = v.child.kill();
            let _ = v.child.wait();
        }
    }

    fn video_say(&mut self, line: String) {
        use std::io::Write;
        if let Some(v) = &mut self.video
            && v.stdin.write_all(line.as_bytes()).and_then(|_| v.stdin.flush()).is_err()
        {
            self.close_video();
        }
    }

    /// Each frame: the window follows the song (a new song: its video; a play, pause or
    /// seek: the clock right away; otherwise the clock every 2 s to stay in step).
    fn video_tick(&mut self) {
        if self.test.is_some() && !self.video_tried && self.now_slot.is_some() && std::env::var_os("SIEGE_MUSIC_TEST_VIDEO").is_some() {
            self.video_tried = true;
            self.toggle_video();
        }
        let song = self.loading.as_ref().map(|l| l.track.clone()).or_else(|| self.now.clone());
        let playing = self.now_slot.is_some() && self.loading.is_none() && !self.paused && !self.deck.waiting();
        let pos = self.resume_at.unwrap_or_else(|| self.deck.pos());
        let next = self.upcoming().map(|(t, _)| t);
        let Some(v) = &mut self.video else { return };
        if let Ok(Some(_)) = v.child.try_wait() {
            self.video = None; // its window was closed
            return;
        }
        let mut clear = false;
        if let Some(track) = song
            && track.id != v.for_id
        {
            // a song it hasn't got ready: the old picture goes at once (the cover shows
            // until the new one is up), rather than the last song's video playing on
            clear = !v.for_id.is_empty() && track.id != v.next_for;
            v.for_id = track.id.clone();
            v.told = None;
            let _ = self.cmd.send(Cmd::Video { track, next: false });
        }
        // the song after this one: the video window gets it ready (its first frames)
        if let Some(t) = next
            && t.id != v.next_for
            && t.id != v.for_id
        {
            v.next_for = t.id.clone();
            let _ = self.cmd.send(Cmd::Video { track: t, next: true });
        }
        if clear {
            self.video_say("clear\n".into());
            self.redraw_all();
        }
        let Some(v) = &mut self.video else { return };
        let due = match v.told {
            None => true,
            Some((pl, p, at)) => {
                let expected = p + if pl { at.elapsed().as_secs_f64() } else { 0.0 };
                pl != playing || (pos - expected).abs() > 0.25 || at.elapsed() > Duration::from_secs(2)
            }
        };
        if due {
            v.told = Some((playing, pos, Instant::now()));
            let dur = self.duration();
            self.video_say(format!("clock {pos:.3} {} {dur:.0}\n", playing as u8));
        }
        // (shown, the clock's tick each second keeps it in step; minimized with the
        // video popped out, every 2 s)
        if self.video.is_some() && self.hidden {
            self.ctx.request_repaint_after(Duration::from_millis(2000));
        }
    }

    fn video_url(&mut self, id: String, next: bool, video: Result<Arc<crate::yt::Video>, String>) {
        let Some(v) = &mut self.video else { return };
        if v.for_id != id && !next {
            return; // an older song
        }
        match video {
            Ok(video) => {
                v.told = None;
                let title = self.now.as_ref().filter(|t| t.id == id).or(self.loading.as_ref().map(|l| &l.track)).map(|t| format!("{} - {}", t.title, t.artist)).unwrap_or_default();
                self.video_say(video.line(if next { "next" } else { "video" }, &id, &title));
            }
            Err(e) if !next => self.say(format!("No video for this one: {e}")),
            Err(_) => {}
        }
    }

    // ---------- listen together ----------

    /// Start a session: the link goes to the clipboard, ready to send.
    fn start_session(&mut self) {
        let room = Room::new();
        let link = room.link();
        self.ctx.copy_text(link.clone());
        self.offered = link;
        self.enter_room(room, true);
        self.say("Link copied - send it to your friends. When they copy it, Siege Music offers to join.");
    }

    fn enter_room(&mut self, room: Room, host: bool) {
        self.leave_session();
        let me = u64::from_le_bytes(crate::together::random());
        let _ = self.cmd.send(Cmd::Room(Some(room.clone())));
        if !host {
            // ask where the session is (whoever started it answers)
            let note = Note { f: me, t: unix_ms(), hi: true, now: None, next: None, pos: 0.0, playing: false };
            let _ = self.cmd.send(Cmd::Say { room: room.clone(), note });
        }
        let now = Instant::now();
        self.together = Some(Together {
            room,
            me,
            host,
            up: false,
            last: (0, 0),
            told: None,
            quiet: !host, // a guest follows the session first; what it was playing isn't news
            want_say: false,
            said_at: now - Duration::from_secs(5),
            target: None,
            checks: 0,
            next_check: now,
            lined_up: None,
            friends: HashSet::new(),
        });
    }

    fn join_session(&mut self, room: Room) {
        if self.together.as_ref().is_some_and(|tg| tg.room == room) {
            return;
        }
        self.offered = room.link();
        self.offer = None;
        self.enter_room(room, false);
        self.say("Joined - you'll hear what your friends play");
    }

    fn leave_session(&mut self) {
        if let Some(tg) = self.together.take() {
            let _ = self.cmd.send(Cmd::Room(None));
            if let Some(id) = tg.lined_up {
                self.user_q.retain(|t| t.id != id);
            }
        }
    }

    /// The window got focus: a session link on the clipboard? Offer to join. (Only
    /// looked at, never kept or sent anywhere.)
    pub fn clipboard_seen(&mut self, text: Option<String>) {
        if self.test.is_some() {
            return;
        }
        let Some(room) = text.as_deref().and_then(Room::parse) else { return };
        let link = room.link();
        if link != self.offered && self.together.as_ref().is_none_or(|tg| tg.room != room) {
            self.offered = link;
            self.offer = Some(room);
            self.ctx.request_repaint();
        }
    }

    /// What we're playing, as the session sees it (None while a song loads).
    fn tg_state(&self) -> Option<(Track, bool, f64)> {
        if self.loading.is_some() {
            return None;
        }
        let now = self.now.clone()?;
        if let Some(at) = self.resume_at {
            return Some((now, false, at));
        }
        if self.now_slot.is_some() {
            return Some((now, !self.paused, self.deck.pos()));
        }
        Some((now, false, 0.0)) // stopped at the end
    }

    /// Each frame: tell the session what changed here (at most one note a second), and
    /// after following a note, check a few times that we're in step.
    fn together_tick(&mut self) {
        let auto = std::mem::take(&mut self.auto_advanced);
        if self.together.is_none() {
            return;
        }
        let Some((song, playing, pos)) = self.tg_state() else { return };
        let next = self.upcoming().map(|(t, _)| t);
        // waiting for audio (after a seek, on a slow line): the clock stands still - that's not a seek
        let waiting = self.now_slot.is_some() && self.deck.waiting();
        let Some(tg) = &mut self.together else { return };
        let now = Instant::now();
        let changed = match &tg.told {
            None => true,
            Some((id, pl, p, at)) => {
                let expected = p + if *pl { at.elapsed().as_secs_f64() } else { 0.0 };
                // a seek: ahead of where the song could be, or back before where it was
                *id != song.id || *pl != playing || pos > expected + 2.5 || pos < p - 1.0
            }
        };
        if changed {
            if tg.quiet || (auto && !tg.host) {
                selftest::log(&format!("together {:x}: settled on {} {pos:.2} (quiet={} auto={auto})", tg.me & 0xfff, song.id, tg.quiet));
                tg.quiet = false; // (a guest's song ending isn't news: the host's note follows)
            } else {
                tg.want_say = true;
                tg.target = None; // we moved on our own: no more catching up with an older note
            }
            tg.told = Some((song.id.clone(), playing, pos, now));
        }
        if tg.want_say {
            let wait = Duration::from_secs(1).saturating_sub(tg.said_at.elapsed());
            if wait.is_zero() {
                let t = unix_ms();
                let note = Note { f: tg.me, t, hi: false, now: Some(song.clone()), next, pos, playing };
                selftest::log(&format!("together {:x}: say {} {pos:.2} playing={playing}", tg.me & 0xfff, song.id));
                let _ = self.cmd.send(Cmd::Say { room: tg.room.clone(), note });
                tg.last = (t, tg.me);
                tg.want_say = false;
                tg.said_at = now;
                tg.told = Some((song.id.clone(), playing, pos, now));
            } else {
                self.ctx.request_repaint_after(wait);
            }
        }
        // in step? (a song takes a moment to start; fix the difference once it plays)
        if let Some((id, p, at)) = &tg.target
            && *id == song.id
            && playing
            && tg.checks > 0
        {
            if now >= tg.next_check && !waiting {
                let expected = p + at.elapsed().as_secs_f64();
                tg.checks -= 1;
                tg.next_check = now + Duration::from_millis(1500);
                if (pos - expected).abs() > 0.12 {
                    selftest::log(&format!("together {:x}: in step: {pos:.2} -> {expected:.2}", tg.me & 0xfff));
                    self.deck.seek(expected);
                    tg.told = Some((song.id.clone(), true, expected, now));
                }
            }
            self.ctx.request_repaint_after(tg.next_check.saturating_duration_since(now).max(Duration::from_millis(250)));
        }
    }

    /// A friend's note: follow it.
    fn hear(&mut self, h: Heard) {
        let Some(tg) = &mut self.together else { return };
        if h.note.f == tg.me {
            return;
        }
        if tg.friends.insert(h.note.f) && h.live {
            let n = tg.friends.len();
            self.say(if n == 1 { "Listening together with a friend".to_string() } else { format!("Listening together: you and {n} friends") });
        }
        let Some(tg) = &mut self.together else { return };
        if h.note.hi {
            if h.live && tg.host {
                tg.want_say = true; // tell the newcomer where we are
            }
            return;
        }
        selftest::log(&format!(
            "together {:x}: heard {:x} {:?} {:.2} playing={} live={} hi={} newer={}",
            tg.me & 0xfff,
            h.note.f & 0xfff,
            h.note.now.as_ref().map(|t| &t.id),
            h.note.pos,
            h.note.playing,
            h.live,
            h.note.hi,
            (h.note.t, h.note.f) > tg.last
        ));
        if (h.note.t, h.note.f) <= tg.last {
            return; // older than what we did or followed last
        }
        tg.last = (h.note.t, h.note.f);
        let Some(song) = h.note.now.clone() else { return };
        let pos = h.pos_now(unix_ms());
        let playing = h.note.playing;
        // line up their next song, so everyone moves on to the same one
        let old = tg.lined_up.take();
        if let Some(id) = old
            && let Some(i) = self.user_q.iter().position(|t| t.id == id)
        {
            self.user_q.remove(i);
        }
        if let Some(n) = h.note.next.clone().filter(|n| n.id != song.id) {
            if let Some(tg) = &mut self.together {
                tg.lined_up = Some(n.id.clone());
            }
            self.user_q.push_front(n);
        }
        let current = self.loading.as_ref().map(|l| l.track.id.clone()).or_else(|| self.now.as_ref().map(|t| t.id.clone()));
        if current.as_deref() != Some(song.id.as_str()) {
            self.push_played();
            if playing {
                self.start(song.clone(), pos);
            } else {
                self.radio_for = None;
                self.mix_wait = None;
                self.waiting_radio = false;
                self.set.resume_next = false;
                self.deck.stop();
                self.loading = None;
                self.now_slot = None;
                self.now = Some(song.clone());
                self.resume_at = Some(pos);
                self.paused = true;
            }
            if let Some(tg) = &mut self.together {
                tg.quiet = true;
                tg.told = None;
            }
        } else if self.loading.is_some() {
            self.paused = !playing;
            self.seek(pos);
        } else {
            if playing {
                if self.resume_at.is_some() || self.now_slot.is_none() {
                    self.start(song.clone(), pos);
                } else {
                    if self.paused {
                        self.paused = false;
                        self.deck.set_paused(false);
                    }
                    if (self.deck.pos() - pos).abs() > 0.12 {
                        self.deck.seek(pos);
                    }
                }
            } else if self.now_slot.is_some() && self.resume_at.is_none() {
                self.paused = true;
                self.deck.set_paused(true);
                self.deck.seek(pos);
            } else {
                self.resume_at = Some(pos);
            }
            if let Some(tg) = &mut self.together {
                tg.told = Some((song.id.clone(), playing, pos, Instant::now()));
                tg.quiet = false;
            }
        }
        if let Some(tg) = &mut self.together {
            tg.target = playing.then(|| (song.id.clone(), pos, Instant::now()));
            tg.checks = 3;
            tg.next_check = Instant::now() + Duration::from_millis(1200);
        }
        self.drop_preload();
        self.dirty();
    }

    /// A song couldn't play: say why and go on (stop after three in a row).
    fn failed(&mut self, t: &Track, error: &str) {
        self.fails += 1;
        self.now_slot = None;
        if self.paused || self.sleep == SleepTimer::EndOfSong {
            self.sleep = if self.sleep == SleepTimer::EndOfSong { SleepTimer::Off } else { self.sleep };
            self.pause();
            self.say(format!("Couldn't play {}: {error}", t.title));
            return;
        }
        if self.fails >= 3 {
            self.paused = true;
            self.say(format!("Stopped: 3 songs in a row couldn't play. Last one: {error}"));
            return;
        }
        self.say(format!("Skipped \"{}\": {error}", t.title));
        self.next();
    }

    fn keep_radio_filled(&mut self) {
        if self.set.autoplay && self.user_q.len() + self.up_next.len() < 3 && !(self.set.repeat == Repeat::All && !self.context.is_empty()) {
            self.ask_radio();
        }
    }

    // ---------- downloads ----------

    fn save_downloads(&mut self) {
        self.invalidate_library();
        if self.test.is_none() && let Err(e) = self.dl.save() {
            self.say(e);
        }
        self.dirty();
    }

    fn remove_download(&mut self, id: &str) {
        match self.dl.remove(id) {
            Ok(()) => self.save_downloads(),
            Err(e) => self.say(e),
        }
    }

    fn download(&mut self, t: Track) {
        if self.dl.has(&t.id) || self.dl_queue.iter().any(|x| x.id == t.id) || self.dl_active.as_ref().is_some_and(|j| j.track.id == t.id) {
            return;
        }
        self.set.failed_downloads.retain(|failed| failed.id != t.id);
        self.dl_queue.push_back(t);
        self.dirty();
    }

    fn download_all(&mut self, list: Vec<Track>) {
        let mut queued: HashSet<String> = self.dl_queue.iter().map(|t| t.id.clone()).collect();
        if let Some(job) = &self.dl_active { queued.insert(job.track.id.clone()); }
        let before = self.dl_queue.len();
        self.dl_queue.extend(list.into_iter().filter(|t| !self.dl.has(&t.id) && queued.insert(t.id.clone())));
        self.set.failed_downloads.retain(|t| !queued.contains(&t.id) && !self.dl.has(&t.id));
        let n = self.dl_queue.len() - before;
        if n > 0 {
            self.say(format!("Queued {} for download", songs(n)));
        } else {
            self.say("Already downloaded or queued");
        }
        self.dirty();
    }

    fn download_cap(&self) -> u64 {
        (self.set.download_mib.max(0.0) * 1048576.0) as u64
    }

    fn pump_downloads(&mut self) {
        if !self.dl_queue.is_empty() || self.dl_active.is_some() {
            if self.game_checked.elapsed() > Duration::from_secs(10) {
                self.game_checked = Instant::now();
                self.gaming = game_running();
            }
        } else {
            self.gaming = false;
        }
        if let Some(j) = &self.dl_active {
            j.progress.hold.store(self.gaming || self.set.downloads_paused, Ordering::Relaxed);
            j.progress.cap.store(self.download_cap(), Ordering::Relaxed);
            return;
        }
        if self.gaming || self.set.downloads_paused {
            return;
        }
        let Some(track) = self.dl_queue.pop_front() else { return };
        let progress = Arc::new(Progress::default());
        let name = self.dl.free_name(&track);
        progress.cap.store(self.download_cap(), Ordering::Relaxed);
        if self.cmd.send(Cmd::Download { track: track.clone(), dir: self.dl.dir.clone(), name, progress: progress.clone() }).is_ok() {
            self.dl_active = Some(DlJob { track, progress });
        } else {
            self.set.failed_downloads.push(track);
            self.say("Downloads unavailable");
            self.dirty();
        }
    }

    // ---------- lists ----------

    fn list(&self, s: &Src) -> Vec<Track> {
        match s {
            Src::Search => self.songs.clone(),
            Src::Local => self.local_hits.clone(),
            Src::Page(k, id) => self.pages.get(&(*k, id.clone())).map(|p| p.tracks.clone()).unwrap_or_default(),
            Src::Liked => self.lib.liked.clone(),
            Src::Downloads => self.dl.tracks(),
            Src::Playlist(i) => self.lib.playlists.get(*i).map(|p| p.tracks.clone()).unwrap_or_default(),
            Src::Recent => self.set.history.clone(),
            Src::UserQueue => self.user_q.iter().cloned().collect(),
            Src::UpNext => self.up_next.iter().cloned().collect(),
            Src::Mix => self.mix.iter().flat_map(|m| m.done.iter().cloned()).chain(self.now.clone()).collect(),
            Src::Videos => self.videos.clone(),
            Src::Shelf(k, i) => self.shelf(k, *i).map(|s| s.tracks.clone()).unwrap_or_default(),
        }
    }

    fn shelf(&self, key: &str, i: usize) -> Option<&Shelf> {
        self.shelves.get(key).and_then(|(_, v)| v.get(i))
    }

    /// Ask for a Home / Explore row set unless it's here (and under 30 min old) or on its way.
    fn want_shelves(&mut self, key: &str, what: impl FnOnce() -> ShelfReq) {
        if self.test.is_some() && std::env::var_os("SIEGE_MUSIC_NO_SHELVES").is_some() {
            return; // (memory measurements)
        }
        let fresh = self.shelves.get(key).is_some_and(|(t, _)| t.elapsed() < Duration::from_secs(30 * 60));
        if !fresh && self.shelf_wait.insert(key.to_string()) {
            let _ = self.cmd.send(Cmd::Shelves { key: key.to_string(), what: what() });
        }
    }

    /// Ask for a song's lyrics, unless they're here or on the way. "None found" is
    /// asked again after 5 minutes (it may have been the network).
    fn want_lyrics(&mut self, t: &Track) {
        let have = self.lyrics.get(&t.id).is_some_and(|(at, l)| l.is_some() || at.elapsed() < Duration::from_secs(5 * 60));
        if !have && self.lyrics_wait.insert(t.id.clone()) {
            let _ = self.cmd.send(Cmd::Lyrics { track: t.clone() });
        }
    }

    fn src_name(&self, s: &Src) -> String {
        match s {
            Src::Search => format!("search: {}", self.query.trim()),
            Src::Local => if self.query.trim().is_empty() { "Library".into() } else { format!("Library • {}", self.query.trim()) },
            Src::Page(k, id) => self.pages.get(&(*k, id.clone())).map(|p| p.title.clone()).unwrap_or_default(),
            Src::Liked => "Liked songs".into(),
            Src::Downloads => "Downloads".into(),
            Src::Playlist(i) => self.lib.playlists.get(*i).map(|p| p.name.clone()).unwrap_or_default(),
            Src::Recent => "Recently played".into(),
            Src::UserQueue | Src::UpNext | Src::Mix => self.up_next_name.clone(),
            Src::Videos => format!("YouTube: {}", self.query.trim()),
            Src::Shelf(k, i) => self.shelf(k, *i).map(|s| s.title.clone()).unwrap_or_default(),
        }
    }

    fn apply(&mut self, a: Act) {
        match a {
            Act::Play(Src::Search, i) => {
                if let Some(t) = self.songs.get(i).cloned() {
                    self.play_single(t);
                }
            }
            Act::Play(Src::UserQueue, i) => {
                // jump ahead in your queue
                if i >= self.user_q.len() { return; }
                self.user_q.drain(..i);
                if let Some(t) = self.user_q.pop_front() {
                    self.push_played();
                    self.start(t, 0.0);
                }
            }
            Act::Play(Src::UpNext, i) => {
                if i >= self.up_next.len() { return; }
                let skipped: Vec<Track> = self.up_next.drain(..i).collect();
                for t in &skipped { self.set.autoplay_ids.remove(&t.id); }
                if let Some(t) = self.up_next.pop_front() {
                    self.set.autoplay_ids.remove(&t.id);
                    self.push_played();
                    // a mix keeps the songs jumped over, above the one playing (like YouTube)
                    if let Some(m) = &mut self.mix {
                        for s in skipped {
                            m.played(s);
                        }
                    }
                    self.start(t, 0.0);
                    self.dirty();
                }
            }
            Act::Play(Src::Mix, i) => {
                // back to a mix song already played (the one playing toggles in the row)
                if let Some(m) = &mut self.mix {
                    let now = self.now.take();
                    let keep = now.clone();
                    match m.back_to(i, now, &mut self.up_next) {
                        Some(t) => {
                            self.start(t, 0.0);
                            self.dirty();
                        }
                        None => self.now = keep,
                    }
                }
            }
            Act::Play(Src::Page(Kind::Playlist, id), i) if crate::yt::is_mix(&id) => {
                // a YouTube mix opened as a page: the songs above the one clicked count as played
                let src = Src::Page(Kind::Playlist, id);
                let (name, list) = (self.src_name(&src), self.list(&src));
                self.play_list(&name, list.clone(), i);
                self.context.clear(); // a mix carries on with Autoplay, not Repeat
                let mut m = Mix::new(name);
                m.done = list[..i.min(list.len())].to_vec();
                self.mix = Some(m);
            }
            Act::StartMix(t) => self.play_single(t),
            Act::Play(src, i) => {
                let name = self.src_name(&src);
                let list = self.list(&src);
                self.play_list(&name, list, i);
            }
            Act::PlayNext(t) => {
                self.say(format!("\"{}\" plays next", t.title));
                self.user_q.push_front(t);
                self.drop_preload();
                self.dirty();
            }
            Act::Queue(t) => {
                self.say(format!("Added \"{}\" to your queue", t.title));
                self.user_q.push_back(t);
                self.keep_preloaded();
                self.dirty();
            }
            Act::AddTo(i, t) => {
                let name = self.lib.playlists.get(i).map(|p| p.name.clone()).unwrap_or_default();
                if self.lib.add(i, t.clone()) {
                    self.say(format!("Added to {name}"));
                } else {
                    self.say(format!("Already in {name}"));
                }
                self.save_lib();
            }
            Act::NewPlaylistWith(t) => {
                let i = self.lib.create_with("", vec![t]);
                self.save_lib();
                self.renaming = Some((i, self.lib.playlists[i].name.clone()));
                self.go(View::Playlist(i));
            }
            Act::Like(t) => {
                if let Some(i) = self.lib.liked.iter().position(|x| x.id == t.id) {
                    self.apply(Act::Remove(Src::Liked, i));
                } else {
                    self.lib.toggle_like(&t);
                    self.say("Added to Liked songs");
                    self.save_lib();
                }
            }
            Act::Download(t) => self.download(t),
            Act::Undownload(id) => self.remove_download(&id),
            Act::Open(kind, id) => self.go(View::Page(kind, id)),
            Act::Click(t, a) => self.click_song(&t, *a),
            Act::Share(t) => {
                self.ctx.copy_text(format!("https://music.youtube.com/watch?v={}", t.id));
                self.say("Link copied");
            }
            Act::PlayList(src, i, shuffle) => {
                let list = self.list(&src);
                if list.is_empty() {
                    return;
                }
                let is_mix_page = matches!(&src, Src::Page(Kind::Playlist, id) if crate::yt::is_mix(id));
                self.set.shuffle = shuffle;
                if shuffle {
                    let i = (self.rng.next() % list.len() as u64) as usize;
                    let name = self.src_name(&src);
                    self.play_list(&name, list, i);
                } else if is_mix_page {
                    self.apply(Act::Play(src, i));
                } else {
                    let name = self.src_name(&src);
                    self.play_list(&name, list, i);
                }
                self.go(View::Watch);
            }
            Act::PlayMix(radio, title) => {
                self.play_mix(radio, title);
                self.go(View::Watch);
            }
            Act::DownloadAll(list) => self.download_all(list),
            Act::SaveAs(name, list) => {
                let i = self.lib.create_with(&name, list);
                self.save_lib();
                self.say(format!("Saved as \"{}\"", self.lib.playlists[i].name));
            }
            Act::QueueAll(list) => {
                let n = list.len();
                self.user_q.extend(list);
                self.keep_preloaded();
                self.say(format!("Added {n} songs to your queue"));
                self.dirty();
            }
            Act::DeletePlaylist(i) => {
                let Some(playlist) = self.lib.delete(i) else { return };
                self.offer_undo(format!("Deleted {}", playlist.name), Undo::Playlist(i, playlist));
                self.save_lib();
                self.renaming = None;
                self.view = View::Library;
                self.back.retain(|v| !matches!(v, View::Playlist(_)));
            }
            Act::ClearHistory => {
                let history = std::mem::take(&mut self.set.history);
                self.offer_undo("History cleared", Undo::History(history));
                self.invalidate_library();
                self.dirty();
            }
            Act::ClearQueue(all) => self.clear_queue(all),
            Act::SaveQueue => {
                let tracks: Vec<_> = self.now.iter().chain(&self.user_q).chain(&self.up_next).cloned().collect();
                if tracks.is_empty() { return; }
                let i = self.lib.create_with("Queue", tracks);
                self.save_lib();
                self.renaming = Some((i, self.lib.playlists[i].name.clone()));
                self.go(View::Playlist(i));
            }
            Act::Toggle => self.toggle(),
            Act::VideoWindow => self.toggle_video(),
            Act::Remove(src, i) => {
                match src {
                    Src::UserQueue => {
                        if let Some(track) = self.user_q.remove(i) {
                            self.offer_undo("Removed from queue", Undo::Removed { src, at: i, track, automatic: false });
                        }
                        self.keep_preloaded();
                    }
                    Src::UpNext => {
                        if let Some(track) = self.up_next.remove(i) {
                            let automatic = self.set.autoplay_ids.remove(&track.id);
                            self.offer_undo("Removed from queue", Undo::Removed { src, at: i, track, automatic });
                        }
                        self.keep_preloaded();
                    }
                    Src::Playlist(p) => {
                        if let Some(track) = self.lib.playlists.get(p).and_then(|pl| pl.tracks.get(i)).cloned() {
                            self.lib.remove(p, i);
                            self.offer_undo("Removed from playlist", Undo::Removed { src, at: i, track, automatic: false });
                            self.save_lib();
                        }
                    }
                    Src::Liked => {
                        if i < self.lib.liked.len() {
                            let track = self.lib.liked.remove(i);
                            self.offer_undo("Removed from Liked songs", Undo::Removed { src, at: i, track, automatic: false });
                            self.save_lib();
                        }
                    }
                    Src::Recent => {
                        if i < self.set.history.len() {
                            let track = self.set.history.remove(i);
                            self.offer_undo("Removed from history", Undo::Removed { src, at: i, track, automatic: false });
                            self.invalidate_library();
                        }
                    }
                    Src::Downloads => {
                        if let Some(t) = self.dl.tracks().get(i) {
                            self.remove_download(&t.id);
                        }
                    }
                    _ => {}
                }
                self.dirty();
            }
            Act::Move(src, i, d) => {
                let Some(j) = i.checked_add_signed(d) else { return };
                match src {
                    Src::UserQueue if i < self.user_q.len() && j < self.user_q.len() => {
                        self.user_q.swap(i, j);
                        self.keep_preloaded();
                    }
                    Src::UpNext if i < self.up_next.len() && j < self.up_next.len() => {
                        self.up_next.swap(i, j);
                        self.keep_preloaded();
                    }
                    Src::Playlist(p) => {
                        self.lib.move_track(p, i, j);
                        self.save_lib();
                    }
                    _ => {}
                }
                self.dirty();
            }
        }
    }

    // ---------- mini player ----------

    fn toggle_mini(&mut self) {
        self.set.mini = !self.set.mini;
        if self.set.mini {
            self.full_size = Some(self.ctx.content_rect().size());
            self.ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(vec2(320.0, 84.0)));
            self.ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(vec2(420.0, 84.0)));
        } else {
            let s = self.full_size.take().filter(|s| s.x > 600.0).unwrap_or(vec2(1100.0, 700.0));
            self.ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(vec2(720.0, 480.0)));
            self.ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(s));
        }
        self.dirty();
    }

    fn set_on_top(&mut self, on: bool) {
        self.set.on_top = on;
        let lvl = if on { egui::WindowLevel::AlwaysOnTop } else { egui::WindowLevel::Normal };
        self.ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(lvl));
        self.dirty();
    }
}

fn style(ctx: &egui::Context) {
    // a wheel notch moves a page like a browser does (~100 points), eased over a few frames
    ctx.options_mut(|o| o.input_options.line_scroll_speed = 100.0);
    ctx.all_styles_mut(|s| {
        // Siege Music's dark theme: menus on a raised grey, 8 px corners, the accent for
        // what's chosen
        let mut v = egui::Visuals::dark();
        v.panel_fill = BG;
        v.window_fill = RAISED;
        v.window_stroke = Stroke::new(1.0, LINE);
        v.extreme_bg_color = SEARCH_BG;
        v.faint_bg_color = RAISED;
        v.selection.bg_fill = ACCENT.linear_multiply(0.45);
        v.selection.stroke = Stroke::new(1.0, ACCENT);
        v.hyperlink_color = ACCENT;
        v.text_cursor.stroke = Stroke::new(1.5, TEXT);
        v.widgets.noninteractive.fg_stroke.color = TEXT;
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
        v.widgets.inactive.weak_bg_fill = CHIP;
        v.widgets.inactive.bg_fill = CHIP;
        v.widgets.inactive.fg_stroke.color = TEXT;
        v.widgets.hovered.weak_bg_fill = CHIP_HOVER;
        v.widgets.hovered.bg_fill = CHIP_HOVER;
        v.widgets.hovered.bg_stroke = Stroke::NONE;
        v.widgets.active.weak_bg_fill = Color32::from_rgb(80, 80, 80);
        v.widgets.open.weak_bg_fill = CHIP_HOVER;
        for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
            w.corner_radius = CornerRadius::same(6);
        }
        v.widgets.hovered.fg_stroke.color = TEXT;
        v.window_corner_radius = CornerRadius::same(8);
        v.menu_corner_radius = CornerRadius::same(8);
        v.window_shadow = egui::Shadow::NONE;
        v.popup_shadow = egui::Shadow::NONE;
        s.visuals = v;
        s.spacing.item_spacing = vec2(8.0, 6.0);
        s.spacing.button_padding = vec2(12.0, 6.0);
        s.spacing.menu_margin = egui::Margin::same(8);
        s.text_styles.insert(egui::TextStyle::Body, egui::FontId::proportional(14.0));
        s.text_styles.insert(egui::TextStyle::Button, egui::FontId::proportional(14.0));
        s.interaction.tooltip_delay = 0.4;
        // no fades: every animation is a burst of repaints we don't need
        s.animation_time = 0.0;
    });
}

// ---------- drawing ----------

impl App {
    pub fn ui(&mut self, ui: &mut Ui) {
        let t0 = Instant::now();
        self.frames += 1;
        self.art.poll();
        self.sleep_tick(Instant::now());
        self.take_messages();
        self.video_events();
        self.run_test_commands();
        self.keys(ui.ctx());
        self.keep_preloaded();
        self.pump_downloads();
        self.keep_in_cache();
        self.together_tick();
        self.video_tick();
        self.watch_lib();
        self.live_search();

        self.watch_rect = None;
        if self.set.mini {
            self.mini_ui(ui);
        } else {
            self.top_bar(ui);
            self.player_bar(ui);
            if self.view != View::Watch || self.watch_guide {
                self.guide(ui);
            }
            egui::CentralPanel::default().frame(egui::Frame::new().fill(BG)).show(ui, |ui| {
                self.page(ui);
            });
        }
        self.video_place();
        self.offer_bar(ui);
        // screenshots of the listen-together controls (tests only)
        if self.test.is_some() && std::env::var_os("SIEGE_MUSIC_TEST_PANEL").is_some() {
            if self.frames == 2 && std::env::var_os("SIEGE_MUSIC_TEST_OFFER").is_some() {
                self.offer = Some(Room::new());
            }
            let r = ui.ctx().content_rect();
            egui::Area::new(egui::Id::unique("tg-shot")).order(egui::Order::Foreground).fixed_pos(pos2(r.right() - 380.0, r.bottom() - 330.0)).show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| self.together_panel(ui));
            });
        }
        self.toast(ui);
        self.housekeeping();
        self.update_probe(t0);
    }

    /// Tests: where the scrolling page should be now (and keep painting while it moves).
    fn test_scroll_offset(&self) -> Option<f32> {
        let (v, at) = self.test_scroll?;
        self.ctx.request_repaint();
        Some(v * at.elapsed().as_secs_f32())
    }

    /// A vertical scroll area for a page (the test scroll drives it when on).
    fn page_scroll(&self, salt: impl std::hash::Hash + std::fmt::Debug) -> egui::ScrollArea {
        let sa = egui::ScrollArea::vertical().id_salt(salt).auto_shrink([false, false]);
        match self.test_scroll_offset() {
            Some(o) => sa.vertical_scroll_offset(o),
            None => sa,
        }
    }

    /// The page in the middle.
    fn page(&mut self, ui: &mut Ui) {
        match self.view.clone() {
            View::Home => self.home_view(ui),
            View::Search => self.search_view(ui),
            View::Page(k, id) => self.page_view(ui, k, id),
            View::Watch => self.watch_view(ui),
            View::Queue => self.queue_view(ui),
            View::Library => self.library_view(ui),
            View::Explore => self.explore_view(ui),
            View::Genre(id, name) => self.genre_view(ui, &id, &name),
            View::Recent => self.history_view(ui),
            View::Liked => {
                let (list, _) = self.collection(Src::Liked);
                let info = lists::Info {
                    title: "Liked songs".into(),
                    owner: String::new(),
                    meta: format!("Playlist \u{b7} {}", songs(list.len())),
                    cover: list.first().map(|t| crate::art::video_thumb(&t.id)).unwrap_or_default(),
                    square: false,
                    src: Src::Liked,
                    can_save: false,
                };
                self.playlist_page(ui, info, &list);
            }
            View::Downloads => {
                let (list, bytes) = self.collection(Src::Downloads);
                let info = lists::Info {
                    title: "Downloads".into(),
                    owner: String::new(),
                    meta: format!("{} \u{b7} {}", songs(list.len()), fmt_mb(bytes)),
                    cover: list.first().map(|t| crate::art::video_thumb(&t.id)).unwrap_or_default(),
                    square: false,
                    src: Src::Downloads,
                    can_save: false,
                };
                self.playlist_page(ui, info, &list);
            }
            View::Playlist(i) => {
                if i >= self.lib.playlists.len() {
                    self.view = View::Home;
                    return;
                }
                let (list, _) = self.collection(Src::Playlist(i));
                let info = lists::Info {
                    title: self.lib.playlists[i].name.clone(),
                    owner: String::new(),
                    meta: format!("Playlist \u{b7} {}", songs(list.len())),
                    cover: list.first().map(|t| crate::art::video_thumb(&t.id)).unwrap_or_default(),
                    square: false,
                    src: Src::Playlist(i),
                    can_save: false,
                };
                self.playlist_page(ui, info, &list);
            }
        }
    }

    fn set_volume(&mut self, v: f32) {
        self.set.volume = v.clamp(0.0, 1.0);
        if self.test.is_none() {
            self.deck.set_volume(self.set.volume);
        }
        self.dirty();
    }

    fn mute(&mut self) {
        if self.set.volume > 0.0 {
            self.vol_before_mute = self.set.volume;
            self.set_volume(0.0);
        } else {
            self.set_volume(self.vol_before_mute.max(0.1));
        }
    }

    fn live_search(&mut self) {
        let Some(at) = self.typed_at else { return };
        if self.tab == Tab::Library || self.view != View::Search {
            self.typed_at = None;
            return;
        }
        let q = self.query.trim().to_string();
        let wait = Duration::from_millis(280).saturating_sub(at.elapsed());
        if !wait.is_zero() {
            self.ctx.request_repaint_after(wait);
            return;
        }
        self.typed_at = None;
        if q.chars().count() >= 2 {
            self.search(self.tab);
            if self.suggest_for != q {
                let _ = self.cmd.send(Cmd::Suggest { q });
            }
        }
    }

    fn housekeeping(&mut self) {
        if self.hidden && !self.was_hidden {
            self.trim_at = Some(Instant::now() + Duration::from_secs(2));
        }
        self.was_hidden = self.hidden;
        if let Some(t) = self.trim_at {
            let left = t.saturating_duration_since(Instant::now());
            if left.is_zero() {
                self.trim_at = None;
                // what's in use stays; start-up's parsing, the first pages' pictures
                // decoded and dropped, a minimized window's pixels go back to Windows
                unsafe {
                    let _ = windows::Win32::System::ProcessStatus::EmptyWorkingSet(windows::Win32::System::Threading::GetCurrentProcess());
                }
            } else {
                self.ctx.request_repaint_after(left);
            }
        }
        // close the sound device after a quiet half minute
        if let Some(d) = self.deck.tick() {
            self.ctx.request_repaint_after(d + Duration::from_millis(50));
        }
        let playing = self.now_slot.is_some() && !self.paused;
        // the clock and seek bar: once a second while playing, nothing while idle or
        // minimized
        if (playing || self.loading.is_some()) && !self.hidden {
            // aimed 30 ms past the next whole second: Windows' timer can wake us up to a
            // tick early, and an early wake would cost a second frame for the same second
            let into = self.deck.pos().fract();
            self.ctx.request_repaint_after(Duration::from_secs_f64((1.03 - into).clamp(0.05, 1.03)));
        }
        if self.dl_active.is_some() || !self.dl_queue.is_empty() {
            self.ctx.request_repaint_after(Duration::from_secs(1));
        }
        if let Some((_, at)) = &self.status {
            let left = Duration::from_secs(if self.undo.is_some() { 10 } else { 5 }).saturating_sub(at.elapsed());
            if left.is_zero() {
                self.undo = None;
                self.status = None;
            } else {
                self.ctx.request_repaint_after(left);
            }
        }
        // Windows' media card
        let position = self.shown_pos();
        if let Some(sm) = &mut self.smtc {
            match &self.now {
                Some(t) => {
                    let state = if self.now_slot.is_some() || self.loading.is_some() { Some(!self.paused) } else { Some(false) };
                    sm.show(&t.id, &t.title, &t.artist, &t.album, state);
                    if self.smtc_timeline_at.elapsed() > Duration::from_secs(5) {
                        self.smtc_timeline_at = Instant::now();
                        sm.timeline(position, t.secs.unwrap_or(0) as f64);
                    }
                }
                None => sm.show("", "", "", "", None),
            }
        }
        self.update_tick();
        if self.test.is_none() {
            let changed = self.dirty_at.map(|at| at + Duration::from_secs(3));
            let checkpoint = playing.then(|| self.checkpoint + Duration::from_secs(30));
            if let Some(next) = changed.into_iter().chain(checkpoint).min() {
                if next <= Instant::now() {
                    self.save_settings();
                    self.ctx.request_repaint_after(Duration::from_secs(30));
                } else {
                    self.ctx.request_repaint_after(next.saturating_duration_since(Instant::now()));
                }
            }
        }
    }

    /// Listen together: start / join / leave.
    fn together_panel(&mut self, ui: &mut Ui) {
        ui.set_min_width(340.0);
        ui.set_max_width(340.0);
        ui.label(RichText::new("Listen together").size(15.0).strong().color(TEXT));
        ui.add_space(4.0);
        match &self.together {
            None => {
                ui.label(RichText::new("Hear the same song at the same moment as your friends. Anyone can play, pause, seek or skip.").size(12.5).color(DIM));
                ui.add_space(8.0);
                if ui.button(RichText::new("Start a session").size(13.5)).on_hover_text("Copies a link to send your friends").clicked() {
                    self.start_session();
                }
                ui.add_space(10.0);
                ui.label(RichText::new("Got a link? Just copy it - Siege Music offers to join. Or paste it here:").size(12.0).color(DIM));
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.room_input).hint_text("siege-music://listen/...").desired_width(250.0));
                    let room = Room::parse(&self.room_input);
                    if ui.add_enabled(room.is_some(), egui::Button::new("Join")).clicked()
                        && let Some(r) = room
                    {
                        self.room_input.clear();
                        self.join_session(r);
                    }
                });
            }
            Some(tg) => {
                let n = tg.friends.len();
                let who = if !tg.up {
                    "Connecting...".to_string()
                } else {
                    match n {
                        0 if tg.host => "Waiting for friends - send them the link".to_string(),
                        0 => "Connected - waiting for the others".to_string(),
                        1 => "You and 1 friend".to_string(),
                        _ => format!("You and {n} friends"),
                    }
                };
                ui.label(RichText::new(who).size(13.0).color(if tg.up { TEXT } else { WARN }));
                ui.add_space(6.0);
                let link = tg.room.link();
                ui.horizontal(|ui| {
                    if ui.button("Copy link").clicked() {
                        self.ctx.copy_text(link.clone());
                        self.offered = link;
                        self.say("Link copied");
                    }
                    if ui.button("Leave").clicked() {
                        self.leave_session();
                        self.say("Left the session");
                    }
                });
            }
        }
        ui.add_space(8.0);
        ui.label(
            RichText::new("Only what's playing and where is shared, end-to-end encrypted with a key that's only in the link. ntfy.sh passes the notes on and can't read them.")
                .size(11.0)
                .color(FAINT),
        );
    }

    /// A session link was copied: one click to join.
    fn offer_bar(&mut self, ui: &mut Ui) {
        if self.offer.is_none() {
            return;
        }
        let screen = ui.ctx().content_rect();
        let mut act = 0;
        egui::Area::new(egui::Id::unique("offer")).order(egui::Order::Foreground).fixed_pos(pos2(screen.center().x, screen.top() + 62.0)).pivot(Align2::CENTER_TOP).show(ui.ctx(), |ui| {
            egui::Frame::new().fill(RAISED).stroke(Stroke::new(1.0, LINE)).corner_radius(12).inner_margin(egui::Margin::symmetric(16, 10)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(icon(ic::PEOPLE, 16.0).color(ACCENT));
                    ui.label(RichText::new("You copied a listen-together link.").size(13.5).color(TEXT));
                    if ui.button(RichText::new("Join").strong()).clicked() {
                        act = 1;
                    }
                    if ui.button("Not now").clicked() {
                        act = 2;
                    }
                });
            });
        });
        match act {
            1 => {
                if let Some(r) = self.offer.take() {
                    self.join_session(r);
                }
            }
            2 => self.offer = None,
            _ => {}
        }
    }

    /// The equalizer: on/off, presets, one slider per band. Everything works with one
    /// click: picking a preset or moving a band turns it on (the switch turns it off).
    /// No dropdown: a menu inside this popup closed the popup when clicked.
    fn eq_panel(&mut self, ui: &mut Ui) {
        const W: f32 = 380.0;
        let before = (self.set.eq_on, self.set.eq);
        ui.set_width(W);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Equalizer").size(15.0).strong().color(TEXT));
            ui.add_space(W - 150.0);
            ui.checkbox(&mut self.set.eq_on, "On");
        });
        ui.add_space(6.0);
        let name = crate::eq::preset_name(&self.set.eq);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            for (n, g) in crate::eq::PRESETS {
                let on = self.set.eq_on && name == Some(n);
                let b = egui::Button::new(RichText::new(n).size(12.5).color(if on { Color32::BLACK } else { TEXT }))
                    .fill(if on { TEXT } else { HOVER })
                    .corner_radius(14)
                    .min_size(vec2(0.0, 26.0));
                if ui.add(b).clicked() {
                    self.set.eq = g;
                    self.set.eq_on = n != "Flat";
                }
            }
        });
        ui.add_space(10.0);
        let dim = !self.set.eq_on;
        ui.horizontal(|ui| {
            ui.spacing_mut().slider_width = 130.0;
            ui.spacing_mut().item_spacing.x = 10.0;
            for (i, f) in crate::eq::BANDS.iter().enumerate() {
                ui.vertical(|ui| {
                    ui.set_width(27.0);
                    let m = crate::eq::MAX_DB;
                    let v = self.set.eq[i];
                    let txt = if v.abs() < 0.05 { "0".to_string() } else if v.fract().abs() < 0.05 { format!("{v:+.0}") } else { format!("{v:+.1}") };
                    ui.label(RichText::new(txt).size(10.5).color(if dim { FAINT } else { DIM }));
                    let r = ui.add(egui::Slider::new(&mut self.set.eq[i], -m..=m).vertical().show_value(false).step_by(0.5));
                    if r.changed() {
                        self.set.eq_on = true;
                    }
                    if r.double_clicked() {
                        self.set.eq[i] = 0.0;
                    }
                    let label = if *f >= 1000.0 { format!("{}k", f / 1000.0) } else { format!("{f}") };
                    ui.label(RichText::new(label).size(11.0).color(DIM));
                });
            }
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("±{} dB", crate::eq::MAX_DB)).size(10.5).color(FAINT));
            ui.add_space(W - 110.0);
            if ui.small_button("Reset").clicked() {
                self.set.eq = [0.0; 10];
            }
        });
        if (self.set.eq_on, self.set.eq) != before {
            self.deck.set_eq(self.set.eq_on, self.set.eq);
            self.dirty();
        }
    }

    fn prefetch(&mut self, id: &str) {
        if self.prefetched.get(id).is_some_and(|at| at.elapsed() < Duration::from_secs(10 * 60)) {
            return;
        }
        if self.prefetched.len() >= 256 {
            self.prefetched.retain(|_, at| at.elapsed() < Duration::from_secs(10 * 60));
            if self.prefetched.len() >= 256 && let Some(oldest) = self.prefetched.iter().min_by_key(|(_, at)| **at).map(|(id, _)| id.clone()) {
                self.prefetched.remove(&oldest);
            }
        }
        self.prefetched.insert(id.to_string(), Instant::now());
        if !self.is_local(id) {
            let _ = self.cmd.send(Cmd::Prefetch { id: id.to_string() });
        }
    }

    fn prefetch_on_hover(&mut self, resp: &egui::Response, id: &str) {
        if !resp.hovered() {
            return;
        }
        match &self.hovered_since {
            Some((h, at)) if h == id => {
                if at.elapsed() > Duration::from_millis(120) {
                    self.prefetch(id);
                } else if !self.prefetched.contains_key(id) {
                    self.ctx.request_repaint_after(Duration::from_millis(260));
                }
            }
            _ => {
                self.hovered_since = Some((id.to_string(), Instant::now()));
                self.ctx.request_repaint_after(Duration::from_millis(260));
            }
        }
    }

    // ----- selftest -----

    fn run_test_commands(&mut self) {
        let mut cmds = Vec::new();
        if let Some((_, rx)) = &self.test {
            while let Ok(a) = rx.try_recv() {
                cmds.push(a);
            }
        }
        for a in cmds {
            match a {
                Auto::Search(q) => {
                    self.query = q;
                    self.tab = Tab::Songs;
                    self.search(Tab::Songs);
                }
                Auto::PlayFirst => {
                    if let Some(t) = self.songs.first().cloned() {
                        self.play_single(t);
                    }
                }
                Auto::PlayAt(i) => {
                    if let Some(t) = self.songs.get(i).cloned() {
                        self.play_single(t);
                    }
                }
                Auto::EqOn => {
                    self.set.eq_on = true;
                    self.set.eq = crate::eq::PRESETS[5].1; // Loudness: 9 active bands
                    self.deck.set_eq(true, self.set.eq);
                }
                Auto::Show(v) => match v.split_once(':') {
                    Some(("local", q)) => {
                        self.tab = Tab::Library;
                        self.query = q.to_string();
                        self.search(Tab::Library);
                    }
                    _ if v == "queue" => {
                        if self.now.is_none() {
                            self.now = self.lib.liked.first().cloned();
                            self.resume_at = self.now.as_ref().map(|_| 12.0);
                            self.user_q = self.lib.liked.iter().skip(1).take(3).cloned().collect();
                            self.up_next = self.lib.liked.iter().skip(4).cloned().collect();
                            self.up_next_name = "Liked songs".into();
                        }
                        self.go(View::Queue);
                    }
                    Some(("search", q)) | Some(("videos", q)) => {
                        self.query = q.to_string();
                        self.tab = if v.starts_with("videos") { Tab::Videos } else { Tab::Songs };
                        self.search(self.tab);
                    }
                    Some(("playlist", id)) => self.go(View::Page(Kind::Playlist, id.to_string())),
                    Some(("mine", i)) => self.go(View::Playlist(i.parse().unwrap_or(0))),
                    // the now-playing song's artist / album page
                    _ if v == "artist" || v == "album" => {
                        let t = self.loading.as_ref().map(|l| l.track.clone()).or_else(|| self.now.clone());
                        let page = t.and_then(|t| if v == "artist" { t.artist_id.map(|a| (Kind::Artist, a)) } else { t.album_id.map(|a| (Kind::Album, a)) });
                        if let Some((k, id)) = page {
                            self.go(View::Page(k, id));
                        }
                    }
                    _ => {
                        if v == "mini-guide" {
                            self.set.guide_mini = true;
                        }
                        self.go(match v.as_str() {
                            "explore" => View::Explore,
                            "watch" => View::Watch,
                            "library" => View::Library,
                            "history" => View::Recent,
                            "liked" => View::Liked,
                            "downloads" => View::Downloads,
                            _ => View::Home,
                        })
                    }
                },
                Auto::Next => self.next(),
                Auto::SeekFrac(f) => {
                    let d = self.duration();
                    self.seek(d * f);
                }
                Auto::SeekEnd(s) => {
                    let d = self.duration();
                    self.seek((d - s).max(0.0));
                }
                Auto::DownloadFirst => {
                    // into a temp folder, never the owner's Music folder
                    self.dl.dir = std::env::temp_dir().join("siege-music-dltest");
                    self.set.download_mib = 0.0;
                    if let Some(t) = self.songs.first().cloned() {
                        self.download(t);
                    }
                }
                Auto::PlayDownloaded => {
                    let list = self.dl.tracks();
                    if let Some(t) = list.first().cloned() {
                        self.play_single(t);
                    }
                }
                Auto::Scroll(v) => self.test_scroll = (v != 0.0).then(|| (v, Instant::now())),
                Auto::Minimize => self.ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true)),
                Auto::Quit => {
                    if self.dl.dir.ends_with("siege-music-dltest") {
                        let _ = std::fs::remove_dir_all(&self.dl.dir);
                    }
                    self.close = true;
                }
            }
        }
    }

    fn update_probe(&mut self, t0: Instant) {
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        if ms > self.max_frame_ms {
            self.max_frame_ms = ms;
        }
        let Some((probe, _)) = &self.test else { return };
        let mut p = probe.lock().unwrap();
        p.frames = self.frames;
        p.results = self.songs.len();
        p.queue = self.user_q.len() + self.up_next.len();
        p.token = self.loading.as_ref().map(|l| l.token).or(self.now_slot.as_ref().map(|s| s.token)).unwrap_or(self.token);
        p.now_title = self.now.as_ref().map(|t| t.title.clone()).unwrap_or_default();
        p.sounding = self.loading.is_none() && self.now_slot.as_ref().is_some_and(|s| s.first_sound().is_some()) && !self.deck.waiting();
        p.pos = self.deck.pos();
        p.dur = self.duration();
        p.preloaded = self.preload.as_ref().is_some_and(|p| p.slot.is_some());
        p.status = self.status.as_ref().map(|s| s.0.clone()).unwrap_or_default();
        p.starts = self.starts.clone();
        p.advanced = self.advanced.clone();
        p.gap_frames = self.deck.gap_frames();
        p.underrun_frames = self.deck.underrun_frames();
        p.max_frame_ms = p.max_frame_ms.max(ms); // the test resets it to 0 to measure a stretch
        p.tiles = crate::raster::TILES.load(Ordering::Relaxed);
        p.downloaded = self.dl.songs.len();
        p.download_failed = self.dl_failed;
        p.now_id = self.now.as_ref().map(|t| t.id.clone()).unwrap_or_default();
        p.playing = self.now_slot.is_some() && !self.paused && self.loading.is_none();
        p.pos_ms = unix_ms();
        p.friends = self.together.as_ref().map_or(0, |tg| tg.friends.len());
    }
}

fn lib_file_time() -> Option<std::time::SystemTime> {
    std::fs::metadata(crate::library::default_path()).and_then(|m| m.modified()).ok()
}


#[cfg(test)]
mod tests {
    use super::*;

    fn tr(id: &str) -> Track {
        Track { id: id.into(), title: id.to_uppercase(), artist: String::new(), album: String::new(), secs: None, artist_id: None, album_id: None }
    }

    fn ids<'a>(v: impl IntoIterator<Item = &'a Track>) -> String {
        v.into_iter().map(|t| t.id.as_str()).collect::<Vec<_>>().join(",")
    }

    #[test]
    fn mix_keeps_played_songs_in_order() {
        let mut m = Mix::of(&tr("a"));
        assert_eq!(m.title, "Mix - A");
        m.played(tr("a"));
        m.played(tr("a")); // the same song twice in a row (a retry) is one entry
        m.played(tr("b"));
        assert_eq!(ids(&m.done), "a,b");
    }

    #[test]
    fn mix_goes_back_without_losing_songs() {
        let mut m = Mix::new("Mix - A".into());
        for id in ["a", "b", "c"] {
            m.played(tr(id));
        }
        let mut up: VecDeque<Track> = [tr("e"), tr("f")].into();
        // playing d; back to b: c and d line up again before e
        let t = m.back_to(1, Some(tr("d")), &mut up);
        assert_eq!(t.map(|t| t.id), Some("b".into()));
        assert_eq!(ids(&m.done), "a");
        assert_eq!(ids(&up), "c,d,e,f");
        // the playing row (index = done.len()) isn't a jump back
        assert!(m.back_to(1, Some(tr("b")), &mut up).is_none());
        assert_eq!(ids(&up), "c,d,e,f");
    }
}
