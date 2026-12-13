//! Photo cards: the thumbnail on every song, album, artist and playlist.
//!
//! Pictures are fetched and decoded on two low-priority threads, never the window's.
//! Only what's on screen is asked for, the newest ask first (rows scrolled past are
//! dropped from the wait list), and decoded pictures are kept in memory only, in a
//! small cache that forgets the least recently drawn ones. Nothing is written to disk.
//!
//! Use: `art.poll()` once a frame, then `art.get(url, Size::Row)` where a row is drawn;
//! it returns `None` (draw a placeholder) until the picture has arrived.
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use egui::{ColorImage, TextureHandle, TextureOptions};

/// The song's video thumbnail (16:9, 320x180, no black bars), the same picture YouTube
/// shows on the video. Works for every song id, so the search results needn't carry it.
pub fn video_thumb(id: &str) -> String {
    format!("https://i.ytimg.com/vi/{id}/mqdefault.jpg")
}

/// The song's big thumbnail (480x360 with black bars top and bottom; drawn cropped to
/// 16:9 it is a sharp 480x270), for the watch page.
pub fn video_thumb_big(id: &str) -> String {
    format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg")
}

/// How big the picture is kept. Rows keep a small copy (a 2x-sharp 80x45 card),
/// grid cards the thumbnail as sent (320x180), the watch page a big one, an artist's
/// banner a wide one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Size {
    Row,
    Card,
    Big,
    Wide,
}

impl Size {
    /// Longest side in pixels after decoding.
    fn max_side(self) -> usize {
        match self {
            Size::Row => 160,
            Size::Card => 320,
            Size::Big => 480,
            Size::Wide => 960,
        }
    }
    /// How many of this size stay cached (a Row is ~57 KB, a Card ~230 KB, a Big
    /// ~690 KB, a Wide ~1.5 MB at most).
    fn keep(self) -> usize {
        match self {
            Size::Row => 96,
            Size::Card => 32,
            Size::Big => 4,
            Size::Wide => 1,
        }
    }
}

type Key = (String, Size);

enum Slot {
    Waiting,
    /// The picture and its average colour (for a page's tinted background).
    Ready(TextureHandle, egui::Color32),
    Failed(Instant),
}

/// A decoded picture and its average colour.
type Decoded = (ColorImage, egui::Color32);

/// Asks waiting for a worker: a stack, so the rows on screen now are fetched first.
#[derive(Default)]
struct Jobs {
    stack: VecDeque<Key>,
    in_flight: HashSet<Key>,
    closed: bool,
}

struct Wanted {
    jobs: Mutex<Jobs>,
    wake: Condvar,
}

/// The most asks kept waiting; older ones (rows scrolled past) are dropped.
const MAX_WAITING: usize = 48;

pub struct Art {
    slots: HashMap<Key, Slot>,
    /// Least recently drawn first, per size.
    used: HashMap<Size, VecDeque<String>>,
    wanted: Arc<Wanted>,
    done: Receiver<(Key, Option<Decoded>)>,
    ctx: egui::Context,
}

impl Drop for Art {
    fn drop(&mut self) {
        self.wanted.jobs.lock().unwrap().closed = true;
        self.wanted.wake.notify_all();
    }
}

impl Art {
    pub fn new(ctx: egui::Context) -> Art {
        let wanted = Arc::new(Wanted { jobs: Mutex::new(Jobs::default()), wake: Condvar::new() });
        let (tx, rx) = channel();
        let workers = if cfg!(test) { 0 } else { 2 };
        for n in 0..workers {
            let (w, tx, ctx) = (wanted.clone(), tx.clone(), ctx.clone());
            let _ = std::thread::Builder::new().name(format!("art{n}")).spawn(move || worker(w, tx, ctx));
        }
        Art { slots: HashMap::new(), used: HashMap::new(), wanted, done: rx, ctx }
    }

    /// Take in pictures the workers finished. Call once a frame, before drawing.
    pub fn poll(&mut self) {
        while let Ok((key, img)) = self.done.try_recv() {
            self.wanted.jobs.lock().unwrap().in_flight.remove(&key);
            let slot = match img {
                Some((img, avg)) => {
                    let name = format!("art:{}:{:?}", key.0, key.1);
                    Slot::Ready(self.ctx.load_texture(name, img, TextureOptions::LINEAR), avg)
                }
                None => Slot::Failed(Instant::now()),
            };
            // dropped from the cache while it was being fetched: don't keep it
            if self.slots.contains_key(&key) {
                self.slots.insert(key, slot);
            }
        }
    }

    /// The picture at `url`, if it has arrived; otherwise asks for it and returns None.
    pub fn get(&mut self, url: &str, size: Size) -> Option<TextureHandle> {
        if url.is_empty() {
            return None;
        }
        let key = (url.to_string(), size);
        self.touch(url, size);
        match self.slots.get(&key) {
            Some(Slot::Ready(t, _)) => return Some(t.clone()),
            Some(Slot::Failed(at)) if at.elapsed() < Duration::from_secs(90) => {
                self.ctx.request_repaint_after(Duration::from_secs(90).saturating_sub(at.elapsed()));
                return None;
            }
            _ => {}
        }
        let mut jobs = self.wanted.jobs.lock().unwrap();
        if jobs.in_flight.contains(&key) { return None; }
        let s = &mut jobs.stack;
        if s.back() == Some(&key) { return None; }
        self.slots.insert(key.clone(), Slot::Waiting);
        s.retain(|k| *k != key);
        s.push_back(key);
        while s.len() > MAX_WAITING {
            s.pop_front();
        }
        self.wanted.wake.notify_one();
        None
    }

    /// The average colour of a picture already here (asked for with `get`).
    pub fn tint(&self, url: &str, size: Size) -> Option<egui::Color32> {
        match self.slots.get(&(url.to_string(), size)) {
            Some(Slot::Ready(_, c)) => Some(*c),
            _ => None,
        }
    }

    /// Mark `url` as just drawn and forget the least recently drawn beyond the limit.
    fn touch(&mut self, url: &str, size: Size) {
        let used = self.used.entry(size).or_default();
        if used.back().map(String::as_str) == Some(url) {
            return; // drawn again this frame: the common case, keep it cheap
        }
        if let Some(i) = used.iter().position(|u| u == url) {
            used.remove(i);
        }
        used.push_back(url.to_string());
        while used.len() > size.keep() {
            if let Some(old) = used.pop_front() {
                self.slots.remove(&(old, size)); // frees the texture
            }
        }
    }
}

fn worker(w: Arc<Wanted>, tx: Sender<(Key, Option<Decoded>)>, ctx: egui::Context) {
    below_normal_priority();
    let Ok(client) = reqwest::blocking::Client::builder().timeout(Duration::from_secs(10)).build() else {
        return;
    };
    loop {
        let key = {
            let mut jobs = w.jobs.lock().unwrap();
            loop {
                if jobs.closed { return; }
                if let Some(k) = jobs.stack.pop_back() {
                    jobs.in_flight.insert(k.clone());
                    break k;
                }
                jobs = w.wake.wait(jobs).unwrap();
            }
        };
        let img = fetch(&client, &key.0).and_then(|b| decode(&b, key.1.max_side())).map(|i| {
            let avg = average(&i);
            (i, avg)
        });
        if tx.send((key, img)).is_err() {
            return; // the window closed
        }
        ctx.request_repaint();
    }
}

fn fetch(client: &reqwest::blocking::Client, url: &str) -> Option<Vec<u8>> {
    let r = client.get(url).send().ok()?.error_for_status().ok()?;
    Some(r.bytes().ok()?.to_vec())
}

/// The picture's average colour (every 7th pixel is plenty).
pub fn average(img: &ColorImage) -> egui::Color32 {
    let (mut s, mut n) = ([0u64; 3], 0u64);
    for p in img.pixels().iter().step_by(7) {
        s[0] += p.r() as u64;
        s[1] += p.g() as u64;
        s[2] += p.b() as u64;
        n += 1;
    }
    let n = n.max(1);
    egui::Color32::from_rgb((s[0] / n) as u8, (s[1] / n) as u8, (s[2] / n) as u8)
}

/// JPEG bytes -> a picture no bigger than `max_side`, area-averaged so it stays sharp.
pub fn decode(bytes: &[u8], max_side: usize) -> Option<ColorImage> {
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut d = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), opts);
    let rgb = d.decode().ok()?;
    let (w, h) = d.dimensions()?;
    if w == 0 || h == 0 || rgb.len() < w * h * 3 {
        return None;
    }
    let (rgb, w, h) = shrink(&rgb, w, h, max_side);
    Some(ColorImage::from_rgb([w, h], &rgb))
}

/// Shrink an RGB picture so its longest side is at most `max_side` (box average).
pub fn shrink(rgb: &[u8], w: usize, h: usize, max_side: usize) -> (Vec<u8>, usize, usize) {
    if w.max(h) <= max_side {
        return (rgb[..w * h * 3].to_vec(), w, h);
    }
    let (nw, nh) = if w >= h {
        (max_side, (h * max_side / w).max(1))
    } else {
        ((w * max_side / h).max(1), max_side)
    };
    let mut out = vec![0u8; nw * nh * 3];
    for y in 0..nh {
        let (y0, y1) = (y * h / nh, ((y + 1) * h / nh).max(y * h / nh + 1));
        for x in 0..nw {
            let (x0, x1) = (x * w / nw, ((x + 1) * w / nw).max(x * w / nw + 1));
            let mut sum = [0u32; 3];
            for sy in y0..y1 {
                let row = &rgb[(sy * w + x0) * 3..(sy * w + x1) * 3];
                for px in row.as_chunks::<3>().0 {
                    sum[0] += px[0] as u32;
                    sum[1] += px[1] as u32;
                    sum[2] += px[2] as u32;
                }
            }
            let n = ((y1 - y0) * (x1 - x0)) as u32;
            let o = (y * nw + x) * 3;
            out[o] = (sum[0] / n) as u8;
            out[o + 1] = (sum[1] / n) as u8;
            out[o + 2] = (sum[2] / n) as u8;
        }
    }
    (out, nw, nh)
}

/// Picture threads must never take time from a game: run them below normal priority.
fn below_normal_priority() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shrink_halves_and_averages() {
        // 4x2 picture: left half black, right half white -> 2x1: black, white
        let mut rgb = Vec::new();
        for _y in 0..2 {
            for x in 0..4 {
                let v = if x < 2 { 0 } else { 255 };
                rgb.extend_from_slice(&[v, v, v]);
            }
        }
        let (out, w, h) = shrink(&rgb, 4, 2, 2);
        assert_eq!((w, h), (2, 1));
        assert_eq!(out, vec![0, 0, 0, 255, 255, 255]);
    }

    #[test]
    fn shrink_keeps_small_pictures() {
        let rgb = vec![7u8; 3 * 3 * 3];
        let (out, w, h) = shrink(&rgb, 3, 3, 160);
        assert_eq!((w, h, out.len()), (3, 3, 27));
    }

    #[test]
    fn shrink_keeps_aspect() {
        let rgb = vec![0u8; 320 * 180 * 3];
        let (_, w, h) = shrink(&rgb, 320, 180, 160);
        assert_eq!((w, h), (160, 90));
    }

    #[test]
    fn bad_bytes_dont_decode() {
        assert!(decode(b"not a jpeg", 160).is_none());
    }
}
