//! Streaming: a song's audio arrives in 512 KiB ranged pieces into memory while it
//! plays. Nothing is written to disk.
//!
//! Pieces are fetched in order from the one the decoder is reading, so a seek past what
//! has arrived moves the download there at once. Very long tracks (hour-long mixes)
//! keep at most ~4 MiB in memory: pieces far behind the playhead are dropped and
//! fetched again if you seek back.
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

use bytes::Bytes;
use tokio::sync::Notify;

/// 512 KiB: ~30 s of 128 kbps audio; the first one lands in well under a second.
pub const PIECE: u64 = 512 * 1024;
/// How far ahead of the reader to fetch: 2 MiB, about 2 minutes of audio - plenty
/// to ride out a slow network, without holding whole songs in memory.
const AHEAD: usize = 4;
/// At most this many pieces in memory (4 MiB) ...
const MAX_RESIDENT: usize = 8;
/// ... dropping only pieces this far behind the reader (seeking back further fetches
/// them again, which is quick). Piece 0 (the index a seek needs) always stays.
const KEEP_BEHIND: usize = 2;
const TRIES: u32 = 3;
/// When the decoder is waiting on a piece, its first 64 KiB (~4 s) is fetched on its
/// own first: it lands in a fraction of the time a whole piece takes, so sound starts
/// (and a seek resumes) sooner.
pub const HEAD: u64 = 64 * 1024;

struct Inner {
    pieces: Vec<Option<Bytes>>,
    resident: usize,
    resident_bytes: u64,
    /// The piece the reader is at: fetching starts here.
    want: usize,
    error: Option<String>,
    first_piece: Option<Instant>,
    /// The start of a piece that hasn't fully arrived: (piece, its first bytes).
    partial: Option<(usize, Bytes)>,
    /// The disk cache's writer: gets every piece once, in order, from `tap_next` on.
    tap: Option<std::sync::mpsc::Sender<Bytes>>,
    tap_next: usize,
    /// Fetch the whole song (it's being cached), not just AHEAD pieces.
    all: bool,
}

impl Inner {
    /// Hand the writer every piece it can take now (in order, no gaps).
    fn feed_tap(&mut self) {
        while let Some(tx) = &self.tap {
            let Some(Some(p)) = self.pieces.get(self.tap_next) else { break };
            if tx.send(p.clone()).is_err() {
                self.tap = None;
                break;
            }
            self.tap_next += 1;
        }
        if self.tap_next >= self.pieces.len() {
            self.tap = None; // all handed over: closing it tells the writer it's complete
        }
    }
}

/// What the fetch task does next: piece `first`, of which the first `have` bytes are
/// already here.
#[derive(Debug, PartialEq)]
struct Job {
    first: usize,
    have: u64,
}

/// The first missing piece from the reader's position on (within AHEAD; or anywhere,
/// reader's position first, when the whole song is wanted for the cache).
fn next_job(g: &Inner) -> Option<Job> {
    let n = g.pieces.len();
    let end = if g.all { n } else { (g.want + AHEAD).min(n) };
    let i = (g.want.min(n)..end).chain(if g.all { 0..g.want.min(n) } else { 0..0 }).find(|&i| g.pieces[i].is_none())?;
    let have = match &g.partial {
        Some((p, b)) if *p == i => b.len() as u64,
        _ => 0,
    };
    Some(Job { first: i, have })
}

/// Still worth finishing piece `i`? Not once the reader has jumped past it or far before it.
fn still_wanted(g: &Inner, i: usize) -> bool {
    g.all || (g.want <= i && i < g.want + AHEAD)
}

pub struct Stream {
    inner: Mutex<Inner>,
    arrived: Condvar,
    wake: Arc<Notify>,
    pub total: u64,
    pub started: Instant,
}

impl Drop for Stream {
    fn drop(&mut self) {
        // nobody reads this song any more: let the fetch task end
        self.wake.notify_one();
    }
}

impl Stream {
    /// Start fetching `url` (a googlevideo URL of `total` bytes) on the runtime.
    /// `head`: the file's first bytes, if they were fetched ahead of time.
    pub fn start(rt: &tokio::runtime::Handle, client: reqwest::Client, url: String, total: u64, head: Option<Bytes>) -> Arc<Stream> {
        let n = total.div_ceil(PIECE) as usize;
        let wake = Arc::new(Notify::new());
        let now = Instant::now();
        let head = head.filter(|h| !h.is_empty() && (h.len() as u64) < PIECE.min(total));
        let s = Arc::new(Stream {
            inner: Mutex::new(Inner {
                pieces: vec![None; n],
                resident: 0,
                resident_bytes: 0,
                want: 0,
                error: None,
                first_piece: head.as_ref().map(|_| now),
                partial: head.map(|h| (0, h)),
                tap: None,
                tap_next: 0,
                all: false,
            }),
            arrived: Condvar::new(),
            wake: wake.clone(),
            total,
            started: Instant::now(),
        });
        rt.spawn(fetch(Arc::downgrade(&s), wake, client, url, total));
        s
    }

    /// A downloaded song, mapped from disk: Windows pages it in as it plays and can drop
    /// it again any time, so it costs next to no memory of the player's own.
    pub fn from_file(path: &std::path::Path) -> io::Result<Arc<Stream>> {
        let file = std::fs::File::open(path)?;
        // SAFETY: the file is ours (the downloads folder) and isn't written while it plays
        let map = unsafe { memmap2::Mmap::map(&file)? };
        let all = Bytes::from_owner(map);
        let total = all.len() as u64;
        let pieces: Vec<Option<Bytes>> = (0..total.div_ceil(PIECE))
            .map(|i| Some(all.slice((i * PIECE) as usize..((i + 1) * PIECE).min(total) as usize)))
            .collect();
        let now = Instant::now();
        Ok(Arc::new(Stream {
            inner: Mutex::new(Inner {
                resident: pieces.len(),
                resident_bytes: total,
                pieces,
                want: 0,
                error: None,
                first_piece: Some(now),
                partial: None,
                tap: None,
                tap_next: usize::MAX,
                all: false,
            }),
            arrived: Condvar::new(),
            wake: Arc::new(Notify::new()),
            total,
            started: now,
        }))
    }


    /// Copy this song to the disk cache as it arrives: the pieces come out of the
    /// returned channel in order; it closes when all were sent (complete) or the song
    /// was dropped / can't be completed (a piece already left memory). None: a local
    /// file, or the start is already gone.
    pub fn tap(&self) -> Option<std::sync::mpsc::Receiver<Bytes>> {
        let mut g = self.inner.lock().unwrap();
        // everything before the reader must still be here (no seek-ahead gap, nothing dropped)
        let upto = g.want.min(g.pieces.len());
        if g.tap_next != 0 || g.tap.is_some() || g.pieces[..upto].iter().any(Option::is_none) {
            return None;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        g.tap = Some(tx);
        g.all = true; // fetch the rest now, so the copy is done in seconds
        g.feed_tap();
        drop(g);
        self.wake.notify_one();
        Some(rx)
    }

    /// The song is on disk now (the cache wrote it): play the rest from the file, so
    /// its pieces leave memory. Only if the file is exactly this song's size.
    pub fn adopt_file(&self, path: &std::path::Path) {
        let Ok(file) = std::fs::File::open(path) else { return };
        // SAFETY: the cache's own file, written once and never changed while in use
        let Ok(map) = (unsafe { memmap2::Mmap::map(&file) }) else { return };
        if map.len() as u64 != self.total {
            return;
        }
        let all = Bytes::from_owner(map);
        let mut g = self.inner.lock().unwrap();
        for (i, p) in g.pieces.iter_mut().enumerate() {
            let a = i * PIECE as usize;
            *p = Some(all.slice(a..(a + PIECE as usize).min(all.len())));
        }
        g.resident = g.pieces.len();
        g.partial = None;
        g.all = false;
        self.arrived.notify_all();
    }

    /// Wake blocked readers so they re-check their stop flags.
    pub fn kick(&self) {
        let _g = self.inner.lock().unwrap();
        self.arrived.notify_all();
    }

    /// How much of the song is in memory, 0..=1.
    pub fn progress(&self) -> f32 {
        let g = self.inner.lock().unwrap();
        if self.total == 0 { 1.0 } else { (g.resident_bytes as f64 / self.total as f64) as f32 }
    }

    /// Milliseconds from start to the first piece, once it arrived.
    pub fn first_piece_ms(&self) -> Option<u64> {
        let g = self.inner.lock().unwrap();
        g.first_piece.map(|t| t.duration_since(self.started).as_millis() as u64)
    }

    fn next_job(&self) -> Option<Option<Job>> {
        let g = self.inner.lock().unwrap();
        if g.error.is_some() {
            return None;
        }
        Some(next_job(&g))
    }
    fn store_partial(&self, i: usize, b: Bytes) {
        let mut g = self.inner.lock().unwrap();
        if g.pieces[i].is_none() {
            g.partial = Some((i, b));
        }
        g.first_piece.get_or_insert_with(Instant::now);
        self.arrived.notify_all();
    }

    /// The bytes of piece `i` that arrived as a head, if any.
    fn take_partial(&self, i: usize) -> Option<Bytes> {
        let g = self.inner.lock().unwrap();
        match &g.partial {
            Some((p, b)) if *p == i => Some(b.clone()),
            _ => None,
        }
    }

    fn store(&self, i: usize, b: Bytes) {
        let mut g = self.inner.lock().unwrap();
        if g.pieces[i].is_none() {
            g.resident += 1;
            g.resident_bytes += b.len() as u64;
            g.pieces[i] = Some(b);
        }
        if g.tap.is_some() {
            g.feed_tap();
        }
        if g.partial.as_ref().is_some_and(|(p, _)| *p == i) {
            g.partial = None;
        }

        if g.first_piece.is_none() {
            g.first_piece = Some(Instant::now());
        }
        // forget what is far behind the playhead (piece 0 holds the index: keep it;
        // and nothing the cache writer hasn't had yet)
        let mut j = 1;
        while !g.all && g.resident > MAX_RESIDENT && j + KEEP_BEHIND < g.want && (g.tap.is_none() || j < g.tap_next) {
            if let Some(old) = g.pieces[j].take() {
                g.resident -= 1;
                g.resident_bytes -= old.len() as u64;
            }
            j += 1;
        }
        self.arrived.notify_all();
    }

    fn fail(&self, why: String) {
        let mut g = self.inner.lock().unwrap();
        g.error = Some(why);
        self.arrived.notify_all();
    }

}

async fn fetch(me: Weak<Stream>, wake: Arc<Notify>, client: reqwest::Client, url: String, total: u64) {
    let sep = if url.contains('?') { '&' } else { '?' };
    let mut fails = 0;
    loop {
        let job = match me.upgrade() {
            Some(s) => match s.next_job() {
                Some(j) => j,
                None => return,
            },
            None => return,
        };
        let Some(Job { first, have }) = job else {
            wake.notified().await; // the reader moved on, or the song was dropped
            continue;
        };
        let start = first as u64 * PIECE;
        let len = ((start + PIECE).min(total) - start) as usize;
        let mut buf: Vec<u8> = Vec::with_capacity(len); // one exact allocation per piece
        if have > 0
            && let Some(h) = me.upgrade().and_then(|s| s.take_partial(first)).filter(|h| h.len() as u64 == have)
        {
            buf.extend_from_slice(&h);
        }
        match pull(&me, &client, &url, sep, first, start, len, &mut buf).await {
            Pull::Done => {
                fails = 0;
                let Some(s) = me.upgrade() else { return };
                s.store(first, Bytes::from(buf));
            }
            Pull::Moved => {}
            Pull::Gone => return,
            Pull::Failed(why) => {
                fails += 1;
                if fails >= TRIES {
                    if let Some(s) = me.upgrade() {
                        s.fail(why);
                    }
                    return;
                }
                tokio::time::sleep(Duration::from_millis(400 * fails as u64)).await;
            }
        }
    }
}

enum Pull {
    Done,
    /// The reader jumped elsewhere: what arrived stays as the partial piece.
    Moved,
    /// The song was dropped.
    Gone,
    Failed(String),
}

/// The rest of piece `i` into `buf`, handing what has arrived to the reader every
/// 16 KiB - so playback starts after the first few KB, and a slow connection never
/// makes the decoder wait for a whole 512 KiB piece.
#[allow(clippy::too_many_arguments)]
async fn pull(me: &Weak<Stream>, client: &reqwest::Client, url: &str, sep: char, i: usize, start: u64, len: usize, buf: &mut Vec<u8>) -> Pull {
    let from = start + buf.len() as u64;
    let to = start + len as u64 - 1;
    let mut r = match client.get(format!("{url}{sep}range={from}-{to}")).send().await.and_then(|r| r.error_for_status()) {
        Ok(r) => r,
        Err(e) => {
            return Pull::Failed(match e.status() {
                Some(st) => format!("the stream stopped answering ({})", st.as_u16()),
                None => "the connection dropped".into(),
            });
        }
    };
    let mut shown = buf.len();
    let publish = |buf: &Vec<u8>| -> Option<bool> {
        let s = me.upgrade()?;
        s.store_partial(i, Bytes::copy_from_slice(buf));
        Some(still_wanted(&s.inner.lock().unwrap(), i))
    };
    loop {
        match r.chunk().await {
            Ok(Some(c)) => {
                let room = len - buf.len();
                buf.extend_from_slice(&c[..c.len().min(room)]);
                if buf.len() >= len {
                    return Pull::Done;
                }
                if buf.len() - shown >= 16 * 1024 || shown == 0 {
                    shown = buf.len();
                    match publish(buf) {
                        None => return Pull::Gone,
                        Some(false) => return Pull::Moved,
                        Some(true) => {}
                    }
                }
            }
            Ok(None) => {
                if buf.len() >= len {
                    return Pull::Done;
                }
                publish(buf);
                return Pull::Failed("the stream ended early".into());
            }
            Err(_) => {
                publish(buf);
                return Pull::Failed("the connection dropped".into());
            }
        }
    }
}
/// Fetch a song's first bytes ahead of time (for `Stream::start`'s `head`).
pub async fn fetch_head(client: &reqwest::Client, url: &str, total: u64) -> Option<Bytes> {
    let sep = if url.contains('?') { '&' } else { '?' };
    let end = HEAD.min(total).checked_sub(1)?;
    let r = client.get(format!("{url}{sep}range=0-{end}")).send().await.ok()?.error_for_status().ok()?;
    r.bytes().await.ok().filter(|b| b.len() as u64 == end + 1)
}
/// What the decoder reads. Blocks only at bytes that haven't arrived yet; `stop`
/// (the song was dropped) ends a blocked read.
pub struct StreamReader {
    s: Arc<Stream>,
    pos: u64,
    stop: Arc<AtomicBool>,
    /// Off while the format is probed: then the MP4 reader stops at the first fragment
    /// instead of walking the whole file (which would wait for the whole download).
    seekable: Arc<AtomicBool>,
    /// Set by a seek: a read waiting for data gives up at once (TimedOut), so the
    /// decoder can move to the new spot without waiting for the old one.
    interrupt: Arc<AtomicBool>,
}

impl StreamReader {
    pub fn new(s: Arc<Stream>, stop: Arc<AtomicBool>, seekable: Arc<AtomicBool>, interrupt: Arc<AtomicBool>) -> Self {
        StreamReader { s, pos: 0, stop, seekable, interrupt }
    }
}

impl Read for StreamReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.s.total || buf.is_empty() {
            return Ok(0);
        }
        let i = (self.pos / PIECE) as usize;
        let mut g = self.s.inner.lock().unwrap();
        if g.want != i {
            g.want = i;
            self.s.wake.notify_one();
        }
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return Ok(0);
            }
            if let Some(p) = &g.pieces[i] {
                let off = (self.pos - i as u64 * PIECE) as usize;
                if off >= p.len() {
                    return Ok(0);
                }
                let n = (p.len() - off).min(buf.len());
                buf[..n].copy_from_slice(&p[off..off + n]);
                self.pos += n as u64;
                return Ok(n);
            }
            if let Some((p, h)) = &g.partial {
                let off = (self.pos - i as u64 * PIECE) as usize;
                if *p == i && off < h.len() {
                    let n = (h.len() - off).min(buf.len());
                    buf[..n].copy_from_slice(&h[off..off + n]);
                    self.pos += n as u64;
                    return Ok(n);
                }
            }
            if let Some(e) = &g.error {
                return Err(io::Error::other(e.clone()));
            }
            if self.interrupt.load(Ordering::Relaxed) {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "a seek interrupted the read"));
            }
            g = self.s.arrived.wait(g).unwrap();
        }
    }
}

impl Seek for StreamReader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let total = self.s.total as i64;
        let new = match to {
            SeekFrom::Start(n) => n as i64,
            SeekFrom::End(d) => total + d,
            SeekFrom::Current(d) => self.pos as i64 + d,
        };
        if new < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before start"));
        }
        self.pos = new as u64;
        Ok(self.pos)
    }
}

impl symphonia::core::io::MediaSource for StreamReader {
    fn is_seekable(&self) -> bool {
        self.seekable.load(Ordering::Relaxed)
    }
    fn byte_len(&self) -> Option<u64> {
        Some(self.s.total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inner(n: usize, want: usize, have: &[usize]) -> Inner {
        let mut pieces = vec![None; n];
        for &i in have {
            pieces[i] = Some(Bytes::from_static(b"x"));
        }
        Inner { pieces, resident: have.len(), resident_bytes: 0, want, error: None, first_piece: None, partial: None, tap: None, tap_next: 0, all: false }
    }

    #[test]
    fn fetches_from_the_reader_on() {
        // a seek to piece 8: fetch it right away
        assert_eq!(next_job(&inner(10, 8, &[0, 1])), Some(Job { first: 8, have: 0 }));
        // the reader's piece is here: the next missing one, whole
        assert_eq!(next_job(&inner(10, 3, &[3, 4])), Some(Job { first: 5, have: 0 }));
        // everything from the reader on is here: nothing to do
        assert_eq!(next_job(&inner(4, 1, &[1, 2, 3])), None);
    }

    #[test]
    fn tap_hands_pieces_over_in_order_once() {
        let s = Stream { inner: Mutex::new(inner(3, 0, &[1])), arrived: Condvar::new(), wake: Arc::new(Notify::new()), total: 3 * PIECE, started: Instant::now() };
        let rx = s.tap().unwrap();
        assert!(rx.try_recv().is_err()); // piece 0 isn't here yet; 1 waits behind it
        s.store(0, Bytes::from_static(b"a"));
        s.store(2, Bytes::from_static(b"c"));
        let got: Vec<Bytes> = rx.try_iter().collect();
        assert_eq!(got, vec![Bytes::from_static(b"a"), Bytes::from_static(b"x"), Bytes::from_static(b"c")]);
        assert!(rx.recv().is_err(), "closed once complete");
        assert!(s.tap().is_none(), "only once");
        // a seek ahead left a gap before the reader: no copy
        let s2 = Stream { inner: Mutex::new(inner(5, 3, &[0, 3])), arrived: Condvar::new(), wake: Arc::new(Notify::new()), total: 5 * PIECE, started: Instant::now() };
        assert!(s2.tap().is_none());
    }

    #[test]
    fn caching_fetches_the_whole_song_reader_first() {
        let mut g = inner(6, 2, &[0, 1, 2]);
        g.all = true;
        assert_eq!(next_job(&g), Some(Job { first: 3, have: 0 }));
        let mut g = inner(6, 4, &[2, 3, 4, 5]);
        g.all = true;
        assert_eq!(next_job(&g), Some(Job { first: 0, have: 0 }), "then what's behind");
    }

    #[test]
    fn head_then_rest() {
        let mut g = inner(10, 0, &[]);
        g.partial = Some((0, Bytes::from_static(&[0; 100])));
        assert_eq!(next_job(&g), Some(Job { first: 0, have: 100 }));
        // the reader jumped past piece 0: stop fetching it
        g.want = 3;
        assert!(!still_wanted(&g, 0) && still_wanted(&g, 3));
    }
}
