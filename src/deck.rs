//! Audio: each song decodes on a thread of its own into a ~2 s ring of samples, and
//! the sound card pulls from that ring. The sound card never waits on the network
//! (an empty ring plays silence), and neither does the window: a seek only leaves a
//! note for the song's decode thread. The next song can wait, decoded, behind the
//! current one, so it starts on the very next sample (no gap).
//!
//! The sound device is opened at the first play and closed again after 30 s of
//! silence, so an idle player keeps no audio thread awake.
//!
//! The sound card is fed through WASAPI in shared mode by one thread of our own (see
//! `Output`): it wakes every 40 ms and keeps ~70 ms queued (Windows' own event mode
//! would wake it every 10 ms). A pause, seek or new song doesn't wait for the queue:
//! the queued audio is taken back and its first 30 ms faded out, so it's heard at once
//! and without a click. Windows converts our 44.1 kHz float to the device's format.
use std::collections::VecDeque;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::stream::{Stream, StreamReader};

pub const RATE: u32 = 44_100;
const CH: usize = 2;
/// Decoded audio kept ready: 2 s, refilled when it drops under 1 s.
const RING_MAX: usize = RATE as usize * CH * 2;
const RING_LOW: usize = RATE as usize * CH;
/// Samples handed to the sound card per pull (~12 ms).
const BLOCK: usize = 1024;
/// Gain change per frame: pause, resume and volume changes fade over 30 ms (no clicks).
const RAMP: f32 = 1.0 / (RATE as f32 * 0.03);
const CLOSE_AFTER: Duration = Duration::from_secs(30);

pub enum Event {
    /// The first sample of this song reached the sound card.
    Started(u64),
    /// A song ended and the waiting next one took over on the next sample.
    Advanced { to: u64 },
    /// A song ended (or failed) and nothing was waiting behind it.
    Finished { token: u64, error: Option<String> },
}

/// One song being decoded.
pub struct Slot {
    pub token: u64,
    gain: f32,
    st: Mutex<SlotState>,
    cv: Condvar,
    stop: Arc<AtomicBool>,
    /// A seek is waiting: reads blocked on data give up so the seek happens at once.
    interrupt: Arc<AtomicBool>,
    stream: Arc<Stream>,
}

#[derive(Default)]
struct SlotState {
    ring: VecDeque<f32>,
    /// Frames played so far (the position, at RATE).
    frames: u64,
    ended: bool,
    error: Option<String>,
    seek_to: Option<f64>,
    seeking: bool,
    first_sound: Option<Instant>,
}

impl Slot {
    /// Drop this song: its decode thread ends, even if it is waiting for the network.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        {
            let _g = self.st.lock().unwrap();
            self.cv.notify_all();
        }
        self.stream.kick();
    }

    pub fn stream(&self) -> &Arc<Stream> {
        &self.stream
    }

    pub fn gain(&self) -> f32 {
        self.gain
    }


    pub fn first_sound(&self) -> Option<Instant> {
        self.st.lock().unwrap().first_sound
    }
}

/// Start decoding a song (from `start_at` seconds) on its own thread.
pub fn spawn(token: u64, stream: Arc<Stream>, start_at: f64, gain: f32) -> Arc<Slot> {
    let slot = new_slot(token, stream, start_at, gain);
    let s2 = slot.clone();
    std::thread::Builder::new()
        .name("decode".into())
        .stack_size(256 * 1024)
        .spawn(move || run(s2))
        .expect("decode thread");
    slot
}

pub(crate) fn new_slot(token: u64, stream: Arc<Stream>, start_at: f64, gain: f32) -> Arc<Slot> {
    let mut st = SlotState::default();
    if start_at > 0.5 {
        st.seek_to = Some(start_at);
        st.seeking = true;
        st.frames = (start_at * RATE as f64) as u64;
    }
    Arc::new(Slot {
        token,
        gain,
        st: Mutex::new(st),
        cv: Condvar::new(),
        stop: Arc::new(AtomicBool::new(false)),
        interrupt: Arc::new(AtomicBool::new(false)),
        stream,
    })
}

fn run(slot: Arc<Slot>) {
    let r = catch_unwind(AssertUnwindSafe(|| decode(&slot)));
    crate::selftest::log(&format!("decode {} ended: {:?}", slot.token, r.as_ref().map(|r| r.as_ref().err())));
    let err = match r {
        Ok(Ok(())) => None,
        Ok(Err(e)) => Some(e),
        Err(_) => Some("the decoder crashed on this song".to_string()),
    };
    let mut s = slot.st.lock().unwrap();
    s.ended = true;
    s.seeking = false;
    s.seek_to = None;
    if !slot.stop.load(Ordering::Relaxed) {
        s.error = err;
    }
}

fn sym_err(e: symphonia::core::errors::Error) -> String {
    use symphonia::core::errors::Error as E;
    match e {
        E::IoError(e) if e.kind() == io::ErrorKind::Other => format!("network problem: {e}"),
        e => format!("can't read this song's audio ({e})"),
    }
}

/// Linear resampling to RATE, only for the odd song that isn't 44.1 kHz.
struct Resampler {
    step: f64,
    t: f64,
    prev: (f32, f32),
}

impl Resampler {
    fn new(rate_in: u32) -> Self {
        Resampler { step: rate_in as f64 / RATE as f64, t: 0.0, prev: (0.0, 0.0) }
    }

    fn push(&mut self, l: f32, r: f32, out: &mut Vec<f32>) {
        if self.step == 1.0 {
            out.push(l);
            out.push(r);
            return;
        }
        // emit every output frame that falls between the previous input frame and this one
        while self.t < 1.0 {
            let f = self.t as f32;
            out.push(self.prev.0 + (l - self.prev.0) * f);
            out.push(self.prev.1 + (r - self.prev.1) * f);
            self.t += self.step;
        }
        self.t -= 1.0;
        self.prev = (l, r);
    }
}

/// Where each ~10 s fragment of a YouTube (DASH) MP4 starts, from its `sidx` box: a
/// seek re-opens the decoder at the right fragment, so it never has to read (or wait
/// for) everything before it.
#[derive(Debug, Clone, PartialEq)]
pub struct FragIndex {
    /// End of ftyp + moov: what a decoder needs before any fragment.
    pub init_end: u64,
    /// (start in seconds, byte offset) of every fragment.
    pub frags: Vec<(f64, u64)>,
}

impl FragIndex {
    /// The fragment holding second `t`: (its start second, its byte offset).
    pub fn locate(&self, t: f64) -> (f64, u64) {
        let i = self.frags.partition_point(|f| f.0 <= t).saturating_sub(1);
        self.frags[i]
    }
}

fn be32(b: &[u8], i: usize) -> Option<u64> {
    Some(u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?) as u64)
}
fn be64(b: &[u8], i: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(i..i + 8)?.try_into().ok()?))
}

/// Find and read the `sidx` box among the top-level boxes at the start of the file.
pub fn parse_sidx(head: &[u8]) -> Option<FragIndex> {
    let mut i = 0usize;
    let mut init_end = 0u64;
    while i + 8 <= head.len() {
        let size = be32(head, i)? as usize;
        let kind = &head[i + 4..i + 8];
        if size < 8 {
            return None;
        }
        match kind {
            b"sidx" => {
                let b = head.get(i..i + size)?;
                let version = b[8];
                let timescale = be32(b, 16)? as f64;
                let (first_offset, mut p) = if version == 0 { (be32(b, 24)?, 28) } else { (be64(b, 28)?, 36) };
                let count = u16::from_be_bytes(b.get(p + 2..p + 4)?.try_into().ok()?) as usize;
                p += 4;
                if timescale <= 0.0 || count == 0 {
                    return None;
                }
                let mut off = (i + size) as u64 + first_offset;
                let mut t = 0u64;
                let mut frags = Vec::with_capacity(count);
                for _ in 0..count {
                    let r = be32(b, p)?;
                    let dur = be32(b, p + 4)?;
                    if r >> 31 != 0 {
                        return None; // a nested index: not used by YouTube
                    }
                    frags.push((t as f64 / timescale, off));
                    off += r & 0x7fff_ffff;
                    t += dur;
                    p += 12;
                }
                return Some(FragIndex { init_end: if init_end > 0 { init_end } else { i as u64 }, frags });
            }
            b"moof" | b"mdat" => return None, // no index before the media
            b"ftyp" | b"moov" => init_end = (i + size) as u64,
            _ => {}
        }
        i += size;
    }
    None
}

/// The init segment followed by the media from one fragment on: what a decoder sees
/// after a seek (it starts reading at that fragment, never before it).
struct Splice {
    r: StreamReader,
    init_end: u64,
    base: u64,
    total: u64,
    pos: u64,
}

impl io::Read for Splice {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        use io::Seek;
        let (real, max) = if self.pos < self.init_end {
            (self.pos, (self.init_end - self.pos) as usize)
        } else {
            (self.base + self.pos - self.init_end, usize::MAX)
        };
        self.r.seek(io::SeekFrom::Start(real))?;
        let n = buf.len().min(max);
        let got = self.r.read(&mut buf[..n])?;
        self.pos += got as u64;
        Ok(got)
    }
}

impl io::Seek for Splice {
    fn seek(&mut self, to: io::SeekFrom) -> io::Result<u64> {
        let len = self.init_end + self.total.saturating_sub(self.base);
        let new = match to {
            io::SeekFrom::Start(n) => n as i64,
            io::SeekFrom::End(d) => len as i64 + d,
            io::SeekFrom::Current(d) => self.pos as i64 + d,
        };
        if new < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before start"));
        }
        self.pos = new as u64;
        Ok(self.pos)
    }
}

impl symphonia::core::io::MediaSource for Splice {
    fn is_seekable(&self) -> bool {
        false // read on from the fragment; never scan the whole file
    }
    fn byte_len(&self) -> Option<u64> {
        Some(self.init_end + self.total.saturating_sub(self.base))
    }
}

/// Read the start of the song (the first piece, which playing needs anyway) for its index.
fn read_index(slot: &Slot) -> Option<FragIndex> {
    use io::Read;
    let never = Arc::new(AtomicBool::new(false));
    let mut r = StreamReader::new(slot.stream.clone(), slot.stop.clone(), never.clone(), never);
    let want = (slot.stream.total as usize).min(64 * 1024);
    let mut head = vec![0u8; want];
    let mut got = 0;
    while got < want {
        match r.read(&mut head[got..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => got += n,
        }
    }
    head.truncate(got);
    parse_sidx(&head)
}

fn decode(slot: &Slot) -> Result<(), String> {
    use symphonia::core::audio::SampleBuffer;
    use symphonia::core::codecs::DecoderOptions;
    use symphonia::core::errors::Error as E;
    use symphonia::core::formats::{FormatOptions, SeekMode, SeekTo};
    use symphonia::core::io::{MediaSource, MediaSourceStream, MediaSourceStreamOptions};
    use symphonia::core::meta::MetadataOptions;
    use symphonia::core::probe::Hint;
    use symphonia::core::units::Time;

    let index = read_index(slot);
    // a start position (resume) counts as the first seek
    let mut target: Option<f64> = slot.st.lock().unwrap().seek_to.take();
    'open: loop {
        if slot.stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let seekable = Arc::new(AtomicBool::new(false));
        slot.interrupt.store(false, Ordering::Relaxed);
        let reader = StreamReader::new(slot.stream.clone(), slot.stop.clone(), seekable.clone(), slot.interrupt.clone());
        // where this opening starts: a fragment (fast seek) or the file's start
        let (source, from_secs, spliced): (Box<dyn MediaSource>, f64, bool) = match (target, &index) {
            (Some(t), Some(ix)) if t > 0.0 => {
                let (fs, off) = ix.locate(t);
                (Box::new(Splice { r: reader, init_end: ix.init_end, base: off, total: slot.stream.total, pos: 0 }), fs, true)
            }
            _ => (Box::new(reader), 0.0, false),
        };
        crate::selftest::log(&format!(
            "decode {} open: target {target:?} from {from_secs:.1}s spliced {spliced} frags {:?}",
            slot.token,
            index.as_ref().map(|i| (i.init_end, i.frags.len()))
        ));
        let mss = MediaSourceStream::new(source, MediaSourceStreamOptions { buffer_len: 64 * 1024 });
        let mut hint = Hint::new();
        hint.with_extension("m4a").mime_type("audio/mp4");
        let fo = FormatOptions { enable_gapless: true, ..Default::default() };
        let probed = match symphonia::default::get_probe().format(&hint, mss, &fo, &MetadataOptions::default()) {
            Ok(p) => p,
            Err(e) => match slot.st.lock().unwrap().seek_to.take() {
                Some(t) => {
                    target = Some(t); // interrupted by a newer seek
                    continue 'open;
                }
                None => return Err(sym_err(e)),
            },
        };
        if !spliced {
            seekable.store(true, Ordering::Relaxed);
        }
        let mut format = probed.format;
        let track = format.default_track().ok_or("there is no audio in this stream")?;
        let (track_id, params) = (track.id, track.codec_params.clone());
        let tb = params.time_base;
        let mut dec = symphonia::default::get_codecs()
            .make(&params, &DecoderOptions::default())
            .map_err(|e| format!("can't decode this song ({e})"))?;
        let mut rs = Resampler::new(params.sample_rate.unwrap_or(RATE));

        // after a seek: drop decoded audio until the exact second asked for
        let mut skip: u64 = match target {
            Some(t) if spliced => ((t - from_secs).max(0.0) * RATE as f64) as u64 * CH as u64,
            _ => 0,
        };
        // no index (rare): the old way, the format reader's own (slow) seek
        if let (Some(t), false) = (target, spliced)
            && t > 0.5 {
                let res = format.seek(SeekMode::Coarse, SeekTo::Time { time: Time::from(t), track_id: Some(track_id) });
                dec.reset();
                let mut s = slot.st.lock().unwrap();
                if let Ok(to) = res {
                    let secs = tb.map(|tb| {
                        let t = tb.calc_time(to.actual_ts);
                        t.seconds as f64 + t.frac
                    });
                    s.frames = (secs.unwrap_or(t) * RATE as f64) as u64;
                } else {
                    return Ok(()); // past the end: the song is over
                }
            }
        let mut fresh = target.is_some(); // first audio of this opening ends the "seeking" state
        let pos_frames = target.map(|t| (t * RATE as f64) as u64);

        let mut sbuf: Option<SampleBuffer<f32>> = None;
        let mut out: Vec<f32> = Vec::with_capacity(8192);
        loop {
            // wait for room in the ring, a seek, or the song being dropped
            {
                let mut s = slot.st.lock().unwrap();
                loop {
                    if slot.stop.load(Ordering::Relaxed) {
                        return Ok(());
                    }
                    if let Some(t) = s.seek_to.take() {
                        target = Some(t);
                        drop(s);
                        continue 'open;
                    }
                    if s.ring.len() < RING_MAX {
                        break;
                    }
                    s = slot.cv.wait(s).unwrap();
                }
            }
            let packet = match format.next_packet() {
                Ok(p) => p,
                Err(E::IoError(e)) if e.kind() == io::ErrorKind::TimedOut => continue, // a seek: handled at the top
                Err(E::IoError(e)) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
                Err(E::ResetRequired) => {
                    dec.reset();
                    continue;
                }
                Err(e) => return Err(sym_err(e)),
            };
            if packet.track_id() != track_id {
                continue;
            }
            let decoded = match dec.decode(&packet) {
                Ok(d) => d,
                Err(E::DecodeError(_)) => continue, // one bad packet: skip it
                Err(e) => return Err(sym_err(e)),
            };
            let spec = *decoded.spec();
            let ch = spec.channels.count().max(1);
            if decoded.frames() == 0 {
                continue;
            }
            let need = decoded.capacity() * ch;
            if sbuf.as_ref().is_none_or(|b| b.capacity() < need) {
                sbuf = Some(SampleBuffer::new(decoded.capacity() as u64, spec));
            }
            let sb = sbuf.as_mut().unwrap();
            sb.copy_interleaved_ref(decoded);
            let all = sb.samples();
            let n = all.len() / ch;
            let (lo, hi) = if spliced {
                (0, n) // mid-song: no encoder delay to trim
            } else {
                let lo = (packet.trim_start() as usize).min(n);
                (lo, n.saturating_sub(packet.trim_end() as usize).max(lo))
            };
            out.clear();
            for f in lo..hi {
                let l = all[f * ch];
                let r = if ch > 1 { all[f * ch + 1] } else { l };
                rs.push(l, r, &mut out);
            }
            let mut from = 0usize;
            if skip > 0 {
                let k = (skip as usize).min(out.len());
                skip -= k as u64;
                from = k;
                if from >= out.len() {
                    continue;
                }
            }
            let mut s = slot.st.lock().unwrap();
            if s.seek_to.is_some() {
                continue; // a newer seek: picked up at the top of the loop
            }
            if fresh {
                fresh = false;
                s.ring.clear();
                s.seeking = false;
                if let Some(f) = pos_frames
                    && spliced {
                        s.frames = f;
                    }
            } else if s.seeking {
                continue;
            }
            s.ring.extend(out[from..].iter().copied());
        }
    }
}
struct DeckState {
    cur: Option<Arc<Slot>>,
    next: Option<Arc<Slot>>,
    volume: f32,
    paused: bool,
    /// Silent frames played between two songs (a gapless switch keeps this at 0).
    gap_frames: u64,
    /// Silent frames played mid-song because data hadn't arrived.
    underrun_frames: u64,
    /// The last pull came up short mid-song (data hadn't arrived).
    starved: bool,
    quiet_since: Option<Instant>,
    /// equalizer: on/off, dB per band, bumped on each change
    eq: (bool, [f32; 10], u64),
}

struct Shared {
    st: Mutex<DeckState>,
    events: Mutex<Sender<Event>>,
    wake: Box<dyn Fn() + Send + Sync>,
    /// The output should take back what it queued and fade it out (pause, seek, a new song).
    flush: AtomicBool,
    /// Frames pulled from the songs but not heard yet (queued in the sound card).
    queued: AtomicU32,
}

pub struct Deck {
    sh: Arc<Shared>,
    sink: Option<Output>,
    pub device_error: Option<String>,
}

impl Deck {
    /// `wake` is called (from the audio thread) after events were sent.
    pub fn new(events: Sender<Event>, wake: impl Fn() + Send + Sync + 'static) -> Deck {
        let st = DeckState {
            cur: None,
            next: None,
            volume: 0.5,
            paused: false,
            gap_frames: 0,
            underrun_frames: 0,
            starved: false,
            quiet_since: None,
            eq: (false, [0.0; 10], 0),
        };
        Deck {
            sh: Arc::new(Shared { st: Mutex::new(st), events: Mutex::new(events), wake: Box::new(wake), flush: AtomicBool::new(false), queued: AtomicU32::new(0) }),
            sink: None,
            device_error: None,
        }
    }

    fn ensure_sink(&mut self) {
        if self.sink.is_some() {
            return;
        }
        let src = DeckSource { sh: self.sh.clone(), buf: Vec::with_capacity(BLOCK), i: 0, gain: 0.0, eq: None, eq_gen: u64::MAX };
        match Output::open(src) {
            Ok(out) => {
                self.sink = Some(out);
                self.device_error = None;
            }
            Err(e) => self.device_error = Some(format!("No sound device: {e}")),
        }
    }

    /// What's queued in the sound card is taken back (faded out over 30 ms): a pause,
    /// seek or new song is heard at once.
    fn flush(&self) {
        if let Some(o) = &self.sink {
            self.sh.flush.store(true, Ordering::Relaxed);
            o.kick();
        }
    }

    /// Play this song now, dropping whatever played.
    pub fn play_now(&mut self, slot: Arc<Slot>, paused: bool, seek: Option<f64>) {
        if !paused {
            self.ensure_sink();
        }
        let mut st = self.sh.st.lock().unwrap();
        if let Some(old) = st.cur.replace(slot) {
            old.stop();
        }
        st.paused = paused || seek.is_some();
        st.starved = false;
        st.quiet_since = st.paused.then(Instant::now);
        drop(st);
        if let Some(pos) = seek {
            self.seek(pos);
            if !paused {
                self.set_paused(false);
            }
        }
        self.flush();
    }

    /// Let this song follow the current one without a gap.
    pub fn set_next(&self, slot: Arc<Slot>) {
        let mut st = self.sh.st.lock().unwrap();
        if let Some(old) = st.next.replace(slot) {
            old.stop();
        }
    }

    pub fn clear_next(&self) {
        if let Some(old) = self.sh.st.lock().unwrap().next.take() {
            old.stop();
        }
    }

    /// The caller advances the visible queue synchronously on success.
    pub fn skip_to_next(&mut self) -> bool {
        self.ensure_sink();
        let mut st = self.sh.st.lock().unwrap();
        let Some(n) = st.next.take() else { return false };
        if let Some(old) = st.cur.replace(n) {
            old.stop();
        }
        st.paused = false;
        st.starved = false;
        st.quiet_since = None;
        drop(st);
        self.flush();
        true
    }

    pub fn stop(&self) {
        let mut st = self.sh.st.lock().unwrap();
        for s in [st.cur.take(), st.next.take()].into_iter().flatten() {
            s.stop();
        }
        st.quiet_since.get_or_insert_with(Instant::now);
        drop(st);
        self.flush();
    }

    pub fn set_paused(&mut self, p: bool) {
        if !p {
            self.ensure_sink();
        }
        let mut st = self.sh.st.lock().unwrap();
        let was = st.paused;
        st.paused = p;
        st.quiet_since = if p { Some(Instant::now()) } else { None };
        drop(st);
        if was != p {
            self.flush();
        }
    }

    pub fn set_volume(&self, v: f32) {
        self.sh.st.lock().unwrap().volume = v.clamp(0.0, 1.0);
    }

    /// Equalizer settings; heard within one block (~25 ms).
    pub fn set_eq(&self, on: bool, gains: [f32; 10]) {
        let mut st = self.sh.st.lock().unwrap();
        let g = st.eq.2.wrapping_add(1);
        st.eq = (on, gains, g);
    }

    /// Seek the current song. Returns at once; the song's decode thread does the work.
    pub fn seek(&self, secs: f64) {
        let st = self.sh.st.lock().unwrap();
        if let Some(c) = &st.cur {
            let mut s = c.st.lock().unwrap();
            if s.ended && s.error.is_none() && s.ring.is_empty() {
                return;
            }
            s.seek_to = Some(secs.max(0.0));
            s.seeking = true;
            s.ring.clear();
            s.frames = (secs.max(0.0) * RATE as f64) as u64;
            c.interrupt.store(true, Ordering::Relaxed);
            c.cv.notify_all();
            drop(s);
            c.stream.kick();
            drop(st);
            self.flush();
        }
    }

    /// Position of the current song in seconds: what's heard now (the frames pulled,
    /// less those still queued in the sound card).
    pub fn pos(&self) -> f64 {
        let st = self.sh.st.lock().unwrap();
        let queued = self.sh.queued.load(Ordering::Relaxed) as u64;
        st.cur.as_ref().map(|c| c.st.lock().unwrap().frames.saturating_sub(queued) as f64 / RATE as f64).unwrap_or(0.0)
    }


    /// True while the current song plays silence waiting for data (loading / seeking).
    pub fn waiting(&self) -> bool {
        let st = self.sh.st.lock().unwrap();
        st.cur.as_ref().is_some_and(|c| {
            let s = c.st.lock().unwrap();
            // (not "the ring is empty right now": the sound card takes ~40 ms at a time,
            // so early in a song the ring is often just drained, with nothing missing)
            s.seeking || (s.first_sound.is_none() && !s.ended)
        }) || st.starved
    }

    pub fn gap_frames(&self) -> u64 {
        self.sh.st.lock().unwrap().gap_frames
    }

    pub fn underrun_frames(&self) -> u64 {
        self.sh.st.lock().unwrap().underrun_frames
    }

    /// Close the sound device after a while of silence. Returns when to call again.
    pub fn tick(&mut self) -> Option<Duration> {
        self.sink.as_ref()?;
        let st = self.sh.st.lock().unwrap();
        let quiet = st.paused || st.cur.is_none();
        let since = st.quiet_since;
        drop(st);
        match (quiet, since) {
            (true, Some(t)) if t.elapsed() >= CLOSE_AFTER => {
                self.sink = None;
                None
            }
            (true, Some(t)) => Some(CLOSE_AFTER - t.elapsed()),
            (true, None) => {
                self.sh.st.lock().unwrap().quiet_since = Some(Instant::now());
                Some(CLOSE_AFTER)
            }
            _ => None,
        }
    }

}

/// What the sound card pulls: the current song's ring, then the next song's.
struct DeckSource {
    sh: Arc<Shared>,
    buf: Vec<f32>,
    i: usize,
    gain: f32,
    eq: Option<crate::eq::Eq>,
    eq_gen: u64,
}

impl DeckSource {
    fn refill(&mut self) {
        self.buf.clear();
        self.i = 0;
        let mut events = Vec::new();
        {
            let mut st = self.sh.st.lock().unwrap();
            let mut short = false;
            if st.eq.2 != self.eq_gen {
                self.eq_gen = st.eq.2;
                self.eq = if st.eq.0 { crate::eq::Eq::new(RATE, &st.eq.1) } else { None };
            }
            let target = if st.paused { 0.0 } else { st.volume * st.volume }; // a gentler volume curve
            if st.paused && (self.gain <= 0.0 || st.cur.as_ref().is_none_or(|c| c.st.lock().unwrap().first_sound.is_none())) {
                self.gain = 0.0;
                self.buf.resize(BLOCK, 0.0);
                return;
            }
            while self.buf.len() < BLOCK {
                let Some(cur) = st.cur.clone() else { break };
                let mut s = cur.st.lock().unwrap();
                let take = ((BLOCK - self.buf.len()).min(s.ring.len())) & !1;
                if take > 0 && s.first_sound.is_none() {
                    s.first_sound = Some(Instant::now());
                    events.push(Event::Started(cur.token));
                }
                for _ in 0..take / 2 {
                    if self.gain < target {
                        self.gain = (self.gain + RAMP).min(target);
                    } else if self.gain > target {
                        self.gain = (self.gain - RAMP).max(target);
                    }
                    let g = self.gain * cur.gain;
                    let l = s.ring.pop_front().unwrap_or(0.0);
                    let r = s.ring.pop_front().unwrap_or(0.0);
                    self.buf.push(l * g);
                    self.buf.push(r * g);
                }
                s.frames += (take / 2) as u64;
                if s.ring.len() < RING_LOW && !s.ended {
                    cur.cv.notify_one();
                }
                if st.paused && self.gain <= 0.0 {
                    break; // faded out: hold the rest
                }
                if self.buf.len() < BLOCK {
                    if s.ended && !s.seeking && s.ring.is_empty() {
                        // this song is over: the next one (if waiting) carries on at once
                        let error = s.error.take();
                        drop(s);
                        st.cur = st.next.take();
                        match &st.cur {
                            Some(n) => events.push(Event::Advanced { to: n.token }),
                            None => {
                                events.push(Event::Finished { token: cur.token, error });
                                st.quiet_since = Some(Instant::now());
                            }
                        }
                        continue;
                    }
                    let silent = ((BLOCK - self.buf.len()) / 2) as u64;
                    if s.first_sound.is_some() && !s.seeking {
                        st.underrun_frames += silent;
                        short = true;
                    }
                    break;
                }
            }
            st.starved = short;
            let silent = ((BLOCK - self.buf.len()) / 2) as u64;
            if st.cur.is_none() && st.next.is_none() {
                // nothing at all
            } else if st.cur.as_ref().is_some_and(|c| c.st.lock().unwrap().first_sound.is_none()) {
                st.gap_frames += silent; // between songs: waiting for the next one's sound
            }
        }
        self.buf.resize(BLOCK, 0.0);
        if let Some(eq) = &mut self.eq {
            eq.process(&mut self.buf);
        }
        if !events.is_empty() {
            let tx = self.sh.events.lock().unwrap();
            for e in events {
                let _ = tx.send(e);
            }
            drop(tx);
            (self.sh.wake)();
        }
    }
}

impl DeckSource {
    /// Fill `out` (interleaved stereo) from the songs.
    fn fill(&mut self, out: &mut [f32]) {
        let mut k = 0;
        while k < out.len() {
            if self.i >= self.buf.len() {
                self.refill();
            }
            let n = (self.buf.len() - self.i).min(out.len() - k);
            out[k..k + n].copy_from_slice(&self.buf[self.i..self.i + n]);
            self.i += n;
            k += n;
        }
    }

    /// Samples worked out but not handed to the sound card yet.
    fn pending_frames(&self) -> u32 {
        ((self.buf.len() - self.i) / CH) as u32
    }

    /// After a flush: what was worked out ahead is dropped; paused, the gain is already
    /// down (the queued audio was faded out instead).
    fn drop_ahead(&mut self) {
        self.i = self.buf.len();
        if self.sh.st.lock().unwrap().paused {
            self.gain = 0.0;
        }
    }
}

/// Wake-ups of the output thread: every 40 ms ...
const WAKE_MS: u32 = 40;
/// ... topping the sound card's queue up to 70 ms (30 ms to spare when a wake-up is late).
const QUEUE_FRAMES: u32 = RATE * 70 / 1000;
/// The longest fade when queued audio is taken back.
const FADE_FRAMES: usize = (RATE as usize * 30) / 1000;

/// The sound card: a thread of our own feeding WASAPI (shared mode) from the deck.
/// Follows the default device (headphones plugged in or out) and survives losing it.
struct Output {
    stop: Arc<AtomicBool>,
    /// wakes the thread at once (an auto-reset event)
    wake: isize,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Output {
    /// Start the thread; fails if there's no sound device at all.
    fn open(src: DeckSource) -> Result<Output, String> {
        use windows::Win32::System::Threading::CreateEventW;
        let wake = unsafe { CreateEventW(None, false, false, None) }.map_err(|e| e.message())?.0 as isize;
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let st = stop.clone();
        let thread = std::thread::Builder::new()
            .name("sound-out".into())
            .stack_size(256 * 1024)
            .spawn(move || out_thread(src, st, wake, tx))
            .map_err(|e| e.to_string())?;
        match rx.recv() {
            Ok(Ok(())) => Ok(Output { stop, wake, thread: Some(thread) }),
            Ok(Err(e)) => {
                let _ = thread.join();
                close_handle(wake);
                Err(e)
            }
            Err(_) => {
                close_handle(wake);
                Err("the sound thread stopped".into())
            }
        }
    }

    fn kick(&self) {
        unsafe {
            let _ = windows::Win32::System::Threading::SetEvent(windows::Win32::Foundation::HANDLE(self.wake as *mut _));
        }
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.kick();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        close_handle(self.wake);
    }
}

fn close_handle(h: isize) {
    unsafe {
        let _ = windows::Win32::Foundation::CloseHandle(windows::Win32::Foundation::HANDLE(h as *mut _));
    }
}

/// One opened device.
struct Device {
    client: windows::Win32::Media::Audio::IAudioClient,
    render: windows::Win32::Media::Audio::IAudioRenderClient,
    id: String,
    frames: u32,
}

fn default_device_id(en: &windows::Win32::Media::Audio::IMMDeviceEnumerator) -> Option<String> {
    use windows::Win32::Media::Audio::{eConsole, eRender};
    unsafe {
        let dev = en.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
        let p = dev.GetId().ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

/// Open the default output device for 44.1 kHz float stereo (Windows converts it to the
/// device's own rate and format).
fn open_device(en: &windows::Win32::Media::Audio::IMMDeviceEnumerator) -> windows::core::Result<Device> {
    use windows::Win32::Media::Audio::*;
    use windows::Win32::System::Com::CLSCTX_ALL;
    unsafe {
        let dev = en.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let id = {
            let p = dev.GetId()?;
            let s = p.to_string().unwrap_or_default();
            windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
            s
        };
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
        let fmt = WAVEFORMATEX {
            wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
            nChannels: CH as u16,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * CH as u32 * 4,
            nBlockAlign: CH as u16 * 4,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        // a 200 ms buffer (100 ns units); we keep ~70 ms of it filled
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, 2_000_000, 0, &fmt, None)?;
        let frames = client.GetBufferSize()?;
        let render: IAudioRenderClient = client.GetService()?;
        Ok(Device { client, render, id, frames })
    }
}

fn out_thread(src: DeckSource, stop: Arc<AtomicBool>, wake: isize, ready: std::sync::mpsc::SyncSender<Result<(), String>>) {
    use windows::Win32::System::Com::*;
    use windows::Win32::System::Threading::*;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
    }
    run_out(src, stop, wake, ready); // (every COM object is gone before CoUninitialize)
    unsafe { CoUninitialize() };
}

fn run_out(mut src: DeckSource, stop: Arc<AtomicBool>, wake: isize, ready: std::sync::mpsc::SyncSender<Result<(), String>>) {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Media::Audio::*;
    use windows::Win32::System::Com::*;
    use windows::Win32::System::Threading::*;
    let mut ready = Some(ready);
    let fail = |ready: &mut Option<std::sync::mpsc::SyncSender<Result<(), String>>>, e: String| {
        if let Some(r) = ready.take() {
            let _ = r.send(Err(e));
        }
    };
    let en: IMMDeviceEnumerator = match unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) } {
        Ok(e) => e,
        Err(e) => {
            fail(&mut ready, e.message());
            return;
        }
    };
    // a high-resolution periodic timer: the wake-ups land on time without raising the
    // system's timer rate
    let timer = unsafe { CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0) }
        .or_else(|_| unsafe { CreateWaitableTimerExW(None, None, 0, TIMER_ALL_ACCESS.0) });
    let Ok(timer) = timer else {
        fail(&mut ready, "no timer".into());
        return;
    };
    let due: i64 = -(WAKE_MS as i64) * 10_000;
    unsafe {
        let _ = SetWaitableTimer(timer, &due, WAKE_MS as i32, None, None, false);
    }
    // what we handed the card lately (to take back and fade out on a flush)
    let mut hist: VecDeque<f32> = VecDeque::new();
    let mut scratch: Vec<f32> = Vec::new();
    'device: while !stop.load(Ordering::Relaxed) {
        let dev = match open_device(&en) {
            Ok(d) => d,
            Err(e) => {
                if ready.is_some() {
                    fail(&mut ready, e.message());
                    break;
                }
                // lost the device and no other yet: try again shortly
                crate::selftest::log(&format!("sound: can't open the device: {e}"));
                unsafe { WaitForSingleObject(HANDLE(wake as *mut _), 500) };
                continue;
            }
        };
        if let Some(r) = ready.take() {
            let _ = r.send(Ok(()));
        }
        crate::selftest::log(&format!("sound: device open, {} frames", dev.frames));
        hist.clear();
        let mut started = false;
        let mut checked = Instant::now();
        let target = QUEUE_FRAMES.min(dev.frames);
        loop {
            if stop.load(Ordering::Relaxed) {
                unsafe {
                    let _ = dev.client.Stop();
                }
                break 'device;
            }
            let res: windows::core::Result<()> = (|| unsafe {
                if src.sh.flush.swap(false, Ordering::Relaxed) && started {
                    // take back what's queued: fade its first 30 ms out, drop the rest
                    dev.client.Stop()?;
                    let pad = dev.client.GetCurrentPadding()? as usize;
                    dev.client.Reset()?;
                    let have = hist.len() / CH;
                    let pad = pad.min(have);
                    let fade = pad.min(FADE_FRAMES);
                    let start = (have - pad) * CH;
                    scratch.clear();
                    scratch.extend(hist.range(start..start + fade * CH));
                    for (f, fr) in scratch.chunks_mut(CH).enumerate() {
                        let g = 1.0 - (f + 1) as f32 / (fade + 1) as f32;
                        fr.iter_mut().for_each(|x| *x *= g);
                    }
                    hist.clear();
                    src.drop_ahead();
                    if fade > 0 {
                        let p = dev.render.GetBuffer(fade as u32)? as *mut f32;
                        std::ptr::copy_nonoverlapping(scratch.as_ptr(), p, fade * CH);
                        dev.render.ReleaseBuffer(fade as u32, 0)?;
                        hist.extend(scratch.iter().copied());
                    }
                    started = false;
                }
                let pad = dev.client.GetCurrentPadding()?;
                if pad < target {
                    let n = target - pad;
                    let p = dev.render.GetBuffer(n)? as *mut f32;
                    let out = std::slice::from_raw_parts_mut(p, n as usize * CH);
                    src.fill(out);
                    hist.extend(out.iter().copied());
                    dev.render.ReleaseBuffer(n, 0)?;
                    let keep = dev.frames as usize * CH;
                    if hist.len() > keep {
                        hist.drain(..hist.len() - keep);
                    }
                }
                src.sh.queued.store(dev.client.GetCurrentPadding()? + src.pending_frames(), Ordering::Relaxed);
                if !started {
                    dev.client.Start()?;
                    started = true;
                }
                Ok(())
            })();
            if let Err(e) = res {
                // unplugged, or the device changed format: open the default one again
                crate::selftest::log(&format!("sound: device lost: {e}"));
                continue 'device;
            }
            // the default device changed (headphones plugged in): move to it
            if checked.elapsed() >= Duration::from_secs(1) {
                checked = Instant::now();
                if default_device_id(&en).is_some_and(|id| id != dev.id) {
                    unsafe {
                        let _ = dev.client.Stop();
                    }
                    crate::selftest::log("sound: default device changed");
                    continue 'device;
                }
            }
            unsafe {
                let _ = WaitForMultipleObjects(&[timer, HANDLE(wake as *mut _)], false, 1000);
            }
        }
    }
    unsafe {
        let _ = CloseHandle(timer);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ftyp(24) + moov(16) + sidx v0 with 3 refs, timescale 1000, first_offset 0.
    fn sample() -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&24u32.to_be_bytes());
        b.extend_from_slice(b"ftyp");
        b.extend_from_slice(&[0; 16]);
        b.extend_from_slice(&16u32.to_be_bytes());
        b.extend_from_slice(b"moov");
        b.extend_from_slice(&[0; 8]);
        let refs = [(1000u32, 10_000u32), (2000, 10_000), (1500, 9_000)];
        let size = 32 + 12 * refs.len() as u32;
        b.extend_from_slice(&size.to_be_bytes());
        b.extend_from_slice(b"sidx");
        b.extend_from_slice(&[0, 0, 0, 0]); // version 0, flags
        b.extend_from_slice(&1u32.to_be_bytes()); // reference id
        b.extend_from_slice(&1000u32.to_be_bytes()); // timescale
        b.extend_from_slice(&0u32.to_be_bytes()); // earliest presentation time
        b.extend_from_slice(&0u32.to_be_bytes()); // first offset
        b.extend_from_slice(&0u16.to_be_bytes());
        b.extend_from_slice(&(refs.len() as u16).to_be_bytes());
        for (sz, dur) in refs {
            b.extend_from_slice(&sz.to_be_bytes());
            b.extend_from_slice(&dur.to_be_bytes());
            b.extend_from_slice(&0x9000_0000u32.to_be_bytes());
        }
        b
    }

    #[test]
    fn sidx_gives_fragment_offsets() {
        let ix = parse_sidx(&sample()).unwrap();
        let after = 24 + 16 + 32 + 36;
        assert_eq!(ix.init_end, 40);
        assert_eq!(ix.frags, vec![(0.0, after), (10.0, after + 1000), (20.0, after + 3000)]);
        assert_eq!(ix.locate(0.0), (0.0, after));
        assert_eq!(ix.locate(15.5), (10.0, after + 1000));
        assert_eq!(ix.locate(99.0), (20.0, after + 3000));
    }

    #[test]
    fn no_sidx_no_index() {
        let mut b = sample();
        b.truncate(40); // ftyp + moov only
        assert!(parse_sidx(&b).is_none());
        assert!(parse_sidx(b"garbage").is_none());
    }
}
