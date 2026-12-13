//! Siege Music's video: its own small program, started by the player, so the player
//! itself never loads a graphics driver (that memory lives here, and is gone when the
//! video closes). It shows the playing song's picture, in step with the song: the
//! official music video when the player found one (lined up with the song by ear, see
//! src/align.rs), else the song's own video (for most songs, the album cover).
//!
//! Started as `siege-music-video.exe [--parent <hwnd>]`. With `--parent` it is a child
//! window inside the player's window (the watch page); without, its own window (pop-out).
//!
//! The player says, one line at a time on stdin:
//!   `video <json>`         show this song's picture (the line `yt::Video::line` makes):
//!                          {"id": song id, "title": "...",
//!                           "own": {"id", "secs", "streams": [[height, fps, url], ...], "audio": url,
//!                                   "chapters": [[start secs, title], ...]},
//!                           "mv": the music video, same shape, or null}
//!   `next <json>`          the song that plays next (same shape): get it ready now
//!   `clock <secs> <0|1> [len]` where the song is, whether it plays, and how long it is
//!   `parent <hwnd>`        move into this window (0: back to its own window)
//!   `rect <x> <y> <w> <h>` where, in the parent's client area (physical pixels)
//!   `show <0|1>`           hide / show (hidden: no decoding)
//!   `full <0|1>`           full screen on / off
//!   `clear`                nothing playing: drop the picture
//!   `open <url> [title]`   (older players) one H.264 stream on the song's timeline
//! and it closes when stdin ends (the player is gone) or its own window is closed.
//!
//! It tells the player, on stdout:
//!   `ready <video id>`     the song's picture is on screen (the music video's id or the song's)
//!   `none <why>`           this song has no picture to show (a child window hides)
//!   `full <0|1>`           went full screen / back (double-click, F, Esc, or `full`)
//!   `click`                a click on the picture. A double-click toggles full screen
//!                          and sends a second `click`, like YouTube's player
//!   `seek <secs>`          the scrub bar was dragged or clicked (src/video_controls.rs)
//!   `key <name>`           space and arrows, Ctrl+Left/Right (p/n), Ctrl+M (m).
//!                          On-screen controls also send k, j, l, p, n. Video handles F11 and Esc.
//! A child window hides until its first frame, so the player can draw the cover behind
//! it; between songs the last frame stays until the next song's first frame.
//!
//! Efficient by design: the GPU decodes (Windows' H.264 decoder in D3D11 mode) and the
//! GPU scales and converts (one shader draw, src/shaders/nv12.hlsl; the D3D11 video
//! processor where the shader can't read the decoder's surfaces) - the CPU only moves
//! pieces of the file around. It fetches ~15 s ahead, one ~5 s fragment at a time,
//! decoding each frame as soon as its bytes arrive (a seek fetches just the fragment it
//! lands in). The stream is picked by the size it's shown at (3/4 of it: 720p for the
//! watch page on a laptop, up to 1080p). It shows each frame when the song's clock
//! reaches it, and does nothing at all while paused, hidden or minimized.
//!
//! A still picture costs almost nothing: a frame that changes nothing (under 128 bytes,
//! every block skipped) is never shown again, and a stretch of them up to the next
//! keyframe isn't even decoded. Most songs' own video is the album cover: one decode
//! every few seconds instead of 25 a second. Memory touched only while a picture starts
//! (the decoder's setup, surfaces the GPU alone reads) goes back to Windows once it's up.
//!
//! CPU while playing: one wake-up per frame (it shows the frame, then decodes the next).
//! Nearly all of what's left is Windows: handing a frame to the screen (Present) costs
//! ~0.5 ms of CPU in DXGI and the driver on the dev laptop, and Windows' decoder about
//! as much again on its own threads, whatever the size. Things that cost CPU on every
//! frame and are avoided: asking DWM for its timing (twice a second instead), making the
//! scaler's views (kept), setting its rectangles (only when they change), the driver's
//! own worker thread (off: its hand-overs cost more than they save), waking up for each
//! network chunk (only when frames are short), and per-frame timing stats (tests only).
#![windows_subsystem = "windows"]

#[path = "../align.rs"]
mod align;
#[path = "../fmp4.rs"]
mod fmp4;
#[path = "../video_controls.rs"]
mod controls;
#[path = "../mem.rs"]
mod mem;

#[global_allocator]
static ALLOC: mem::Counting = mem::Counting;

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, Read, Write};
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

/// Fragments (~5 s each) fetched ahead of the one playing.
const AHEAD: usize = 3;
/// Decoded frames waiting to be shown (each holds one of the decoder's GPU surfaces;
/// Windows' decoder waits when it has none free, so no more than this): topped up to
/// READY when fewer than READY_LOW are left, so the window needn't wake for frames it
/// doesn't show (see `Pipe::same`).
const READY: usize = 3;
const READY_LOW: usize = 1;
/// "Something arrived" (from the stdin and fetch threads): wakes the window's wait.
const WM_WAKE: u32 = WM_APP + 1;
/// (winuser.h; the windows crate has it only with the Controls feature)
const WM_MOUSELEAVE: u32 = 0x02A3;
/// No fragment wanted (the header only).
const NONE: usize = usize::MAX;
/// The first look (~30 s of the song) is trusted when this share of its windows match,
/// this clearly; the whole song when this share matches.
const FIRST_SHARE: f32 = 0.75;
const FIRST_MARGIN: f32 = 0.10;
const WHOLE_SHARE: f32 = 0.45;
/// How long a new song keeps the last song's frame while its music video is lined up;
/// after that its own picture shows until the music video is ready.
const ALIGN_WAIT: Duration = Duration::from_millis(2500);

// ---------- what the player says ----------

/// A video: its H.264 streams (height, fps, url), smallest first, and its audio.
#[derive(Clone, Debug, Default, PartialEq)]
struct Pic {
    id: String,
    secs: f64,
    streams: Vec<(u32, u32, String)>,
    audio: Option<String>,
    /// its chapters (YouTube's timestamps), on its own timeline
    chapters: controls::Chapters,
}

/// A song's picture: its own video, and its music video if the player found one.
#[derive(Clone, Debug, Default, PartialEq)]
struct Item {
    id: String,
    title: String,
    own: Pic,
    mv: Option<Pic>,
}

impl Item {
    /// The music video can be lined up with the song (both have audio).
    fn alignable(&self) -> bool {
        self.mv.as_ref().is_some_and(|m| m.audio.is_some()) && self.own.audio.is_some()
    }
}

#[derive(Debug, PartialEq)]
enum In {
    Video(Item),
    Next(Item),
    /// `dur`: the song's length (0: not said; older players)
    Clock { pos: f64, playing: bool, dur: f64 },
    Parent(isize),
    Rect(i32, i32, i32, i32),
    Show(bool),
    Full(bool),
    Clear,
}

fn parse_item(j: &str) -> Option<Item> {
    let v: serde_json::Value = serde_json::from_str(j).ok()?;
    let pic = |p: &serde_json::Value| -> Option<Pic> {
        Some(Pic {
            id: p["id"].as_str().unwrap_or("").into(),
            secs: p["secs"].as_f64().unwrap_or(0.0),
            streams: p["streams"].as_array()?.iter().filter_map(|s| Some((s[0].as_u64()? as u32, s[1].as_u64()? as u32, s[2].as_str()?.to_string()))).collect(),
            audio: p["audio"].as_str().map(String::from),
            chapters: p["chapters"].as_array().map(|c| c.iter().filter_map(|c| Some((c[0].as_f64()?, c[1].as_str()?.to_string()))).collect()).unwrap_or_default(),
        })
    };
    Some(Item { id: v["id"].as_str()?.into(), title: v["title"].as_str().unwrap_or("").into(), own: pic(&v["own"])?, mv: pic(&v["mv"]).filter(|m| !m.streams.is_empty()) })
}

fn parse_line(line: &str) -> Option<In> {
    let line = line.trim_end();
    let (verb, rest) = line.split_once(' ').unwrap_or((line, ""));
    let mut n = rest.split_whitespace();
    let mut num = || n.next()?.parse::<i64>().ok();
    Some(match verb {
        "video" => In::Video(parse_item(rest)?),
        "next" => In::Next(parse_item(rest)?),
        "open" => {
            let (url, title) = rest.split_once(' ').unwrap_or((rest, ""));
            if url.is_empty() {
                return None;
            }
            In::Video(Item { id: url.into(), title: title.into(), own: Pic { streams: vec![(0, 0, url.into())], ..Default::default() }, mv: None })
        }
        "clock" => {
            let mut it = rest.split_whitespace();
            In::Clock { pos: it.next()?.parse().ok()?, playing: it.next()? == "1", dur: it.next().and_then(|d| d.parse().ok()).unwrap_or(0.0) }
        }
        "parent" => In::Parent(num()? as isize),
        "rect" => In::Rect(num()? as i32, num()? as i32, num()? as i32, num()? as i32),
        "show" => In::Show(num()? != 0),
        "full" => In::Full(num()? != 0),
        "clear" => In::Clear,
        _ => return None,
    })
}

// ---------- shared between the threads ----------

static mut HWND_MAIN: HWND = HWND(std::ptr::null_mut());
static OUT: OnceLock<Mutex<Sender<String>>> = OnceLock::new();
static HTTP: OnceLock<reqwest::blocking::Client> = OnceLock::new();
static T0: OnceLock<Instant> = OnceLock::new();
/// The height (physical pixels) the picture is shown at: picks the stream.
static NEED_H: AtomicU32 = AtomicU32::new(540);
/// The playing song is still being lined up or hasn't shown its picture yet: getting
/// the next song ready waits (the network is slow enough without it).
static BUSY: AtomicBool = AtomicBool::new(true);

/// The window wants frames now (else it picks them up when it next wakes for a frame:
/// a wake-up per network chunk costs more than the chunk).
static HUNGRY: AtomicBool = AtomicBool::new(true);

fn wait_not_busy() {
    let t = Instant::now();
    while BUSY.load(Ordering::Relaxed) && t.elapsed() < Duration::from_secs(30) {
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn wake() {
    unsafe {
        #[allow(static_mut_refs)]
        let h = HWND_MAIN;
        if !h.0.is_null() {
            let _ = PostMessageW(Some(h), WM_WAKE, WPARAM(0), LPARAM(0));
        }
    }
}

/// A line to the player (stdout). A writer thread does the writing, so a player that
/// doesn't read can't stall the window.
fn out(line: impl Into<String>) {
    if let Some(tx) = OUT.get() {
        let _ = tx.lock().unwrap().send(line.into());
    }
}

fn http() -> &'static reqwest::blocking::Client {
    HTTP.get_or_init(|| reqwest::blocking::Client::builder().connect_timeout(Duration::from_secs(10)).timeout(Duration::from_secs(30)).pool_idle_timeout(Duration::from_secs(90)).build().unwrap_or_default())
}

/// Tests: SIEGE_MUSIC_VIDEO_PACE=1 measures each frame's timing (asking DXGI after every
/// frame costs CPU, so only when asked).
fn pacing() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SIEGE_MUSIC_VIDEO_PACE").is_some())
}

/// Frames not shown again (the same picture), for the test log.
static SKIPPED: AtomicU32 = AtomicU32::new(0);

fn logging() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SIEGE_MUSIC_VIDEO_LOG").is_some())
}

/// Hand back the memory touched only while starting a picture (the decoder's and the
/// swap chain's setup, buffers the GPU alone reads): what's used stays, the rest is
/// the system's again. Once each picture is up, not on a timer.
fn trim() {
    unsafe {
        let _ = windows::Win32::System::ProcessStatus::EmptyWorkingSet(GetCurrentProcess());
    }
}

/// Tests: SIEGE_MUSIC_VIDEO_LOG=<file> gets timings and a line every 2 s.
fn vlog(s: &str) {
    static PATH: OnceLock<Option<std::ffi::OsString>> = OnceLock::new();
    if let Some(p) = PATH.get_or_init(|| std::env::var_os("SIEGE_MUSIC_VIDEO_LOG"))
        && let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p)
    {
        let ms = T0.get().map_or(0, |t| t.elapsed().as_millis());
        let _ = writeln!(f, "{ms:>7} {s}");
    }
}

type Header = Arc<(fmp4::Init, Vec<fmp4::Frag>)>;

/// Kept for reuse: stream headers, fragments already fetched (a seek back, or the next
/// song got ready ahead), and how each song lines up with its music video.
#[derive(Default)]
struct Store {
    headers: VecDeque<(String, Header)>,
    frags: VecDeque<(String, usize, Arc<Vec<u8>>)>,
    aligned: HashMap<String, Aligned>,
    aligning: HashSet<String>,
}

#[derive(Clone, Debug, PartialEq)]
enum Aligned {
    /// The music video, on this map.
    Map(align::Map),
    /// Not sure yet (the first look didn't match): the song's own picture for now.
    Unsure,
    /// It doesn't line up: the song's own picture.
    No,
}

impl Store {
    fn header(&self, url: &str) -> Option<Header> {
        self.headers.iter().find(|(u, _)| u == url).map(|(_, h)| h.clone())
    }
    fn put_header(&mut self, url: &str, h: Header) {
        self.headers.retain(|(u, _)| u != url);
        self.headers.push_back((url.to_string(), h));
        while self.headers.len() > 12 {
            self.headers.pop_front();
        }
    }
    fn frag(&self, url: &str, i: usize) -> Option<Arc<Vec<u8>>> {
        self.frags.iter().find(|(u, j, _)| u == url && *j == i).map(|(_, _, b)| b.clone())
    }
    fn put_frag(&mut self, url: &str, i: usize, b: Arc<Vec<u8>>) {
        self.frags.retain(|(u, j, _)| !(u == url && *j == i));
        self.frags.push_back((url.to_string(), i, b));
        // at most ~4 MB (the next song's first fragments, a seek back)
        while self.frags.iter().map(|f| f.2.len()).sum::<usize>() > 4 << 20 && self.frags.len() > 1 {
            self.frags.pop_front();
        }
    }
}

type Shared = Arc<Mutex<Store>>;

enum Got {
    Header { sgen: u64, hdr: Header },
    Frames { sgen: u64, seek: u64, frames: Vec<fmp4::Frame> },
    Failed { sgen: u64, why: String },
    /// A song's alignment changed (see `Store::aligned`).
    Aligned { id: String },
}

/// What the fetch thread should do.
#[derive(Default)]
struct Want {
    sgen: u64,
    url: String,
    /// bumped on a seek: fetching restarts at `from` (NONE: just the header)
    seek: u64,
    from: usize,
    /// the fragment being shown: fetch up to AHEAD past it
    at: usize,
}

fn main() {
    T0.get_or_init(Instant::now);
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let args: Vec<String> = std::env::args().collect();
    let parent = args.iter().position(|a| a == "--parent").and_then(|i| args.get(i + 1)).and_then(|s| s.parse::<isize>().ok()).unwrap_or(0);
    let (out_tx, out_rx) = channel::<String>();
    let _ = OUT.set(Mutex::new(out_tx));
    std::thread::spawn(move || {
        let mut so = std::io::stdout();
        for line in out_rx {
            if writeln!(so, "{line}").and_then(|_| so.flush()).is_err() {
                return;
            }
        }
    });
    let (in_tx, in_rx) = channel::<Option<In>>();
    std::thread::spawn(move || read_stdin(in_tx));
    let store: Shared = Arc::default();
    let want = Arc::new((Mutex::new(Want::default()), Condvar::new()));
    let (got_tx, got_rx) = channel::<Got>();
    {
        let (want, store, tx) = (want.clone(), store.clone(), got_tx.clone());
        std::thread::spawn(move || fetch_loop(want, store, tx));
    }
    let _ = http(); // its connection pool, made while the window opens
    if let Err(e) = unsafe { run(parent, in_rx, got_rx, got_tx, want, store) } {
        vlog(&format!("video: {e}"));
    }
}

fn read_stdin(tx: Sender<Option<In>>) {
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Some(msg) = parse_line(&line) else { continue };
        if tx.send(Some(msg)).is_err() {
            return;
        }
        wake();
    }
    let _ = tx.send(None); // the player is gone: close
    wake();
}

// ---------- fetching ----------

fn range(url: &str, a: u64, b: u64) -> std::result::Result<Vec<u8>, String> {
    let r = http().get(url).header("Range", format!("bytes={a}-{b}")).send().and_then(|r| r.error_for_status()).map_err(|e| e.to_string())?;
    let mut v = Vec::with_capacity((b - a + 1) as usize);
    r.take(b - a + 1).read_to_end(&mut v).map_err(|e| e.to_string())?;
    Ok(v)
}

/// A big range as three at once (YouTube sometimes slows each connection down).
fn range_par(url: &str, a: u64, b: u64) -> std::result::Result<Vec<u8>, String> {
    let n = b - a + 1;
    if n < 400_000 {
        return range(url, a, b);
    }
    let third = n / 3;
    std::thread::scope(|s| {
        let parts: Vec<_> = (0..3u64).map(|k| s.spawn(move || range(url, a + k * third, if k == 2 { b } else { a + (k + 1) * third - 1 }))).collect();
        let mut all = Vec::with_capacity(n as usize);
        for p in parts {
            all.extend(p.join().map_err(|_| "fetch thread".to_string())??);
        }
        Ok(all)
    })
}

/// The start of a file, enough for `ftyp moov sidx` (they're a few KB).
fn file_head(url: &str) -> std::result::Result<Vec<u8>, String> {
    let mut n = 8 * 1024;
    let head = |n: u64| -> std::result::Result<Vec<u8>, String> {
        // a few KB: a connection that stalls is dropped after 4 s and asked again
        let mut err = String::new();
        for _ in 0..3 {
            let r = http().get(url).header("Range", format!("bytes=0-{}", n - 1)).timeout(Duration::from_secs(4)).send().and_then(|r| r.error_for_status());
            match r.and_then(|r| r.bytes()) {
                Ok(b) => return Ok(b.to_vec()),
                Err(e) => err = e.to_string(),
            }
        }
        Err(err)
    };
    for _ in 0..4 {
        let b = head(n as u64)?;
        if let Some(len) = fmp4::header_len(&b) {
            return Ok(b[..len].to_vec());
        }
        n *= 4;
    }
    Err("not a video we can show".into())
}

fn get_header(store: &Shared, url: &str) -> std::result::Result<Header, String> {
    if let Some(h) = store.lock().unwrap().header(url) {
        return Ok(h);
    }
    let h = Arc::new(fmp4::parse_header(&file_head(url)?).ok_or("not a video we can show")?);
    store.lock().unwrap().put_header(url, h.clone());
    Ok(h)
}

/// A piece of a range, read on its own thread: (part, bytes) or (part, None) when done.
type Piece = (usize, std::result::Result<Option<Vec<u8>>, String>);

/// Read bytes `a..=b` on a thread, sending them over as they arrive. A stalled
/// connection holds up only that thread (it's dropped, and the range asked again).
fn reader(url: &str, part: usize, a: u64, b: u64, tx: Sender<Piece>) {
    let url = url.to_string();
    std::thread::spawn(move || {
        let r = http().get(&url).header("Range", format!("bytes={a}-{b}")).send().and_then(|r| r.error_for_status());
        let mut r = match r {
            Ok(r) => r.take(b - a + 1),
            Err(e) => {
                let _ = tx.send((part, Err(e.to_string())));
                return;
            }
        };
        let mut chunk = vec![0u8; 64 * 1024];
        loop {
            match r.read(&mut chunk) {
                Ok(0) => {
                    let _ = tx.send((part, Ok(None)));
                    return;
                }
                Ok(n) => {
                    if tx.send((part, Ok(Some(chunk[..n].to_vec())))).is_err() {
                        return; // given up on: stop reading
                    }
                }
                Err(e) => {
                    let _ = tx.send((part, Err(e.to_string())));
                    return;
                }
            }
        }
    });
}

/// Fetch fragment `i`, handing over its frames as their bytes arrive (`give` returns
/// false to stop: a seek or a new video; `stale` says so while waiting). Ok(true) when
/// it was all handed over.
///
/// YouTube sometimes slows each connection down, or one stalls: a big fragment comes as
/// three ranges at once, each read on its own thread; the first decodes as it arrives,
/// the others join in order. A range with no bytes for 2.5 s is asked again from where
/// it stopped.
fn get_frag(store: &Shared, url: &str, init: &fmp4::Init, f: fmp4::Frag, i: usize, stale: &dyn Fn() -> bool, mut give: impl FnMut(Vec<fmp4::Frame>) -> bool) -> std::result::Result<bool, String> {
    let frames = |buf: &[u8], table: &[fmp4::Sample], from: usize, to: usize| -> Vec<fmp4::Frame> {
        table[from..to].iter().filter_map(|s| Some(fmp4::Frame { data: fmp4::annexb(init, buf.get(s.pos..s.pos + s.size)?, s.key)?, pts: s.pts, dur: s.dur, key: s.key })).collect()
    };
    if let Some(b) = store.lock().unwrap().frag(url, i) {
        let table = fmp4::frag_table(init.timescale, &b).ok_or("broken fragment")?;
        return Ok(give(frames(&b, &table, 0, table.len())));
    }
    let end = f.offset + f.size as u64 - 1;
    let t0 = Instant::now();
    let n: usize = if f.size > 600_000 { 3 } else { 1 };
    let psize = f.size as u64 / n as u64;
    let bounds: Vec<(u64, u64)> = (0..n as u64).map(|k| (f.offset + k * psize, if k + 1 == n as u64 { end } else { f.offset + (k + 1) * psize - 1 })).collect();
    // each part's bytes so far, whether it's done, when bytes last came, and its thread's
    // tag (a restarted part's old thread is ignored)
    let mut got: Vec<Vec<u8>> = vec![Vec::new(); n];
    let mut done = vec![false; n];
    let mut last = vec![Instant::now(); n];
    let mut tag = vec![0usize; n];
    let mut again = vec![false; n]; // its reader ended early: ask again now
    let mut tries = 0;
    let (tx, rx) = channel::<Piece>();
    for (k, b) in bounds.iter().enumerate().take(n) {
        reader(url, k * 1000, b.0, b.1, tx.clone());
    }
    let mut table: Option<Vec<fmp4::Sample>> = None;
    let mut sent = 0usize;
    let mut buf: Vec<u8> = Vec::with_capacity(f.size as usize);
    let mut joined = 0usize; // parts copied into `buf` whole
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok((id, piece)) => {
                let (k, t) = (id / 1000, id % 1000);
                if t == tag[k] && !done[k] {
                    match piece {
                        Ok(Some(b)) => {
                            got[k].extend_from_slice(&b);
                            last[k] = Instant::now();
                        }
                        Ok(None) if got[k].len() as u64 > bounds[k].1 - bounds[k].0 => done[k] = true,
                        Ok(None) | Err(_) => again[k] = true,
                    }
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => return Err("fetch threads gone".into()),
        }
        if stale() {
            return Ok(false);
        }
        // a stalled part: ask again from where it got to
        for k in 0..n {
            if !done[k] && (again[k] || last[k].elapsed() > Duration::from_millis(2500)) {
                again[k] = false;
                tries += 1;
                if tries > 12 {
                    return Err("the network stalls".into());
                }
                tag[k] += 1;
                last[k] = Instant::now();
                let from = bounds[k].0 + got[k].len() as u64;
                if from > bounds[k].1 {
                    done[k] = true;
                    continue;
                }
                reader(url, k * 1000 + tag[k], from, bounds[k].1, tx.clone());
            }
        }
        // the bytes in order so far: whole parts, then the next one as far as it got
        while joined < n && done[joined] {
            buf.truncate(bounds[joined].0 as usize - f.offset as usize);
            buf.extend_from_slice(&got[joined]);
            joined += 1;
        }
        let view_len = if joined < n {
            buf.truncate(bounds[joined].0 as usize - f.offset as usize);
            buf.extend_from_slice(&got[joined]);
            buf.len()
        } else {
            buf.len()
        };
        if table.is_none() {
            table = fmp4::frag_table(init.timescale, &buf[..view_len]);
        }
        if let Some(t) = &table {
            let upto = t.iter().take_while(|s| s.pos + s.size <= view_len).count();
            if upto > sent {
                let fr = frames(&buf, t, sent, upto);
                sent = upto;
                if !give(fr) {
                    return Ok(false);
                }
            }
        }
        if joined == n {
            break;
        }
    }
    if table.as_ref().is_none_or(|t| sent < t.len()) {
        return Err("cut short".into());
    }
    if buf.len() > 150_000 {
        measured(buf.len() as f64 / t0.elapsed().as_secs_f64().max(0.001));
    }
    store.lock().unwrap().put_frag(url, i, Arc::new(buf));
    Ok(true)
}

fn fetch_loop(want: Arc<(Mutex<Want>, Condvar)>, store: Shared, tx: Sender<Got>) {
    let mut sgen = 0;
    let mut seek = u64::MAX;
    let mut hdr: Option<Header> = None;
    let mut next = NONE;
    let mut url = String::new();
    loop {
        // wait for something to do
        let (w_gen, w_url, w_seek, w_from, w_at) = {
            let (m, cv) = &*want;
            let mut g = m.lock().unwrap();
            loop {
                let more = hdr.as_ref().is_some_and(|h| next < h.1.len() && next <= g.at.saturating_add(AHEAD));
                if !g.url.is_empty() && (g.sgen != sgen || g.seek != seek || more) {
                    break;
                }
                g = cv.wait(g).unwrap();
            }
            (g.sgen, g.url.clone(), g.seek, g.from, g.at)
        };
        if w_gen != sgen {
            sgen = w_gen;
            url = w_url;
            hdr = None;
            seek = u64::MAX;
            let t = Instant::now();
            match get_header(&store, &url) {
                Ok(h) => {
                    vlog(&format!("header in {} ms ({}x{}, {} fragments)", t.elapsed().as_millis(), h.0.width, h.0.height, h.1.len()));
                    let _ = tx.send(Got::Header { sgen, hdr: h.clone() });
                    hdr = Some(h);
                }
                Err(why) => {
                    let _ = tx.send(Got::Failed { sgen, why });
                    wake();
                    let (m, cv) = &*want;
                    let mut g = m.lock().unwrap();
                    while g.sgen == sgen {
                        g = cv.wait(g).unwrap();
                    }
                    continue;
                }
            }
            wake();
        }
        if w_seek != seek {
            seek = w_seek;
            next = w_from;
        }
        let Some(h) = hdr.clone() else { continue };
        if next >= h.1.len() || next > w_at.saturating_add(AHEAD) {
            continue;
        }
        let stale = || {
            let g = want.0.lock().unwrap();
            g.sgen != sgen || g.seek != seek
        };
        let r = get_frag(&store, &url, &h.0, h.1[next], next, &stale, |frames| {
            if !frames.is_empty() {
                let _ = tx.send(Got::Frames { sgen, seek, frames });
                if HUNGRY.load(Ordering::Relaxed) {
                    wake();
                }
            }
            !stale()
        });
        vlog(&format!("fragment {next} (seek {seek}): {r:?}"));
        match r {
            Ok(true) => next += 1,
            Ok(false) => {} // a seek or a new video came in: start over with it
            Err(_) => std::thread::sleep(Duration::from_millis(500)), // a blip: try that fragment again
        }
    }
}

// ---------- lining up a song with its music video ----------

struct Track {
    url: String,
    secs: f64,
    init: fmp4::AudioInit,
    frags: Vec<fmp4::Frag>,
}

fn audio_track(url: &str, secs: f64) -> Option<Track> {
    let (init, frags) = fmp4::parse_audio_header(&file_head(url).ok()?)?;
    let end = frags.last().map_or(0.0, |f| f.start + f.dur);
    Some(Track { url: url.to_string(), secs: if secs > 0.0 { secs } else { end }, init, frags })
}

impl Track {
    /// Fragments `a..=b`: one request.
    fn fetch(&self, a: usize, b: usize) -> Option<Vec<(usize, Vec<u8>)>> {
        let (fa, fb) = (self.frags[a], self.frags[b]);
        let all = range_par(&self.url, fa.offset, fb.offset + fb.size as u64 - 1).ok()?;
        (a..=b)
            .map(|i| {
                let f = self.frags[i];
                let at = (f.offset - fa.offset) as usize;
                Some((i, all.get(at..at + f.size as usize)?.to_vec()))
            })
            .collect()
    }
    /// The envelope of these fragments (consecutive).
    fn envelope(&self, got: &[(usize, Vec<u8>)]) -> Option<align::Env> {
        let mut ear = align::Ear::new(&self.init)?;
        for (_, b) in got {
            for s in fmp4::frag_table(self.init.timescale, b)? {
                ear.push(s.pts, b.get(s.pos..s.pos + s.size)?);
            }
        }
        Some(ear.envelope())
    }
}

/// Whole-song alignments, kept on disk (a few KB): a song played again shows its music
/// video without lining it up again. Keyed "<song id> <music video id>"; null: no match.
fn maps_file() -> std::path::PathBuf {
    std::env::temp_dir().join("siege-music").join("video-maps.json")
}

fn maps() -> &'static Mutex<serde_json::Map<String, serde_json::Value>> {
    static M: OnceLock<Mutex<serde_json::Map<String, serde_json::Value>>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(std::fs::read(maps_file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()))
}

fn remembered(item: &Item) -> Option<Aligned> {
    let key = format!("{} {}", item.id, item.mv.as_ref()?.id);
    let v = maps().lock().unwrap().get(&key)?.clone();
    if v.is_null() {
        return Some(Aligned::No);
    }
    let map: align::Map = v.as_array()?.iter().filter_map(|e| Some((e[0].as_f64()?, e[1].as_f64()?))).collect();
    (!map.is_empty()).then_some(Aligned::Map(map))
}

fn remember(item: &Item, a: &Aligned) {
    let Some(mv) = &item.mv else { return };
    let v = match a {
        Aligned::Map(m) => serde_json::json!(m),
        Aligned::No => serde_json::Value::Null,
        Aligned::Unsure => return,
    };
    let mut m = maps().lock().unwrap();
    m.insert(format!("{} {}", item.id, mv.id), v);
    while m.len() > 3000 {
        let Some(k) = m.keys().next().cloned() else { break };
        m.remove(&k);
    }
    let _ = std::fs::create_dir_all(maps_file().parent().unwrap());
    let _ = std::fs::write(maps_file(), serde_json::to_vec(&*m).unwrap_or_default());
}

/// Line the song up with its music video: first a look around song second `from`
/// (~30 s of the song: quick), then - once the video plays, or straight away for the
/// next song - the whole song. Results go to `store.aligned` and a `Got::Aligned`.
/// Lining up is background work: it yields to the frames (and everything else).
fn low_priority() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
    }
}

fn align_job(store: Shared, tx: Sender<Got>, item: Item, from: f64, soon: bool, shown: Arc<AtomicBool>) {
    low_priority();
    if soon {
        wait_not_busy();
    }
    let id = item.id.clone();
    let mv = item.mv.clone().unwrap_or_default();
    let set = |a: Aligned| {
        let mut s = store.lock().unwrap();
        if s.aligned.get(&id) != Some(&a) {
            s.aligned.insert(id.clone(), a);
            drop(s);
            let _ = tx.send(Got::Aligned { id: id.clone() });
            wake();
        }
    };
    let t0 = Instant::now();
    let (song, video) = std::thread::scope(|s| {
        let a = s.spawn(|| audio_track(item.own.audio.as_deref().unwrap_or(""), item.own.secs));
        let b = s.spawn(|| audio_track(mv.audio.as_deref().unwrap_or(""), mv.secs));
        (a.join().ok().flatten(), b.join().ok().flatten())
    });
    let (Some(song), Some(video)) = (song, video) else {
        set(Aligned::No);
        store.lock().unwrap().aligning.remove(&id);
        return;
    };
    if song.frags.is_empty() || video.frags.is_empty() {
        set(Aligned::No);
        store.lock().unwrap().aligning.remove(&id);
        return;
    }
    // offsets to try: the length difference (an intro and/or outro), and 15 s either way
    let d = video.secs - song.secs;
    let (lo, hi) = (d.min(0.0) - 15.0, d.max(0.0) + 15.0);
    let (sa, sb) = ((from - 2.0).max(0.0), (from + 30.0).min(song.secs));
    let (va, vb) = ((sa + lo).max(0.0), (sb + hi).min(video.secs));
    let (si, sj) = (fmp4::frag_at(&song.frags, sa), fmp4::frag_at(&song.frags, sb));
    let (vi, vj) = (fmp4::frag_at(&video.frags, va), fmp4::frag_at(&video.frags, vb));
    let (sgot, vgot) = std::thread::scope(|s| {
        let a = s.spawn(|| song.fetch(si, sj));
        let b = s.spawn(|| video.fetch(vi, vj));
        (a.join().ok().flatten(), b.join().ok().flatten())
    });
    let first = match (sgot.as_ref().and_then(|g| song.envelope(g)), vgot.as_ref().and_then(|g| video.envelope(g))) {
        (Some(se), Some(ve)) => align::align(&se, &ve, lo, hi),
        _ => None,
    };
    vlog(&format!("aligned {id} (first look, song {sa:.0}-{sb:.0}s) in {} ms: {first:?}", t0.elapsed().as_millis()));
    match &first {
        // only a clear match: a chorus that repeats can fit several offsets in 30 s
        Some(f) if f.share >= FIRST_SHARE && f.margin >= FIRST_MARGIN && !f.map.is_empty() => set(Aligned::Map(f.map.clone())),
        _ => set(Aligned::Unsure),
    }
    if soon {
        prefetch_first(&store, &item);
    }
    // the whole song, when the network is free (the first frames are in)
    let wait = Instant::now();
    while !soon && !shown.load(Ordering::Relaxed) && wait.elapsed() < Duration::from_secs(4) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let t1 = Instant::now();
    let all = |t: &Track, got: Option<Vec<(usize, Vec<u8>)>>, i: usize, j: usize| -> Option<align::Env> {
        low_priority();
        let mut parts = got?;
        if i > 0 {
            parts.splice(0..0, t.fetch(0, i - 1)?);
        }
        if j + 1 < t.frags.len() {
            parts.extend(t.fetch(j + 1, t.frags.len() - 1)?);
        }
        t.envelope(&parts)
    };
    let (se, ve) = std::thread::scope(|s| {
        let a = s.spawn(|| all(&song, sgot, si, sj));
        let b = s.spawn(|| all(&video, vgot, vi, vj));
        (a.join().ok().flatten(), b.join().ok().flatten())
    });
    let whole = match (&se, &ve) {
        (Some(se), Some(ve)) => align::align(se, ve, lo, hi),
        _ => None,
    };
    vlog(&format!("aligned {id} (whole song) in {} ms: {whole:?}", t1.elapsed().as_millis()));
    let decided = match whole {
        Some(f) if f.share >= WHOLE_SHARE && !f.map.is_empty() => Some(Aligned::Map(f.map)),
        Some(_) => Some(Aligned::No),
        None => None, // a network blip: keep the first look
    };
    if let Some(a) = decided {
        remember(&item, &a);
        set(a);
    }
    store.lock().unwrap().aligning.remove(&id);
    if soon {
        prefetch_first(&store, &item); // in case the map changed
    }
}

/// The stream to fetch for a shown height: the smallest at least ~3/4 that tall (the
/// scaler's upscaling is unseen at that; the decoder's memory goes with the picture's
/// size: 720p takes less than half what 1080p does).
fn pick(streams: &[(u32, u32, String)], need: u32) -> usize {
    streams.iter().position(|s| s.0 as f64 >= need as f64 * 0.75).unwrap_or(streams.len().saturating_sub(1))
}

/// How fast fragments arrive (bytes/s, a running average; 0: not known yet).
static THRU: Mutex<f64> = Mutex::new(0.0);

fn measured(bps: f64) {
    let mut t = THRU.lock().unwrap();
    *t = if *t == 0.0 { bps } else { *t * 0.6 + bps * 0.4 };
}

/// A stream's bytes per second, from its header (fetched ahead for every height).
fn rate_of(store: &Shared, url: &str) -> Option<f64> {
    let h = store.lock().unwrap().header(url)?;
    let (bytes, secs) = h.1.iter().fold((0u64, 0f64), |a, f| (a.0 + f.size as u64, a.1 + f.dur));
    (secs > 0.0).then(|| bytes as f64 / secs)
}

/// The stream to fetch: tall enough for the size it's shown at, and no more than the
/// network keeps up with (with room to spare: half of what fragments arrive at). Before
/// anything was measured, at most 720p.
fn pick_now(store: &Shared, streams: &[(u32, u32, String)]) -> usize {
    let mut i = pick(streams, NEED_H.load(Ordering::Relaxed));
    let thru = *THRU.lock().unwrap();
    if thru == 0.0 {
        while i > 0 && streams[i].0 > 720 {
            i -= 1;
        }
        return i;
    }
    while i > 0 && rate_of(store, &streams[i].2).is_some_and(|r| r > thru * 0.5) {
        i -= 1;
    }
    i
}

/// The next song: its stream header and first fragment, fetched now.
fn prefetch_first(store: &Shared, item: &Item) {
    wait_not_busy();
    let aligned = store.lock().unwrap().aligned.get(&item.id).cloned();
    let (pic, t) = match (&aligned, &item.mv) {
        (Some(Aligned::Map(m)), Some(mv)) => (mv, align::video_time(m, 0.0)),
        _ => (&item.own, 0.0),
    };
    if pic.streams.is_empty() {
        return;
    }
    let url = &pic.streams[pick(&pic.streams, NEED_H.load(Ordering::Relaxed))].2;
    let t0 = Instant::now();
    if let Ok(h) = get_header(store, url) {
        // the first ~10 s: the song starts with something in hand while the next is fetched
        let i = fmp4::frag_at(&h.1, t.max(0.0));
        for j in i..(i + 2).min(h.1.len()) {
            if store.lock().unwrap().frag(url, j).is_none() {
                let _ = get_frag(store, url, &h.0, h.1[j], j, &|| false, |_| true);
            }
        }
        vlog(&format!("next song {} ready in {} ms (fragment {i})", item.id, t0.elapsed().as_millis()));
    }
}

// ---------- the window ----------

/// The window's state that the window procedure needs (all on the window's thread).
struct Ui {
    parent: HWND,
    /// where, in the parent
    rect: Option<RECT>,
    show: bool,
    /// a frame is on screen (a child window shows only then)
    has_frame: bool,
    full: bool,
    /// the pop-out window's place before full screen
    saved: Option<(RECT, i32)>,
    resized: bool,
    last_move: Instant,
    cursor_hidden: bool,
    /// the controls (src/video_controls.rs): the pointer is over the window (and where),
    /// the scrub bar is being dragged (to where, 0..1), the button pressed
    hover: bool,
    tracking: bool,
    mouse: (f32, f32),
    drag: Option<f64>,
    down: Option<controls::Hit>,
    /// the song's length and whether it plays (for the bar), from the player's clock
    dur: f64,
    playing: bool,
    /// a seek just asked for: the bar shows it until the player's clock catches up
    seek_to: Option<(f64, Instant)>,
}

/// The controls' layout for the window as it is now.
fn controls_layout(h: HWND) -> controls::Layout {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(h, &mut rc);
    }
    let s = unsafe { GetDpiForWindow(h) }.max(96) as f32 / 96.0;
    controls::layout((rc.right - rc.left).max(1) as f32, (rc.bottom - rc.top).max(1) as f32, s)
}

fn mouse_at(l: LPARAM) -> (f32, f32) {
    ((l.0 & 0xffff) as i16 as f32, ((l.0 >> 16) & 0xffff) as i16 as f32)
}

/// The controls show: the pointer moved over the picture in the last 2.5 s (or rests on
/// them, or it's paused), or the bar is being dragged.
fn controls_up(u: &Ui) -> bool {
    let rest = Duration::from_millis(2500);
    u.drag.is_some() || (u.hover && (!u.playing || u.last_move.elapsed() < rest || controls_layout(unsafe { HWND_MAIN }).in_strip(u.mouse.1)))
}

/// What the controls show now (None: they're hidden).
fn overlay(hwnd: HWND, cur: &Option<Cur>, song: f64) -> Option<controls::Draw> {
    use controls::Hit;
    let u = ui();
    if !controls_up(u) {
        return None;
    }
    let dur = if u.dur > 0.0 { u.dur } else { cur.as_ref().map_or(0.0, |c| c.item.own.secs) };
    let l = controls_layout(hwnd);
    let pos = match (u.drag, u.seek_to) {
        (Some(f), _) => f * dur,
        (None, Some((t, _))) => t,
        _ => song,
    };
    let hot = if u.hover && u.drag.is_none() { l.hit(u.mouse.0, u.mouse.1) } else { None };
    let over_bar = (hot == Some(Hit::Bar) && dur > 0.0).then(|| (u.mouse.0, l.frac(u.mouse.0) * dur));
    // the song's own video is on the song's timeline (a music video's chapters aren't)
    let chapters = cur.as_ref().map(|c| c.item.own.chapters.clone()).unwrap_or_default();
    Some(controls::Draw { pos: pos.clamp(0.0, dur.max(0.0)), dur, playing: u.playing, full: u.full, hot: hot.filter(|h| *h != Hit::Bar), over_bar, dragging: u.drag.is_some(), chapters })
}

/// A press on a control: true when it was one (not a click on the picture).
unsafe fn press(h: HWND, x: f32, y: f32) -> bool {
    unsafe {
        let u = ui();
        let l = controls_layout(h);
        match l.hit(x, y) {
            Some(controls::Hit::Bar) if u.dur > 0.0 => {
                u.drag = Some(l.frac(x));
                SetCapture(h);
                true
            }
            Some(k) => {
                u.down = Some(k);
                SetCapture(h);
                true
            }
            None => l.in_strip(y),
        }
    }
}

static mut UI: Option<Ui> = None;

#[allow(static_mut_refs)]
fn ui() -> &'static mut Ui {
    unsafe { UI.as_mut().unwrap() }
}

fn key_name(vk: u16, ctrl: bool, repeat: bool) -> Option<&'static str> {
    match (vk, ctrl) {
        (0x25, false) => Some("left"),
        (0x26, false) => Some("up"),
        (0x27, false) => Some("right"),
        (0x28, false) => Some("down"),
        _ if repeat => None,
        (0x20, false) => Some("space"),
        (0x25, true) => Some("p"),
        (0x27, true) => Some("n"),
        (0x4d, true) => Some("m"),
        _ => None,
    }
}

#[test]
fn video_ignores_single_letters_and_held_toggles() {
    for vk in 0x41..=0x5a {
        assert_eq!(key_name(vk, false, false), None);
    }
    assert_eq!(key_name(0x27, true, false), Some("n"));
    assert_eq!(key_name(0x27, true, true), None);
    assert_eq!(key_name(0x20, false, true), None);
    assert_eq!(key_name(0x4d, true, false), Some("m"));
}

extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match m {
            WM_SIZE => {
                ui().resized = true;
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1), // the swap chain paints; no white/black flash from GDI
            WM_LBUTTONDOWN => {
                let (x, y) = mouse_at(l);
                if !press(h, x, y) {
                    out("click");
                }
                LRESULT(0)
            }
            WM_LBUTTONDBLCLK => {
                let (x, y) = mouse_at(l);
                // a control pressed twice is pressed twice (forward 10 s, twice)
                if !press(h, x, y) {
                    out("click");
                    set_full(h, !ui().full);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let (x, y) = mouse_at(l);
                let u = ui();
                if let Some(f) = u.drag.take() {
                    let to = f * u.dur;
                    u.seek_to = Some((to, Instant::now()));
                    out(format!("seek {to:.3}"));
                }
                if let Some(k) = u.down.take()
                    && controls_layout(h).hit(x, y) == Some(k)
                {
                    use controls::Hit;
                    match k {
                        Hit::Play => out("key k"),
                        Hit::Back => out("key j"),
                        Hit::Fwd => out("key l"),
                        Hit::Prev => out("key p"),
                        Hit::Next => out("key n"),
                        Hit::Full => set_full(h, !ui().full),
                        Hit::Bar => {}
                    }
                }
                let _ = ReleaseCapture();
                wake();
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                let u = ui();
                u.drag = None;
                u.down = None;
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                let u = ui();
                u.hover = false;
                u.tracking = false;
                wake();
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let vk = w.0 as u16;
                let repeat = l.0 & (1 << 30) != 0;
                let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
                if [VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN].iter().any(|k| GetKeyState(k.0 as i32) < 0) {
                    return DefWindowProcW(h, m, w, l);
                }
                if vk == VK_F11.0 && !ctrl && !repeat {
                    set_full(h, !ui().full);
                } else if vk == VK_ESCAPE.0 {
                    set_full(h, false);
                } else if let Some(k) = key_name(vk, ctrl, repeat) {
                    out(format!("key {k}"));
                }
                LRESULT(0)
            }
            // a child window: the wheel scrolls the player's page
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL if !ui().parent.0.is_null() && !ui().full => {
                let _ = PostMessageW(Some(ui().parent), m, w, l);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let u = ui();
                u.last_move = Instant::now();
                u.mouse = mouse_at(l);
                u.hover = true;
                if !u.tracking {
                    let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
                    u.tracking = TrackMouseEvent(&mut t).is_ok();
                }
                if u.drag.is_some() {
                    u.drag = Some(controls_layout(h).frac(u.mouse.0));
                }
                if u.cursor_hidden {
                    u.cursor_hidden = false;
                    SetCursor(LoadCursorW(None, IDC_ARROW).ok());
                }
                LRESULT(0)
            }
            WM_SETCURSOR if ui().cursor_hidden && (l.0 & 0xffff) as u32 == HTCLIENT => {
                SetCursor(None);
                LRESULT(1)
            }
            // a hand over the controls
            WM_SETCURSOR if (l.0 & 0xffff) as u32 == HTCLIENT && controls_up(ui()) && {
                let (x, y) = ui().mouse;
                controls_layout(h).hit(x, y).is_some()
            } =>
            {
                SetCursor(LoadCursorW(None, IDC_HAND).ok());
                LRESULT(1)
            }
            WM_DPICHANGED if ui().parent.0.is_null() && !ui().full => {
                let r = &*(l.0 as *const RECT);
                let _ = SetWindowPos(h, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(h, m, w, l),
        }
    }
}

/// A child window: where the player said, shown once it has a frame.
unsafe fn place(h: HWND) {
    unsafe {
        let u = ui();
        if u.parent.0.is_null() || u.full {
            return;
        }
        let vis = u.show && u.has_frame && u.rect.is_some_and(|r| r.right > r.left && r.bottom > r.top);
        match u.rect {
            Some(r) => {
                let flag = if vis { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW };
                let _ = SetWindowPos(h, Some(HWND_TOP), r.left, r.top, (r.right - r.left).max(1), (r.bottom - r.top).max(1), flag | SWP_NOACTIVATE);
            }
            None => {
                let _ = ShowWindow(h, SW_HIDE);
            }
        }
    }
}

/// Into the player's window (a child), or back to its own window.
unsafe fn set_parent(h: HWND, parent: HWND) {
    unsafe {
        set_full(h, false);
        let u = ui();
        u.parent = parent;
        if parent.0.is_null() {
            SetWindowLongPtrW(h, GWL_STYLE, (WS_OVERLAPPEDWINDOW | WS_CLIPSIBLINGS).0 as isize);
            let _ = SetParent(h, None);
            let dpi = GetDpiForWindow(h).max(96) as i32;
            let _ = SetWindowPos(h, None, 0, 0, 960 * dpi / 96, 580 * dpi / 96, SWP_NOMOVE | SWP_NOZORDER | SWP_FRAMECHANGED | SWP_SHOWWINDOW);
            dark_title(h);
        } else {
            SetWindowLongPtrW(h, GWL_STYLE, (WS_CHILD | WS_CLIPSIBLINGS).0 as isize);
            let _ = SetParent(h, Some(parent));
            let _ = SetWindowPos(h, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED | SWP_NOACTIVATE);
            place(h);
        }
    }
}

/// Full screen and back. A child window leaves the player's window for it (owned by
/// the player's window, so it has no taskbar button of its own) and goes back after.
unsafe fn set_full(h: HWND, on: bool) {
    unsafe {
        let u = ui();
        if u.full == on {
            return;
        }
        if on {
            let mon = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(mon, &mut mi);
            if u.parent.0.is_null() {
                let mut rc = RECT::default();
                let _ = GetWindowRect(h, &mut rc);
                u.saved = Some((rc, GetWindowLongW(h, GWL_STYLE)));
                SetWindowLongW(h, GWL_STYLE, (WS_POPUP | WS_VISIBLE).0 as i32);
            } else {
                SetWindowLongPtrW(h, GWL_STYLE, (WS_POPUP | WS_VISIBLE | WS_CLIPSIBLINGS).0 as isize);
                let _ = SetParent(h, None);
                SetWindowLongPtrW(h, GWLP_HWNDPARENT, GetAncestor(u.parent, GA_ROOT).0 as isize);
            }
            u.full = true;
            let r = mi.rcMonitor;
            let _ = SetWindowPos(h, Some(HWND_TOP), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_FRAMECHANGED | SWP_SHOWWINDOW);
            let _ = SetForegroundWindow(h);
            let _ = SetFocus(Some(h));
        } else {
            u.full = false;
            u.cursor_hidden = false;
            if u.parent.0.is_null() {
                if let Some((r, style)) = u.saved.take() {
                    SetWindowLongW(h, GWL_STYLE, style);
                    let _ = SetWindowPos(h, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_FRAMECHANGED | SWP_NOZORDER);
                }
            } else {
                SetWindowLongPtrW(h, GWLP_HWNDPARENT, 0);
                SetWindowLongPtrW(h, GWL_STYLE, (WS_CHILD | WS_CLIPSIBLINGS).0 as isize);
                let _ = SetParent(h, Some(u.parent));
                let _ = SetWindowPos(h, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED | SWP_NOACTIVATE);
                place(h);
                let _ = SetForegroundWindow(GetAncestor(u.parent, GA_ROOT));
            }
        }
        out(format!("full {}", on as u8));
    }
}

/// A dark title bar (no white bar flashing over a black picture).
unsafe fn dark_title(h: HWND) {
    unsafe {
        let on: i32 = 1;
        let _ = DwmSetWindowAttribute(h, DWMWA_USE_IMMERSIVE_DARK_MODE, &on as *const i32 as *const _, 4);
    }
}

fn set_title(hwnd: HWND, t: &str) {
    let w: Vec<u16> = t.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(w.as_ptr()));
    }
}

/// The height the picture is shown at (a 16:9 picture letterboxed in the client area).
fn shown_height(hwnd: HWND) -> u32 {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    let (w, h) = ((rc.right - rc.left).max(1) as f64, (rc.bottom - rc.top).max(1) as f64);
    h.min(w * 9.0 / 16.0) as u32
}

// ---------- decode + show ----------

/// The display's refresh: (period in seconds, time since the last vblank), from DWM.
/// (DWM is asked at most twice a second: asking costs a call into DWM; in between,
/// the phase follows from the clock.)
fn vsync() -> Option<(f64, f64)> {
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    static LAST: Mutex<Option<(Instant, f64, i64, i64)>> = Mutex::new(None);
    unsafe {
        let mut last = LAST.lock().unwrap();
        let (mut f, mut now) = (0i64, 0i64);
        if last.is_none_or(|l| l.0.elapsed() > Duration::from_millis(500)) {
            let mut ti = DWM_TIMING_INFO { cbSize: size_of::<DWM_TIMING_INFO>() as u32, ..Default::default() };
            DwmGetCompositionTimingInfo(HWND::default(), &mut ti).ok()?;
            QueryPerformanceFrequency(&mut f).ok()?;
            if ti.qpcRefreshPeriod == 0 || f == 0 {
                return None;
            }
            *last = Some((Instant::now(), ti.qpcRefreshPeriod as f64 / f as f64, ti.qpcVBlank as i64, f));
        }
        let (_, period, vblank, f) = (*last)?;
        QueryPerformanceCounter(&mut now).ok()?;
        let since = ((now - vblank) as f64 / f as f64).rem_euclid(period);
        Some((period, since))
    }
}

/// Smoothness, measured (tests log it every 10 s): for each frame in step, the gap to
/// the one before, against the gap its timestamps ask for. Twice: when it was handed
/// to the screen (our timing), and when it reached the screen (DXGI's vblank time).
#[derive(Default)]
struct Pace {
    /// presents waiting to be seen on screen: (present count, pts)
    pending: VecDeque<(u32, f64)>,
    /// the last frame seen on screen: (present count, vblank qpc, pts)
    last: Option<(u32, i64, f64)>,
    /// the last frame handed over: (when, pts)
    last_hand: Option<(Instant, f64)>,
    /// (gap ms, asked ms): handed over / on screen
    hand: Vec<(f64, f64)>,
    shown: Vec<(f64, f64)>,
    dropped: u64,
    period: f64,
}

impl Pace {
    fn reset(&mut self) {
        self.pending.clear();
        self.last = None;
        self.last_hand = None;
    }
    unsafe fn presented(&mut self, swap: &IDXGISwapChain1, pts: f64) {
        unsafe {
            let now = Instant::now();
            if let Some((t, lp)) = self.last_hand {
                self.hand.push(((now - t).as_secs_f64() * 1000.0, (pts - lp) * 1000.0));
            }
            self.last_hand = Some((now, pts));
            if let Ok(pc) = swap.GetLastPresentCount() {
                self.pending.push_back((pc, pts));
                while self.pending.len() > 8 {
                    self.pending.pop_front();
                }
            }
            let mut st = DXGI_FRAME_STATISTICS::default();
            if swap.GetFrameStatistics(&mut st).is_err() {
                return;
            }
            let Some(&(pc, pts)) = self.pending.iter().find(|(pc, _)| *pc == st.PresentCount) else { return };
            self.pending.retain(|(p, _)| *p > pc);
            if let Some((lpc, lq, lpts)) = self.last
                && pc == lpc + 1
            {
                let mut f = 0i64;
                let _ = windows::Win32::System::Performance::QueryPerformanceFrequency(&mut f);
                if f > 0 {
                    self.shown.push(((st.SyncQPCTime - lq) as f64 * 1000.0 / f as f64, (pts - lpts) * 1000.0));
                }
            }
            self.last = Some((pc, st.SyncQPCTime, pts));
        }
    }
    fn report(&mut self) -> Option<String> {
        let (h, s) = (Self::stats(&self.hand), Self::stats(&self.shown));
        let r = format!("pacing ({:.0} Hz): handed over {h}; on screen {s}; dropped {}", 1.0 / self.period.max(1e-6), self.dropped);
        let any = !self.hand.is_empty();
        self.hand.clear();
        self.shown.clear();
        self.dropped = 0;
        any.then_some(r)
    }
    /// "n frames, gap p50, jitter (|gap - asked|) p50/p99/max, held (a frame shown at
    /// least a refresh-and-a-half longer than asked)"
    fn stats(g: &[(f64, f64)]) -> String {
        if g.is_empty() {
            return "-".into();
        }
        let q = |v: &[f64], p: f64| v[((v.len() - 1) as f64 * p).round() as usize];
        let mut gap: Vec<f64> = g.iter().map(|x| x.0).collect();
        gap.sort_by(f64::total_cmp);
        let mut jit: Vec<f64> = g.iter().map(|x| (x.0 - x.1).abs()).collect();
        jit.sort_by(f64::total_cmp);
        let held = g.iter().filter(|x| x.0 > x.1 * 1.5).count();
        format!("{} frames, gap p50 {:.1} ms, jitter p50 {:.1} p99 {:.1} max {:.1} ms, held {held}", g.len(), q(&gap, 0.5), q(&jit, 0.5), q(&jit, 0.99), jit[jit.len() - 1])
    }
}

struct Shown {
    tex: ID3D11Texture2D,
    slice: u32,
    pts: f64,
    w: u32,
    h: u32,
    _sample: IMFSample,
}

struct Gpu {
    dev: ID3D11Device,
    ctx: ID3D11DeviceContext,
    vdev: ID3D11VideoDevice,
    vctx: ID3D11VideoContext,
    mgr: IMFDXGIDeviceManager,
    swap: IDXGISwapChain1,
    /// the scaler, for (video size, window size)
    vp: Option<(ID3D11VideoProcessorEnumerator, ID3D11VideoProcessor, [u32; 4])>,
    /// the scaler's views, made once and kept: the back buffer's (until a resize), and
    /// each decoder surface's (texture, slice)
    out_view: Option<ID3D11VideoProcessorOutputView>,
    in_views: Vec<(usize, u32, ID3D11VideoProcessorInputView)>,
    /// the client size (from the last resize) and the rectangles last given the scaler
    client: Option<(u32, u32)>,
    rects: Option<[u32; 4]>,
    /// the controls' painter (made the first time they show; None after it failed)
    paint: Option<controls::Painter>,
    paint_failed: bool,
    /// the picture drawn by a shader (None: this GPU can't; the scaler draws it)
    sh: Option<Shade>,
}

impl Gpu {
    /// Views of the decoder's surfaces go with the decoder (they'd keep them alive).
    fn drop_views(&mut self) {
        self.in_views.clear();
        if let Some(sh) = &mut self.sh {
            sh.views.clear();
        }
    }
}

/// The picture by a shader (src/shaders/nv12.hlsl): the decoder's NV12 surface scaled
/// and converted to RGB in one draw. The video processor did it before; each of its
/// calls costs the CPU several times a draw (it was 40% of this program's CPU).
struct Shade {
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    samp: ID3D11SamplerState,
    /// the picture's share of the padded surface, as last given the shader
    cb: ID3D11Buffer,
    cb_val: [f32; 4],
    /// the back buffer's view (until a resize)
    rtv: Option<ID3D11RenderTargetView>,
    /// each decoder surface's (texture, slice): its luma and chroma views, and its size
    views: Vec<SurfaceViews>,
}

type SurfaceViews = (usize, u32, [Option<ID3D11ShaderResourceView>; 2], (u32, u32));

unsafe fn shade(dev: &ID3D11Device) -> Result<Shade> {
    unsafe {
        let need = (D3D11_FORMAT_SUPPORT_TEXTURE2D.0 | D3D11_FORMAT_SUPPORT_SHADER_SAMPLE.0) as u32;
        if dev.CheckFormatSupport(DXGI_FORMAT_NV12)? & need != need {
            return Err(E_NOTIMPL.into());
        }
        let (mut vs, mut ps, mut samp, mut cb) = (None, None, None, None);
        dev.CreateVertexShader(include_bytes!("../shaders/nv12_vs.cso"), None, Some(&mut vs))?;
        dev.CreatePixelShader(include_bytes!("../shaders/nv12_ps.cso"), None, Some(&mut ps))?;
        let sd = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            MaxLOD: f32::MAX,
            ..Default::default()
        };
        dev.CreateSamplerState(&sd, Some(&mut samp))?;
        let bd = D3D11_BUFFER_DESC { ByteWidth: 16, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, ..Default::default() };
        dev.CreateBuffer(&bd, None, Some(&mut cb))?;
        let e = || Error::from(E_FAIL);
        Ok(Shade { vs: vs.ok_or_else(e)?, ps: ps.ok_or_else(e)?, samp: samp.ok_or_else(e)?, cb: cb.ok_or_else(e)?, cb_val: [0.0; 4], rtv: None, views: Vec::new() })
    }
}

/// The picture into the back buffer by the shader, letterboxed in black.
unsafe fn draw_shaded(g: &mut Gpu, f: &Shown, cw: u32, ch: u32) -> Result<()> {
    unsafe {
        let (dev, ctx) = (&g.dev, &g.ctx);
        let Some(sh) = &mut g.sh else { return Err(E_FAIL.into()) };
        let key = (f.tex.as_raw() as usize, f.slice);
        let i = match sh.views.iter().position(|v| (v.0, v.1) == key) {
            Some(i) => i,
            None => {
                let mut d = D3D11_TEXTURE2D_DESC::default();
                f.tex.GetDesc(&mut d);
                if d.BindFlags & D3D11_BIND_SHADER_RESOURCE.0 as u32 == 0 {
                    return Err(E_NOTIMPL.into()); // the decoder didn't take the bind flag
                }
                let view = |fmt| -> Result<Option<ID3D11ShaderResourceView>> {
                    let mut desc = D3D11_SHADER_RESOURCE_VIEW_DESC { Format: fmt, ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2DARRAY, ..Default::default() };
                    desc.Anonymous.Texture2DArray = D3D11_TEX2D_ARRAY_SRV { MostDetailedMip: 0, MipLevels: 1, FirstArraySlice: f.slice, ArraySize: 1 };
                    let mut v = None;
                    dev.CreateShaderResourceView(&f.tex, Some(&desc), Some(&mut v))?;
                    Ok(v)
                };
                let views = [view(DXGI_FORMAT_R8_UNORM)?, view(DXGI_FORMAT_R8G8_UNORM)?];
                if sh.views.len() >= 64 {
                    sh.views.clear();
                }
                sh.views.push((key.0, key.1, views, (d.Width, d.Height)));
                sh.views.len() - 1
            }
        };
        let (tw, th) = sh.views[i].3;
        let val = [f.w as f32 / tw.max(1) as f32, f.h as f32 / th.max(1) as f32, 0.0, 0.0];
        if val != sh.cb_val {
            sh.cb_val = val;
            ctx.UpdateSubresource(&sh.cb, 0, None, val.as_ptr() as *const _, 0, 0);
        }
        if sh.rtv.is_none() {
            let back: ID3D11Texture2D = g.swap.GetBuffer(0)?;
            dev.CreateRenderTargetView(&back, None, Some(&mut sh.rtv))?;
        }
        let s = (cw as f32 / f.w.max(1) as f32).min(ch as f32 / f.h.max(1) as f32);
        let (w, h) = ((f.w as f32 * s).round(), (f.h as f32 * s).round());
        let vp = D3D11_VIEWPORT { TopLeftX: ((cw as f32 - w) / 2.0).floor(), TopLeftY: ((ch as f32 - h) / 2.0).floor(), Width: w, Height: h, MinDepth: 0.0, MaxDepth: 1.0 };
        ctx.ClearRenderTargetView(sh.rtv.as_ref().unwrap(), &[0.0, 0.0, 0.0, 1.0]);
        ctx.OMSetRenderTargets(Some(std::slice::from_ref(&sh.rtv)), None::<&ID3D11DepthStencilView>);
        ctx.OMSetBlendState(None::<&ID3D11BlendState>, None, 0xffff_ffff);
        ctx.OMSetDepthStencilState(None::<&ID3D11DepthStencilState>, 0);
        ctx.RSSetState(None::<&ID3D11RasterizerState>);
        ctx.RSSetViewports(Some(&[vp]));
        ctx.IASetInputLayout(None::<&ID3D11InputLayout>);
        ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        ctx.VSSetShader(&sh.vs, None);
        ctx.VSSetConstantBuffers(0, Some(&[Some(sh.cb.clone())]));
        ctx.PSSetShader(&sh.ps, None);
        ctx.PSSetShaderResources(0, Some(&sh.views[i].2));
        ctx.PSSetSamplers(0, Some(&[Some(sh.samp.clone())]));
        ctx.Draw(3, 0);
        ctx.PSSetShaderResources(0, Some(&[None, None]));
        Ok(())
    }
}

unsafe fn gpu(hwnd: HWND) -> Result<Gpu> {
    unsafe {
        let mut dev: Option<ID3D11Device> = None;
        let mut ctx: Option<ID3D11DeviceContext> = None;
        D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS, Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]), D3D11_SDK_VERSION, Some(&mut dev), None, Some(&mut ctx))?;
        let (dev, ctx) = (dev.unwrap(), ctx.unwrap());
        let _ = dev.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
        let mut token = 0u32;
        let mut mgr: Option<IMFDXGIDeviceManager> = None;
        MFCreateDXGIDeviceManager(&mut token, &mut mgr)?;
        let mgr = mgr.unwrap();
        mgr.ResetDevice(&dev, token)?;
        let factory: IDXGIFactory2 = dev.cast::<IDXGIDevice>()?.GetAdapter()?.GetParent()?;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            Scaling: DXGI_SCALING_STRETCH,
            ..Default::default()
        };
        let swap = factory.CreateSwapChainForHwnd(&dev, hwnd, &desc, None, None)?;
        let _ = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);
        let sh = shade(&dev).inspect_err(|e| vlog(&format!("shader: {e} (the scaler draws)"))).ok();
        Ok(Gpu { vdev: dev.cast()?, vctx: ctx.cast()?, dev, ctx, mgr, swap, vp: None, out_view: None, in_views: Vec::new(), client: None, rects: None, paint: None, paint_failed: false, sh })
    }
}

/// Black, everywhere (before the first frame, and when there's nothing to show).
unsafe fn clear(g: &Gpu) {
    unsafe {
        let Ok(back) = g.swap.GetBuffer::<ID3D11Texture2D>(0) else { return };
        let mut rtv = None;
        if g.dev.CreateRenderTargetView(&back, None, Some(&mut rtv)).is_ok()
            && let Some(rtv) = rtv
        {
            g.ctx.ClearRenderTargetView(&rtv, &[0.0, 0.0, 0.0, 1.0]);
            let _ = g.swap.Present(0, DXGI_PRESENT(0));
        }
    }
}

/// Windows' H.264 decoder, decoding on the GPU.
unsafe fn decoder(g: &Gpu, init: &fmp4::Init) -> Result<IMFTransform> {
    unsafe {
        let dec: IMFTransform = CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)?;
        // one worker thread: the GPU decodes; more threads only hand work around (CPU)
        if let Ok(api) = dec.cast::<ICodecAPI>() {
            let one = windows::Win32::System::Variant::VARIANT::from(1u32);
            let _ = api.SetValue(&CODECAPI_AVDecNumWorkerThreads, &one);
        }
        dec.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, g.mgr.as_raw() as usize)?;
        // the shader reads the decoder's surfaces: they're made readable by shaders too
        if g.sh.is_some()
            && let Ok(a) = dec.GetOutputStreamAttributes(0)
        {
            let _ = a.SetUINT32(&MF_SA_D3D11_BINDFLAGS, (D3D11_BIND_DECODER.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32);
        }
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, ((init.width as u64) << 32) | init.height as u64)?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        dec.SetInputType(0, &t, 0)?;
        nv12_out(&dec)?;
        dec.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        dec.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        Ok(dec)
    }
}

unsafe fn nv12_out(dec: &IMFTransform) -> Result<()> {
    unsafe {
        for i in 0.. {
            let t = dec.GetOutputAvailableType(0, i)?;
            if t.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12 {
                return dec.SetOutputType(0, &t, 0);
            }
        }
        Err(E_FAIL.into())
    }
}

/// A decoded frame, if one is ready.
unsafe fn take_frame(dec: &IMFTransform, w: u32, h: u32) -> Result<Option<Shown>> {
    unsafe {
        loop {
            let mut ob = MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: ManuallyDrop::new(None), dwStatus: 0, pEvents: ManuallyDrop::new(None) };
            let mut status = 0u32;
            let r = dec.ProcessOutput(0, std::slice::from_mut(&mut ob), &mut status);
            let sample = ManuallyDrop::take(&mut ob.pSample);
            drop(ManuallyDrop::take(&mut ob.pEvents));
            match r {
                Ok(()) => {
                    let Some(s) = sample else { continue };
                    let pts = s.GetSampleTime()? as f64 / 1e7;
                    let dx: IMFDXGIBuffer = s.GetBufferByIndex(0)?.cast()?;
                    let mut tex: Option<ID3D11Texture2D> = None;
                    dx.GetResource(&ID3D11Texture2D::IID, &mut tex as *mut _ as *mut *mut core::ffi::c_void)?;
                    let slice = dx.GetSubresourceIndex()?;
                    return Ok(tex.map(|tex| Shown { tex, slice, pts, w, h, _sample: s }));
                }
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => nv12_out(dec)?,
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                Err(e) => return Err(e),
            }
        }
    }
}

unsafe fn feed(dec: &IMFTransform, f: &fmp4::Frame) -> Result<()> {
    unsafe {
        let mb = MFCreateMemoryBuffer(f.data.len() as u32)?;
        let mut p = std::ptr::null_mut();
        mb.Lock(&mut p, None, None)?;
        std::ptr::copy_nonoverlapping(f.data.as_ptr(), p, f.data.len());
        mb.Unlock()?;
        mb.SetCurrentLength(f.data.len() as u32)?;
        let s = MFCreateSample()?;
        s.AddBuffer(&mb)?;
        s.SetSampleTime((f.pts * 1e7) as i64)?;
        s.SetSampleDuration((f.dur * 1e7) as i64)?;
        dec.ProcessInput(0, &s, 0)
    }
}

/// The picture into the back buffer by the D3D11 video processor (GPUs the shader
/// can't read the decoder's surfaces on), letterboxed in black.
unsafe fn draw_scaled(g: &mut Gpu, f: &Shown, cw: u32, ch: u32) -> Result<()> {
    unsafe {
        let (vw, vh) = (f.w, f.h);
        // made once per video size (making one can take tens of ms): a resize only moves
        // the rectangles below, so resizing doesn't hold frames up
        let key = [vw, vh, 0, 0];
        if g.vp.as_ref().is_none_or(|v| v.2 != key) {
            let cd = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputWidth: vw,
                InputHeight: vh,
                OutputWidth: 1920,
                OutputHeight: 1080,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
                ..Default::default()
            };
            let en = g.vdev.CreateVideoProcessorEnumerator(&cd)?;
            let p = g.vdev.CreateVideoProcessor(&en, 0)?;
            let black = D3D11_VIDEO_COLOR { Anonymous: D3D11_VIDEO_COLOR_0 { RGBA: D3D11_VIDEO_COLOR_RGBA { R: 0.0, G: 0.0, B: 0.0, A: 1.0 } } };
            g.vctx.VideoProcessorSetOutputBackgroundColor(&p, false, &black);
            g.vctx.VideoProcessorSetStreamFrameFormat(&p, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            // YouTube's H.264 is BT.709 in studio range (black = 16): stretch it to full
            // range RGB, or black shows as dark grey next to the black letterbox
            match g.vctx.cast::<ID3D11VideoContext1>() {
                Ok(v1) => {
                    v1.VideoProcessorSetStreamColorSpace1(&p, 0, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
                    v1.VideoProcessorSetOutputColorSpace1(&p, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
                }
                Err(_) => {
                    // bit 2: BT.709; bits 4-5: nominal range 16-235. Output: full range.
                    g.vctx.VideoProcessorSetStreamColorSpace(&p, 0, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: (1 << 2) | (1 << 4) });
                    g.vctx.VideoProcessorSetOutputColorSpace(&p, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 });
                }
            }
            g.vp = Some((en, p, key));
            g.out_view = None; // views belong to an enumerator
            g.rects = None;
            g.drop_views();
        }
        let (en, p) = g.vp.as_ref().map(|v| (v.0.clone(), v.1.clone())).unwrap();
        let (en, p) = (&en, &p);
        // letterboxed in black: the picture's rectangle in the window, and the window (set
        // only when they change: setting them makes the driver check everything again)
        if g.rects != Some([vw, vh, cw, ch]) {
            g.rects = Some([vw, vh, cw, ch]);
            let s = (cw as f32 / vw as f32).min(ch as f32 / vh as f32);
            let (w, h) = (vw as f32 * s, vh as f32 * s);
            let dst = RECT { left: ((cw as f32 - w) / 2.0) as i32, top: ((ch as f32 - h) / 2.0) as i32, right: ((cw as f32 + w) / 2.0) as i32, bottom: ((ch as f32 + h) / 2.0) as i32 };
            g.vctx.VideoProcessorSetStreamDestRect(p, 0, true, Some(&dst));
            g.vctx.VideoProcessorSetOutputTargetRect(p, true, Some(&RECT { left: 0, top: 0, right: cw as i32, bottom: ch as i32 }));
        }
        if g.out_view.is_none() {
            let back: ID3D11Texture2D = g.swap.GetBuffer(0)?;
            let od = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC { ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D, ..Default::default() };
            g.vdev.CreateVideoProcessorOutputView(&back, en, &od, Some(&mut g.out_view))?;
        }
        let key = (f.tex.as_raw() as usize, f.slice);
        let iv = match g.in_views.iter().find(|v| (v.0, v.1) == key) {
            Some(v) => v.2.clone(),
            None => {
                let mut idesc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC { FourCC: 0, ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D, ..Default::default() };
                idesc.Anonymous.Texture2D = D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: f.slice };
                let mut iv = None;
                g.vdev.CreateVideoProcessorInputView(&f.tex, en, &idesc, Some(&mut iv))?;
                let iv = iv.ok_or(Error::from(E_FAIL))?;
                if g.in_views.len() >= 64 {
                    g.drop_views();
                }
                g.in_views.push((key.0, key.1, iv.clone()));
                iv
            }
        };
        let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM { Enable: true.into(), pInputSurface: ManuallyDrop::new(Some(iv)), ..Default::default() }];
        let r = g.vctx.VideoProcessorBlt(p, g.out_view.as_ref().unwrap(), 0, &streams);
        ManuallyDrop::drop(&mut streams[0].pInputSurface);
        r
    }
}

/// Scale + convert the frame into the window (letterboxed in black) and show it.
unsafe fn present(g: &mut Gpu, hwnd: HWND, f: &Shown, ov: Option<&controls::Draw>) -> Result<()> {
    unsafe {
        if g.client.is_none() {
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            g.client = Some(((rc.right - rc.left).max(1) as u32, (rc.bottom - rc.top).max(1) as u32));
        }
        let (cw, ch) = g.client.unwrap_or((1, 1));
        let shaded = g.sh.is_some()
            && match draw_shaded(g, f, cw, ch) {
                Ok(()) => true,
                Err(e) => {
                    vlog(&format!("shader: {e} (the scaler draws from now on)"));
                    g.sh = None;
                    false
                }
            };
        if !shaded {
            draw_scaled(g, f, cw, ch)?;
        }
        // the controls, over the picture
        if let Some(d) = ov {
            if g.paint.is_none() && !g.paint_failed {
                match controls::Painter::new(&g.dev) {
                    Ok(p) => g.paint = Some(p),
                    Err(e) => {
                        g.paint_failed = true;
                        vlog(&format!("controls: {e}"));
                    }
                }
            }
            if let Some(p) = &mut g.paint
                && let Err(e) = p.draw(&g.swap, &controls_layout(hwnd), d)
            {
                vlog(&format!("controls: {e}"));
                p.drop_target();
            }
        }
        let _ = g.swap.Present(1, DXGI_PRESENT(0));
        Ok(())
    }
}

/// One stream being decoded: what the fetch thread sends for `sgen`, through its own
/// decoder, on its own timeline (`map`: the music video's, from the song's clock).
struct Pipe {
    sgen: u64,
    url: String,
    /// which picture: the music video (true) or the song's own
    mv: bool,
    /// the song's own picture: `None`; the music video: song -> video seconds
    map: Option<align::Map>,
    hdr: Option<Header>,
    dec: Option<IMFTransform>,
    queued: VecDeque<fmp4::Frame>,
    ready: VecDeque<Shown>,
    /// after a seek: frames before this aren't shown
    target: Option<f64>,
    /// a seek is wanted (once the header is in)
    need_seek: bool,
    /// the music video's header, fetched while it's being lined up: no frames yet
    hold: bool,
    /// a change of stream: start at this video second (where the old stream's frames end)
    from_time: Option<f64>,
    /// since when it plays in step (after a seek, few frames in hand is normal for a while)
    in_step_at: Option<Instant>,
    /// the newest frame the fetcher sent
    last_in: f64,
    /// skipped ahead: drop frames until a keyframe
    need_key: bool,
    /// after a seek, the first frame decoded (the fragment's keyframe) shows at once,
    /// before the ones on the way to the target are skipped: the seek is seen to land
    preview: bool,
    shown_any: bool,
    /// frames in the decoder (fed, not out yet): it decodes on its own threads and says
    /// nothing when one is out, so while none is in hand the window looks again soon
    /// (just after a feed: a frame comes out within ms, or waits for more input)
    in_dec: u32,
    fed_at: Option<Instant>,
    /// frames that change nothing on screen (their times, ms): a still picture - most
    /// songs' own video is the album cover, 25 times a second - is shown once, not again
    /// for each copy (each showing costs ~0.4 ms of CPU in Windows and the driver)
    same: VecDeque<i64>,
    /// decoding a batch (see READY)
    refill: bool,
}

/// A frame this small that isn't a keyframe changes nothing (every block skipped). A
/// still picture's copies are under 64 bytes at 720p; a frame that changes anything,
/// over 500.
const SAME_BYTES: usize = 128;

fn ms(t: f64) -> i64 {
    (t * 1000.0).round() as i64
}

impl Pipe {
    fn time(&self, song: f64) -> f64 {
        self.map.as_ref().map_or(song, |m| align::video_time(m, song))
    }
    /// Decode a little ahead.
    unsafe fn decode(&mut self, err: &mut String) {
        unsafe {
            let (Some(d), Some(h)) = (&self.dec, &self.hdr) else { return };
            let (w, hh) = (h.0.width as u32, h.0.height as u32);
            // after skipping: nothing decodes before a keyframe
            while self.need_key && self.queued.front().is_some_and(|f| !f.key) {
                self.queued.pop_front();
            }
            if self.queued.front().is_some_and(|f| f.key) {
                self.need_key = false;
            }
            if self.ready.len() < READY_LOW {
                self.refill = true;
            }
            if !self.refill {
                return;
            }
            while self.ready.len() < READY {
                match take_frame(d, w, hh) {
                    Ok(Some(f)) => {
                        self.in_dec = self.in_dec.saturating_sub(1);
                        if self.target.is_some_and(|t| f.pts + 0.02 < t) {
                            if self.preview {
                                self.preview = false;
                                self.ready.push_back(f);
                            }
                            continue; // decoded on the way to the seek target: not shown
                        }
                        self.ready.push_back(f);
                        continue;
                    }
                    Ok(None) => {}
                    Err(e) => {
                        *err = format!("out {e}");
                        break;
                    }
                }
                let Some(f) = self.queued.pop_front() else { break };
                // a still stretch: every frame up to the next keyframe is a copy of the
                // picture on screen. Not decoded: decoding starts again at the keyframe
                // (most songs' own video is the album cover: one decode every few seconds
                // instead of 25 a second)
                if !f.key
                    && f.data.len() < SAME_BYTES
                    && self.shown_any
                    && self.target.is_none()
                    && let Some(k) = self.queued.iter().position(|x| x.key)
                    && self.queued.iter().take(k).all(|x| x.data.len() < SAME_BYTES)
                {
                    self.queued.drain(..k);
                    continue;
                }
                if let Err(e) = feed(d, &f) {
                    *err = format!("in {e}");
                    self.queued.push_front(f);
                    break;
                }
                self.in_dec += 1;
                self.fed_at = Some(Instant::now());
                if !f.key && f.data.len() < SAME_BYTES {
                    self.same.push_back(ms(f.pts));
                    if self.same.len() > 512 {
                        self.same.pop_front();
                    }
                }
            }
            self.batch_done();
        }
    }
    fn can_decode(&self) -> bool {
        self.dec.is_some() && (self.refill || self.ready.len() < READY_LOW) && self.ready.len() < READY && !self.queued.is_empty()
    }
    /// After a decode: the batch is done when full, or when nothing more is coming.
    fn batch_done(&mut self) {
        if self.ready.len() >= READY || (self.queued.is_empty() && self.in_dec == 0) {
            self.refill = false;
        }
    }
    /// Frames that change nothing (see `same`) are never woken up for.
    fn changes(&self, f: &Shown) -> bool {
        !self.same.contains(&ms(f.pts))
    }
}

/// The song being shown.
struct Cur {
    item: Item,
    /// since when we're waiting for the music video to be lined up
    waiting: Option<Instant>,
    /// told the player `ready` / `none`
    told: bool,
    /// the picture `ready` was told for
    ready_for: String,
    since: Instant,
}

#[allow(clippy::too_many_arguments)]
unsafe fn run(parent: isize, in_rx: Receiver<Option<In>>, got_rx: Receiver<Got>, got_tx: Sender<Got>, want: Arc<(Mutex<Want>, Condvar)>, store: Shared) -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        MFStartup(MF_VERSION, MFSTARTUP_LITE)?;
        let inst = GetModuleHandleW(None)?;
        let icon = LoadIconW(Some(inst.into()), PCWSTR(1 as _)).unwrap_or_default();
        let wc = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: inst.into(),
            lpszClassName: w!("SiegeMusicVideo"),
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hIcon: icon,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let parent = HWND(parent as *mut _);
        UI = Some(Ui {
            parent,
            rect: None,
            show: true,
            has_frame: false,
            full: false,
            saved: None,
            resized: true,
            last_move: Instant::now(),
            cursor_hidden: false,
            hover: false,
            tracking: false,
            mouse: (0.0, 0.0),
            drag: None,
            down: None,
            dur: 0.0,
            playing: false,
            seek_to: None,
        });
        let hwnd = if parent.0.is_null() {
            // (tests keep it off-screen, like the player's own test window)
            let off = std::env::var_os("SIEGE_MUSIC_VIDEO_LOG").is_some() && std::env::var_os("SIEGE_MUSIC_ONSCREEN").is_none();
            let (x, y) = if off { (-4000, -4000) } else { (CW_USEDEFAULT, CW_USEDEFAULT) };
            let dpi = GetDpiForSystem().max(96) as i32;
            let h = CreateWindowExW(WINDOW_EX_STYLE(0), w!("SiegeMusicVideo"), w!("Siege Music"), WS_OVERLAPPEDWINDOW, x, y, 960 * dpi / 96, 580 * dpi / 96, None, None, Some(inst.into()), None)?;
            dark_title(h);
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
            h
        } else {
            CreateWindowExW(WINDOW_EX_STYLE(0), w!("SiegeMusicVideo"), w!("Siege Music"), WS_CHILD | WS_CLIPSIBLINGS, 0, 0, 16, 9, Some(parent), None, Some(inst.into()), None)?
        };
        HWND_MAIN = hwnd;
        // the first stream is picked by the window's real size (a child's comes with `rect`)
        if shown_height(hwnd) >= 64 {
            NEED_H.store(shown_height(hwnd), Ordering::Relaxed);
        }
        let mut g = gpu(hwnd)?;
        clear(&g);
        // precise wake-ups for frame timing (the default timer ticks every ~15 ms)
        let timer = CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0).ok();

        let mut sgen = 0u64;
        let mut seek_gen = 0u64;
        let mut cur: Option<Cur> = None;
        // the stream being fetched and decoded, and the one it replaces (it keeps playing
        // until the new one has a frame: a quality change or a switch of picture is seamless)
        let mut pipe: Option<Pipe> = None;
        let mut old: Option<Pipe> = None;
        let mut last: Option<Shown> = None;
        // the song's clock: pos at `at`, advancing while playing
        let (mut pos, mut at, mut playing) = (0.0f64, Instant::now(), false);
        // a small correction from the player is spread over ~2 s (at most 1% faster or
        // slower: unseen), not jumped: a jump of a few ms moves frames that sit near a
        // refresh boundary to the next refresh, and the picture stutters
        let mut rate = 1.0f64;
        let clock = |pos: f64, at: Instant, playing: bool, rate: f64| if playing { pos + at.elapsed().as_secs_f64() * rate } else { pos };
        // where the picture's clock should be (to see jumps: a seek, a new map)
        let mut expect: Option<(f64, Instant, bool)> = None;
        let mut seek_at: Option<Instant> = None;
        let mut seek_step_at: Option<Instant> = None;
        let mut pace = Pace::default();
        let mut abr_at = Instant::now();
        // how long a seek takes to its first frame here (a running estimate)
        let mut seek_lat = 0.5f64;
        let mut seek_t0: Option<Instant> = None;
        let mut headers_for: HashSet<String> = HashSet::new();
        let mut paced = Instant::now();
        let shown_flag = Arc::new(AtomicBool::new(false));
        let mut msg = MSG::default();
        let (mut shown, mut logged) = (0u64, Instant::now());
        let mut last_err = String::new();
        let mut resize_at: Option<Instant> = None;
        // the controls as last drawn (None: not shown), and when the last frame showed
        let mut drawn = None;
        let mut last_at = Instant::now();
        // when to hand back setup memory (a picture, a change of stream or size settled)
        let mut trim_at: Option<Instant> = None;

        // start fetching `url` for the current song (a new pipe; the old one keeps playing)
        let start = |pipe: &mut Option<Pipe>, old: &mut Option<Pipe>, sgen: &mut u64, url: &str, mv: bool, map: Option<align::Map>, keep_old: bool| {
            *sgen += 1;
            let prev = pipe.take();
            if keep_old {
                if let Some(p) = prev
                    && p.shown_any
                {
                    *old = Some(p);
                }
            } else {
                *old = None;
            }
            *pipe = Some(Pipe { sgen: *sgen, url: url.to_string(), mv, map, hdr: None, dec: None, queued: VecDeque::new(), ready: VecDeque::new(), target: None, need_seek: true, hold: false, from_time: None, in_step_at: None, last_in: 0.0, need_key: false, preview: false, shown_any: false, in_dec: 0, fed_at: None, same: VecDeque::new(), refill: true });
            let (m, cv) = &*want;
            let mut w = m.lock().unwrap();
            *w = Want { sgen: *sgen, url: url.to_string(), seek: 0, from: NONE, at: 0 };
            cv.notify_all();
        };
        // the picture to show for the current song now: (music video?, map)
        let choose = |cur: &Cur, store: &Shared| -> Option<(bool, Option<align::Map>)> {
            if cur.item.alignable() {
                match store.lock().unwrap().aligned.get(&cur.item.id) {
                    Some(Aligned::Map(m)) => return Some((true, Some(m.clone()))),
                    Some(_) => {}
                    None if cur.waiting.is_some_and(|w| w.elapsed() < ALIGN_WAIT) => return None, // still lining up
                    None => {}
                }
            } else if cur.item.mv.is_some() && cur.item.own.streams.is_empty() {
                return Some((true, None));
            }
            Some((false, None))
        };

        // wake-ups, by cause (tests log them): the timer, a message, none (busy), other
        let mut wakes = [0u64; 4];
        'outer: loop {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).into() {
                if msg.message == WM_QUIT {
                    break 'outer;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let mut rechoose = false;
            // from the player
            while let Ok(m) = in_rx.try_recv() {
                match m {
                    None => break 'outer,
                    Some(In::Video(item)) => {
                        if cur.as_ref().is_some_and(|c| c.item == item) {
                            continue; // the same song again
                        }
                        vlog(&format!("video {} ({}): music video {:?}", item.id, item.title, item.mv.as_ref().map(|m| &m.id)));
                        if ui().parent.0.is_null() {
                            set_title(hwnd, &item.title);
                        }
                        shown_flag.store(false, Ordering::Relaxed);
                        if item.alignable() {
                            let mut s = store.lock().unwrap();
                            if !s.aligned.contains_key(&item.id)
                                && let Some(a) = remembered(&item)
                            {
                                s.aligned.insert(item.id.clone(), a);
                            }
                            if !s.aligned.contains_key(&item.id) && s.aligning.insert(item.id.clone()) {
                                let (st, tx, it, sf) = (store.clone(), got_tx.clone(), item.clone(), shown_flag.clone());
                                let from = clock(pos, at, playing, rate);
                                std::thread::spawn(move || align_job(st, tx, it, from, false, sf));
                            }
                        }
                        // a new song: nothing of the last one keeps playing (its last frame
                        // stays a moment while the music video is lined up; with nothing on
                        // screen, the song's own picture shows meanwhile)
                        old = None;
                        if let Some(p) = pipe.take() {
                            drop(p);
                        }
                        let waiting = last.is_some().then(Instant::now);
                        cur = Some(Cur { item, waiting, told: false, ready_for: String::new(), since: Instant::now() });
                        rechoose = true;
                    }
                    Some(In::Next(item)) => {
                        vlog(&format!("next {} ({})", item.id, item.title));
                        let mut s = store.lock().unwrap();
                        if item.alignable() && !s.aligned.contains_key(&item.id) {
                            if let Some(a) = remembered(&item) {
                                s.aligned.insert(item.id.clone(), a);
                            } else if s.aligning.insert(item.id.clone()) {
                                let (st, tx, it) = (store.clone(), got_tx.clone(), item.clone());
                                std::thread::spawn(move || align_job(st, tx, it, 0.0, true, Arc::new(AtomicBool::new(true))));
                                continue;
                            } else {
                                continue; // already being lined up (and fetched after)
                            }
                        }
                        drop(s);
                        let st = store.clone();
                        std::thread::spawn(move || prefetch_first(&st, &item));
                    }
                    Some(In::Clock { pos: p, playing: pl, dur: d }) => {
                        if d > 0.0 {
                            ui().dur = d;
                        }
                        ui().playing = pl;
                        if ui().seek_to.is_some_and(|(t, at)| (t - p).abs() < 1.0 || at.elapsed() > Duration::from_millis(1500)) {
                            ui().seek_to = None;
                        }
                        let now = clock(pos, at, playing, rate);
                        let err = p - now;
                        if pl && playing && err.abs() < 0.15 {
                            (pos, at) = (now, Instant::now());
                            rate = 1.0 + (err / 2.0).clamp(-0.01, 0.01);
                        } else {
                            (pos, at, playing, rate) = (p, Instant::now(), pl, 1.0);
                        }
                    }
                    Some(In::Parent(p)) => set_parent(hwnd, HWND(p as *mut _)),
                    Some(In::Rect(x, y, w, h)) => {
                        ui().rect = Some(RECT { left: x, top: y, right: x + w, bottom: y + h });
                        place(hwnd);
                    }
                    Some(In::Show(s)) => {
                        ui().show = s;
                        place(hwnd);
                        if s {
                            expect = None;
                            if let Some(p) = &mut pipe {
                                p.need_seek = true; // what was decoded while hidden is stale
                            }
                        }
                    }
                    Some(In::Full(f)) => set_full(hwnd, f),
                    Some(In::Clear) => {
                        if ui().parent.0.is_null() {
                            set_title(hwnd, "Siege Music");
                        }
                        cur = None;
                        pipe = None;
                        old = None;
                        last = None;
                        let (m, cv) = &*want;
                        *m.lock().unwrap() = Want { sgen: { sgen += 1; sgen }, ..Default::default() };
                        cv.notify_all();
                        ui().has_frame = false;
                        place(hwnd);
                        g.drop_views();
                        clear(&g);
                    }
                }
            }
            // from the network
            while let Ok(m) = got_rx.try_recv() {
                match m {
                    Got::Header { sgen: g2, hdr } => {
                        // the picture's other heights: their headers (a few KB each) give
                        // their bitrates and make a change of stream instant
                        if let (Some(p), Some(c)) = (pipe.as_ref().filter(|p| p.sgen == g2), &cur) {
                            let pic = if p.mv { c.item.mv.as_ref() } else { Some(&c.item.own) };
                            if let Some(pic) = pic
                                && headers_for.insert(pic.id.clone())
                            {
                                let urls: Vec<String> = pic.streams.iter().map(|s| s.2.clone()).collect();
                                let st = store.clone();
                                std::thread::spawn(move || {
                                    for u in urls {
                                        let _ = get_header(&st, &u);
                                    }
                                });
                            }
                        }
                        if let Some(p) = pipe.as_mut().filter(|p| p.sgen == g2) {
                            p.dec = decoder(&g, &hdr.0).ok();
                            // views of an older decoder's surfaces would keep them alive
                            g.drop_views();
                            if p.dec.is_none() {
                                last_err = "decoder".into();
                                if let Some(c) = &mut cur {
                                    out("none can't play this video on this PC");
                                    c.told = true;
                                }
                            }
                            p.hdr = Some(hdr);
                            p.need_seek = true;
                        }
                    }
                    Got::Frames { sgen: g2, seek: s, frames } => {
                        if let Some(p) = pipe.as_mut().filter(|p| p.sgen == g2 && s == seek_gen) {
                            p.last_in = frames.iter().map(|f| f.pts).fold(p.last_in, f64::max);
                            p.queued.extend(frames);
                        } else {
                            vlog(&format!("frames dropped: sgen {g2} seek {s} (now {seek_gen})"));
                        }
                    }
                    Got::Failed { sgen: g2, why } => {
                        if pipe.as_ref().is_some_and(|p| p.sgen == g2) {
                            vlog(&format!("stream failed: {why}"));
                            // the music video failed: the song's own picture
                            let fall = pipe.as_ref().is_some_and(|p| p.mv) && cur.as_ref().is_some_and(|c| !c.item.own.streams.is_empty());
                            if fall && let Some(c) = &cur {
                                store.lock().unwrap().aligned.insert(c.item.id.clone(), Aligned::No);
                                rechoose = true;
                            } else if let Some(c) = &mut cur {
                                if !c.told {
                                    out(format!("none {why}"));
                                    c.told = true;
                                }
                                pipe = None;
                                last = None;
                                ui().has_frame = false;
                                place(hwnd);
                                clear(&g);
                                if ui().parent.0.is_null() {
                                    set_title(hwnd, &format!("{} - no video", c.item.title));
                                }
                            }
                        }
                    }
                    Got::Aligned { id } => {
                        if cur.as_ref().is_some_and(|c| c.item.id == id) {
                            rechoose = true;
                        }
                    }
                }
            }
            if let Some(c) = &mut cur
                && c.waiting.is_some_and(|w| w.elapsed() >= ALIGN_WAIT)
            {
                c.waiting = None;
                rechoose = true;
            }
            // which picture, on which map; start its stream when it changed
            if rechoose && let Some(c) = &mut cur {
                match choose(c, &store) {
                    None => {
                        // lining up: fetch the music video's header meanwhile
                        if pipe.is_none()
                            && let Some(mv) = &c.item.mv
                        {
                            let url = mv.streams[pick_now(&store, &mv.streams)].2.clone();
                            start(&mut pipe, &mut old, &mut sgen, &url, true, None, false);
                            if let Some(p) = &mut pipe {
                                p.hold = true; // no frames before the map is known
                            }
                        }
                    }
                    Some((mv, map)) => {
                        c.waiting = None;
                        let pic = if mv { c.item.mv.as_ref().unwrap() } else { &c.item.own };
                        if pic.streams.is_empty() {
                            if !c.told {
                                out("none no video");
                                c.told = true;
                            }
                        } else {
                            let url = pic.streams[pick_now(&store, &pic.streams)].2.clone();
                            match &mut pipe {
                                // the header is already coming: just the map changed
                                Some(p) if p.url == url => {
                                    p.hold = false;
                                    if p.map != map || !p.shown_any {
                                        p.map = map;
                                        p.need_seek = true;
                                    }
                                }
                                _ => start(&mut pipe, &mut old, &mut sgen, &url, mv, map, true),
                            }
                        }
                    }
                }
            }
            let minimized = IsIconic(hwnd).as_bool();
            let idle = minimized || (!ui().parent.0.is_null() && !ui().show && !ui().full);
            let song = clock(pos, at, playing, rate);
            // the size it's shown at: a bigger (or much smaller) stream, once resizing settles
            if ui().resized {
                ui().resized = false;
                let rt = Instant::now();
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                g.out_view = None; // it holds the back buffer, which a resize replaces
                if let Some(sh) = &mut g.sh {
                    sh.rtv = None;
                }
                g.client = None;
                if let Some(p) = &mut g.paint {
                    p.drop_target();
                }
                let _ = g.swap.ResizeBuffers(0, (rc.right - rc.left).max(1) as u32, (rc.bottom - rc.top).max(1) as u32, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0));
                match &last {
                    Some(f) => {
                        let ov = overlay(hwnd, &cur, song);
                        let _ = present(&mut g, hwnd, f, ov.as_ref());
                        drawn = ov.map(|d| d.key(&controls_layout(hwnd)));
                    }
                    None => clear(&g),
                }
                if rt.elapsed() > Duration::from_millis(8) {
                    vlog(&format!("resize took {} ms", rt.elapsed().as_millis()));
                }
                // (a child window before its first `rect` is a placeholder size)
                if shown_height(hwnd) >= 64 {
                    NEED_H.store(shown_height(hwnd), Ordering::Relaxed);
                }
                resize_at = Some(Instant::now());
                trim_at = Some(Instant::now() + Duration::from_secs(3));
            }
            // the stream: by the size it's shown at (once resizing settles) and by what the
            // network keeps up with (checked every second). It changes at a fragment
            // boundary: the old stream plays up to there, so no frame is skipped or repeated.
            let settled = resize_at.is_some_and(|t| t.elapsed() > Duration::from_millis(400));
            if settled || abr_at.elapsed() > Duration::from_secs(1) {
                abr_at = Instant::now();
                if settled {
                    resize_at = None;
                }
                if let (Some(c), Some(p)) = (&cur, &pipe)
                    && old.is_none()
                    && p.shown_any
                    && p.target.is_none()
                    && let Some(h) = &p.hdr
                {
                    let pic = if p.mv { c.item.mv.as_ref() } else { Some(&c.item.own) };
                    if let Some(pic) = pic
                        && let Some(now_i) = pic.streams.iter().position(|s| s.2 == p.url)
                    {
                        let need = NEED_H.load(Ordering::Relaxed);
                        let want_i = pick_now(&store, &pic.streams);
                        let vt = p.time(song);
                        // how far ahead the frames in hand reach
                        let ahead_end = p.queued.back().map(|f| f.pts + f.dur).or(p.ready.back().map(|f| f.pts)).unwrap_or(vt);
                        let ahead = ahead_end - vt;
                        let starving = playing && ahead < 4.0 && p.in_step_at.is_some_and(|t| t.elapsed() > Duration::from_secs(3));
                        let switch = if want_i > now_i {
                            ahead > 3.5 // healthy: go up (the new stream has 2.5 s to catch up)
                        } else if want_i < now_i {
                            starving || pic.streams[now_i].0 >= need.max(1) * 2 // falling behind, or far too big
                        } else {
                            false
                        };
                        if switch && h.1.len() > 1 {
                            // up: soon (2.5 s in); down: where the frames in hand run out
                            let at = if want_i > now_i { vt + 2.5 } else { ahead_end };
                            vlog(&format!("stream {}p -> {}p (shown {need}px, network {:.1} Mbit/s, {ahead:.1} s ahead) at {at:.2}", pic.streams[now_i].0, pic.streams[want_i].0, *THRU.lock().unwrap() * 8e-6));
                            let (url, mv, map) = (pic.streams[want_i].2.clone(), p.mv, p.map.clone());
                            start(&mut pipe, &mut old, &mut sgen, &url, mv, map, true);
                            if let Some(np) = &mut pipe {
                                np.from_time = Some(at);
                            }
                        }
                    }
                }
            }
            // the picture's clock jumped (a seek, a new map): start over where it is now
            if let Some(p) = &mut pipe {
                let vt = p.time(song);
                if let Some((e, t, pl)) = expect
                    && (vt - (e + if pl { t.elapsed().as_secs_f64() } else { 0.0 })).abs() > 0.6
                {
                    p.need_seek = true;
                }
                expect = Some((vt, Instant::now(), playing));
            }
            if let Some(p) = &mut pipe
                && p.need_seek
                && !p.hold
                && !idle
                && let Some(h) = &p.hdr
            {
                p.need_seek = false;
                seek_gen += 1;
                p.queued.clear();
                p.ready.clear();
                p.last_in = 0.0;
                p.need_key = false;
                if let Some(d) = &p.dec {
                    let _ = d.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
                }
                p.in_dec = 0;
                // a change of stream starts where the old one's frames run out; a seek aims
                // ahead by how long a seek takes here, so its first frame lands on time
                // (none skipped to catch up) - the landing keyframe shows meanwhile
                let lead_s = if playing { seek_lat } else { 0.0 };
                let vt = match p.from_time.take().filter(|_| old.is_some()) {
                    Some(t) => t.max(p.time(song)),
                    None => p.time(song) + lead_s,
                };
                seek_t0 = Some(Instant::now());
                let from = fmp4::frag_at(&h.1, vt.max(0.0));
                p.target = Some(vt);
                if p.shown_any {
                    old = None; // a seek: the old stream's frames are from somewhere else
                    seek_at = Some(Instant::now());
                    seek_step_at = seek_at;
                }
                p.preview = old.is_none();
                let (m, cv) = &*want;
                let mut w = m.lock().unwrap();
                w.seek = seek_gen;
                w.from = from;
                w.at = from;
                cv.notify_all();
            }
            // decode a little ahead
            if !idle {
                for p in [&mut pipe, &mut old].into_iter().flatten() {
                    p.decode(&mut last_err);
                }
            }
            // show what's due: the new stream once it has a frame, else the old one
            // A frame shows on the refresh nearest its time: it's handed over just after the
            // refresh before that one, so a late wake-up can't push it a refresh later.
            let vs = vsync();
            let lead = match vs {
                Some((per, since)) if playing => (per - since) + per / 2.0,
                Some(_) | None if playing => 0.008,
                // paused: the frame at the position (within a frame of it) shows
                _ => 0.05,
            };
            if !idle {
                let mut due: Option<(Shown, bool, bool)> = None;
                for (is_new, p) in [(true, &mut pipe), (false, &mut old)] {
                    let Some(p) = p else { continue };
                    let vt = p.time(song);
                    let mut d = None;
                    let mut n = 0;
                    let mut unchanged = true;
                    while p.ready.front().is_some_and(|f| f.pts <= vt + lead) {
                        d = p.ready.pop_front();
                        n += 1;
                        if let Some(f) = &d {
                            let t = ms(f.pts);
                            unchanged &= p.same.contains(&t);
                            // (decode order isn't display order: B-frames)
                            p.same.retain(|&x| x > t);
                        }
                    }
                    if is_new && n > 1 && p.target.is_none() && !unchanged {
                        pace.dropped += n - 1;
                    }
                    if let Some(f) = d
                        && due.is_none()
                    {
                        due = Some((f, is_new, unchanged));
                    }
                }
                if let Some((f, is_new, unchanged)) = due {
                    let switched = is_new && old.is_some();
                    if switched {
                        trim_at = Some(Instant::now() + Duration::from_secs(3));
                    }
                    if is_new {
                        old = None;
                    }
                    let ov = overlay(hwnd, &cur, song);
                    let key = ov.as_ref().map(|d| d.key(&controls_layout(hwnd)));
                    // the same picture as on screen (and the same controls): not shown again
                    if unchanged && !switched && last.is_some() && key == drawn && !ui().resized {
                        SKIPPED.fetch_add(1, Ordering::Relaxed);
                    } else if present(&mut g, hwnd, &f, ov.as_ref()).is_err() {
                        g.vp = None;
                    }
                    drawn = key;
                    let p = if is_new { pipe.as_mut() } else { old.as_mut() };
                    if let Some(p) = p {
                        let in_step = p.target.is_none_or(|t| f.pts + 0.02 >= t);
                        if in_step && is_new {
                            if p.target.is_some() {
                                pace.reset(); // the first frame in step after a seek
                            }
                            pace.period = vs.map_or(0.0, |v| v.0);
                            if pacing() {
                                pace.presented(&g.swap, f.pts);
                            }
                        } else {
                            pace.reset();
                        }
                        if in_step {
                            if p.target.is_some() || p.in_step_at.is_none() {
                                p.in_step_at = Some(Instant::now());
                            }
                            p.target = None;
                            if let Some(t) = seek_step_at.take() {
                                vlog(&format!("seek -> in step {} ms", t.elapsed().as_millis()));
                            }
                        }
                        if !p.shown_any && is_new {
                            p.shown_any = true;
                            if let Some(c) = &mut cur {
                                let vid = if p.mv { c.item.mv.as_ref().map_or("", |m| m.id.as_str()) } else { c.item.own.id.as_str() };
                                // once per picture (not again for a change of stream)
                                if c.ready_for != vid {
                                    c.ready_for = vid.to_string();
                                    out(format!("ready {vid}"));
                                    vlog(&format!("first frame {}{} {} ms after `video`", if p.mv { "music video " } else { "" }, vid, c.since.elapsed().as_millis()));
                                }
                                c.told = true;
                            }
                            shown_flag.store(true, Ordering::Relaxed);
                            trim_at = Some(Instant::now() + Duration::from_secs(3));
                        }
                        if let Some(t) = seek_at.take() {
                            vlog(&format!("seek -> first picture {} ms", t.elapsed().as_millis()));
                        }
                        if let Some(t) = seek_t0.take() {
                            seek_lat = (seek_lat * 0.7 + (t.elapsed().as_secs_f64() + 0.15) * 0.3).clamp(0.15, 1.5);
                        }
                        // tell the fetcher where we are (it keeps AHEAD fragments past this)
                        if is_new && let Some(h) = &p.hdr {
                            let fi = fmp4::frag_at(&h.1, f.pts);
                            let (m, cv) = &*want;
                            let mut w = m.lock().unwrap();
                            if w.at != fi && w.sgen == p.sgen {
                                w.at = fi;
                                cv.notify_all();
                            }
                        }
                    }
                    last = Some(f);
                    last_at = Instant::now();
                    shown += 1;
                    // the frame shown made room: decode the next now, in this wake-up
                    for p in [&mut pipe, &mut old].into_iter().flatten() {
                        p.decode(&mut last_err);
                    }
                    if !ui().has_frame {
                        ui().has_frame = true;
                        place(hwnd);
                    }
                }
            }
            // the controls changed (shown, hidden, the pointer, the time) with no new frame
            // coming soon to carry them: the last frame again, with them
            if !idle
                && let Some(f) = &last
                && (!playing || last_at.elapsed() > Duration::from_millis(120))
            {
                let ov = overlay(hwnd, &cur, song);
                let key = ov.as_ref().map(|d| d.key(&controls_layout(hwnd)));
                if key != drawn {
                    if present(&mut g, hwnd, f, ov.as_ref()).is_err() {
                        g.vp = None;
                    }
                    drawn = key;
                }
            }
            BUSY.store(
                cur.as_ref().is_some_and(|c| store.lock().unwrap().aligning.contains(&c.item.id))
                    || old.is_some()
                    || pipe.as_ref().is_some_and(|p| {
                        // until it plays in step with 8 s in hand
                        let end = p.queued.back().map(|f| f.pts + f.dur).or(p.ready.back().map(|f| f.pts)).unwrap_or(0.0);
                        p.in_step_at.is_none() || (playing && end - p.time(song) < 8.0 && !p.hdr.as_ref().is_some_and(|h| end >= h.1.last().map_or(0.0, |f| f.start + f.dur) - 0.1))
                    })
                    || (cur.is_none() && T0.get().is_some_and(|t| t.elapsed() < Duration::from_secs(5))),
                Ordering::Relaxed,
            );
            HUNGRY.store(
                !playing || idle || pipe.as_ref().is_none_or(|p| p.target.is_some() || p.ready.is_empty() || p.queued.len() < 24),
                Ordering::Relaxed,
            );
            // behind (a slow line): skip to a keyframe at or after now. One already in hand:
            // drop to it. The data still arriving is close: drop to the next keyframe it
            // brings (keeping the download). Only when that's hopelessly behind: seek ahead.
            if let Some(p) = &mut pipe
                && playing
                && p.target.is_none()
                && !idle
                && p.ready.is_empty()
                && p.queued.front().is_some_and(|f| f.pts < p.time(song) - 1.0)
            {
                let vt = p.time(song);
                if let Some(k) = p.queued.iter().position(|f| f.key && f.pts >= vt - 0.1) {
                    p.queued.drain(..k);
                    vlog(&format!("behind: skipped to the keyframe at {:.2}", p.queued.front().map_or(0.0, |f| f.pts)));
                } else if p.last_in >= vt - 1.0 {
                    p.queued.clear();
                    p.need_key = true;
                    vlog("behind: waiting for the next keyframe");
                } else {
                    p.need_seek = true;
                }
                if !p.need_seek {
                    if let Some(d) = &p.dec {
                        let _ = d.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
                    }
                    p.in_dec = 0;
                    p.target = Some(vt);
                }
            }
            // full screen: the pointer hides when it rests
            if ui().full && !ui().cursor_hidden && ui().last_move.elapsed() > Duration::from_millis(2500) {
                ui().cursor_hidden = true;
                SetCursor(None);
            }
            if paced.elapsed() >= Duration::from_secs(10) {
                paced = Instant::now();
                vlog(&format!("wake-ups in 10 s: {} for frames, {} for messages, {} at once, {} other", wakes[0], wakes[1], wakes[2], wakes[3]));
                wakes = [0; 4];
                if let Some(r) = pace.report() {
                    vlog(&r);
                }
            }
            if logged.elapsed() >= Duration::from_secs(2) {
                logged = Instant::now();
                if logging() {
                    let qb: usize = pipe.as_ref().map_or(0, |p| p.queued.iter().map(|f| f.data.len()).sum());
                    let sb: usize = store.lock().unwrap().frags.iter().map(|f| f.2.len()).sum();
                    vlog(&format!("mem heap={:.1} queued={:.1} store={:.1} same-skipped={} {}", mem::live_mb(), qb as f64 / 1048576.0, sb as f64 / 1048576.0, SKIPPED.load(Ordering::Relaxed), mem::regions()));
                }
                let lp = last.as_ref().map_or(-1.0, |f| f.pts);
                let vt = pipe.as_ref().map_or(song, |p| p.time(song));
                vlog(&format!(
                    "clock={song:.3} video={vt:.3} shown_pts={lp:.3} lag_ms={:.0} shown={shown} queued={} ready={} playing={playing} idle={idle} err={last_err}",
                    (vt - lp) * 1000.0,
                    pipe.as_ref().map_or(0, |p| p.queued.len()),
                    pipe.as_ref().map_or(0, |p| p.ready.len())
                ));
            }
            // sleep until the next frame is due, or something arrives (WM_WAKE / input)
            let busy = !idle && (pipe.as_ref().is_some_and(|p| p.can_decode() || (p.need_seek && !p.hold && p.hdr.is_some())) || old.as_ref().is_some_and(|p| p.can_decode()));
            let next_due = [&pipe, &old]
                .iter()
                .filter_map(|p| p.as_ref())
                .filter_map(|p| {
                    let shows = p.ready.iter().find(|f| p.changes(f));
                    let refill = p.ready.get(p.ready.len().saturating_sub(READY_LOW));
                    let at = |f: &Shown| f.pts - p.time(song);
                    match (shows.map(at), refill.map(at)) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (a, b) => a.or(b),
                    }
                })
                .fold(f64::MAX, f64::min);
            let mut wait_ms = if busy {
                0.0
            } else if playing && !idle && next_due < f64::MAX {
                // wake just after the refresh before the one the next frame shows on
                let ms = match vsync() {
                    Some((per, since)) => {
                        let next = per - since;
                        let k = ((next_due - next - per / 2.0) / per).ceil();
                        if k <= 0.0 { 0.0 } else { (next + per * (k - 1.0)) * 1000.0 + 0.5 }
                    }
                    None => next_due * 1000.0,
                };
                ms.clamp(0.0, 100.0)
            } else {
                1000.0
            };
            if cur.as_ref().is_some_and(|c| c.waiting.is_some()) {
                wait_ms = wait_ms.min(100.0);
            }
            if resize_at.is_some() {
                wait_ms = wait_ms.min(100.0);
            }
            if ui().full && !ui().cursor_hidden {
                wait_ms = wait_ms.min(500.0);
            }
            if trim_at.is_some_and(|t| Instant::now() >= t) {
                trim_at = None;
                trim();
            }
            if let Some(t) = trim_at {
                wait_ms = wait_ms.min(t.saturating_duration_since(Instant::now()).as_secs_f64() * 1000.0 + 1.0);
            }
            // the controls up: their time moves, and they go when the pointer rests
            if drawn.is_some() {
                wait_ms = wait_ms.min(if playing { 250.0 } else { 1000.0 });
            }
            // nothing in hand, frames in the decoder: look again in a few ms
            if !idle && [&pipe, &old].iter().filter_map(|p| p.as_ref()).any(|p| p.ready.is_empty() && p.in_dec > 0 && p.fed_at.is_some_and(|t| t.elapsed() < Duration::from_millis(60))) {
                wait_ms = wait_ms.min(4.0);
            }
            match &timer {
                Some(t) if wait_ms > 0.0 && wait_ms < 1000.0 => {
                    let due = -((wait_ms * 10_000.0) as i64); // 100 ns units, relative
                    let _ = SetWaitableTimer(*t, &due, 0, None, None, false);
                    let r = MsgWaitForMultipleObjects(Some(&[*t]), false, INFINITE, QS_ALLINPUT);
                    if r.0 == 0 { wakes[0] += 1 } else { wakes[1] += 1 }
                }
                _ => {
                    if wait_ms <= 0.0 { wakes[2] += 1 } else { wakes[3] += 1 }
                    let _ = MsgWaitForMultipleObjects(None, false, wait_ms as u32, QS_ALLINPUT);
                }
            }
        }
        drop(pipe);
        drop(old);
        drop(last);
        let _ = MFShutdown();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_players_lines() {
        assert_eq!(parse_line("clock 12.5 1"), Some(In::Clock { pos: 12.5, playing: true, dur: 0.0 }));
        assert_eq!(parse_line("clock 12.5 0 214"), Some(In::Clock { pos: 12.5, playing: false, dur: 214.0 }));
        assert_eq!(parse_line("rect 10 20 640 360"), Some(In::Rect(10, 20, 640, 360)));
        assert_eq!(parse_line("parent 133742"), Some(In::Parent(133742)));
        assert_eq!(parse_line("show 0"), Some(In::Show(false)));
        assert_eq!(parse_line("full 1\r"), Some(In::Full(true)));
        assert_eq!(parse_line("clear"), Some(In::Clear));
        assert_eq!(parse_line("bogus 1"), None);
        assert_eq!(parse_line("rect 1 2"), None);
        let Some(In::Video(i)) = parse_line("open https://x/y Song - Artist") else { panic!() };
        assert_eq!((i.own.streams[0].2.as_str(), i.title.as_str(), i.mv), ("https://x/y", "Song - Artist", None));
        let j = r#"video {"id":"atv","title":"T","own":{"id":"atv","secs":202.0,"streams":[[720,25,"u1"]],"audio":"a1"},"mv":{"id":"omv","secs":263.0,"streams":[[480,24,"u2"],[1080,24,"u3"]],"audio":"a2"}}"#;
        let Some(In::Video(i)) = parse_line(j) else { panic!() };
        assert!(i.alignable());
        assert_eq!(i.mv.as_ref().unwrap().streams[1], (1080, 24, "u3".to_string()));
        let Some(In::Next(i)) = parse_line(&j.replacen("video", "next", 1).replace(r#""audio":"a2""#, r#""audio":null"#)) else { panic!() };
        assert!(!i.alignable());
        let none = r#"video {"id":"x","title":"T","own":{"id":"x","secs":1.0,"streams":[],"audio":null},"mv":null}"#;
        let Some(In::Video(i)) = parse_line(none) else { panic!() };
        assert!(i.mv.is_none() && i.own.streams.is_empty() && i.own.chapters.is_empty());
        let ch = r#"video {"id":"x","title":"T","own":{"id":"x","secs":300.0,"streams":[],"audio":null,"chapters":[[0.0,"Intro"],[60.0,"Drop"]]},"mv":null}"#;
        let Some(In::Video(i)) = parse_line(ch) else { panic!() };
        assert_eq!(&i.own.chapters[..], &[(0.0, "Intro".to_string()), (60.0, "Drop".to_string())]);
    }

    #[test]
    fn picks_the_stream_by_shown_size() {
        let s: Vec<(u32, u32, String)> = [144, 240, 360, 480, 720, 1080].iter().map(|&h| (h, 30, String::new())).collect();
        assert_eq!(s[pick(&s, 300)].0, 240);
        assert_eq!(s[pick(&s, 700)].0, 720, "a little upscaling is fine");
        assert_eq!(s[pick(&s, 848)].0, 720, "the watch page on a laptop: 720p");
        assert_eq!(s[pick(&s, 1000)].0, 1080);
        assert_eq!(s[pick(&s, 1440)].0, 1080, "the biggest there is");
        assert_eq!(s[pick(&s, 1)].0, 144);
        assert_eq!(pick(&[], 500), 0);
    }
}
