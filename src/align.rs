//! Lining a song up with its music video, by ear.
//!
//! A YouTube Music song is an "art track": its own video is just the album cover. The
//! official music video is a different upload whose audio is the same recording, but
//! often with a cinematic intro, an outro or a skit in the middle. So the video window
//! decodes a little of both audio tracks (AAC, symphonia's decoder) into a loudness-
//! change envelope (50 per second), slides 10 s windows of the song along the video's
//! envelope, and keeps the best match of each window. Runs of windows with the same
//! offset become a map: from song second `s` on, show video second `s + offset`.
//! When too few windows match (a different edit, a live version), the caller shows the
//! song's own video (the cover) instead: a still picture beats a moving one out of step.
use symphonia::core::audio::{AudioBufferRef, Signal};
use symphonia::core::codecs::{CODEC_TYPE_AAC, CodecParameters, Decoder, DecoderOptions};
use symphonia::core::formats::Packet;

/// Envelope frames per second (20 ms: finer than lips can be seen to be out of step).
pub const RATE: f64 = 50.0;
/// Song window (seconds) matched as one piece, and the step between windows.
const WIN: f64 = 10.0;
const STEP: f64 = 5.0;
/// A window matches when it correlates at least this well at its offset on the map.
const MIN_R: f32 = 0.40;

/// From song second `.0` on, the video is `.1` seconds ahead of the song.
pub type Map = Vec<(f64, f64)>;

/// How the song lines up with the video.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Fit {
    pub map: Map,
    /// the share of the song's (non-silent) windows that matched
    pub share: f32,
    /// how clearly: a matched window's fit at its offset minus its best fit elsewhere
    pub margin: f32,
}

/// Video time for a song time.
pub fn video_time(map: &Map, t: f64) -> f64 {
    let off = map.iter().take_while(|(s, _)| *s <= t).last().or(map.first()).map_or(0.0, |m| m.1);
    t + off
}

/// The loudness envelope of some audio: `v[i]` is frame `t0 * RATE + i`.
#[derive(Default, Clone)]
pub struct Env {
    pub t0: f64,
    pub v: Vec<f32>,
}

/// Decodes AAC frames into an envelope.
pub struct Ear {
    dec: Box<dyn Decoder>,
    env: Env,
    /// the hop being summed: (sum of squares, samples)
    acc: (f64, usize),
    started: bool,
}

impl Ear {
    pub fn new(init: &crate::fmp4::AudioInit) -> Option<Ear> {
        let mut p = CodecParameters::new();
        p.for_codec(CODEC_TYPE_AAC).with_sample_rate(init.rate).with_extra_data(init.asc.clone().into_boxed_slice());
        let dec = symphonia::default::get_codecs().make(&p, &DecoderOptions::default()).ok()?;
        Some(Ear { dec, env: Env::default(), acc: (0.0, 0), started: false })
    }

    /// One AAC frame, shown at `pts` seconds (frames must come in order, no gaps).
    pub fn push(&mut self, pts: f64, data: &[u8]) {
        if !self.started {
            self.started = true;
            self.env.t0 = (pts * RATE).round() / RATE;
        }
        let Ok(buf) = self.dec.decode(&Packet::new_from_slice(0, 0, 0, data)) else { return };
        let AudioBufferRef::F32(b) = buf else { return };
        let rate = b.spec().rate.max(1) as f64;
        let hop = (rate / RATE).round() as usize;
        let chans = b.spec().channels.count().min(2);
        let l = b.chan(0);
        let r = if chans > 1 { b.chan(1) } else { b.chan(0) };
        for (a, c) in l.iter().zip(r) {
            let m = (a + c) as f64 * 0.5;
            self.acc.0 += m * m;
            self.acc.1 += 1;
            if self.acc.1 >= hop {
                self.env.v.push((self.acc.0 / hop as f64 + 1e-9).log10() as f32);
                self.acc = (0.0, 0);
            }
        }
    }

    /// The onset envelope so far: how much louder each frame got (rises only).
    pub fn envelope(&self) -> Env {
        let v = &self.env.v;
        let mut out = Vec::with_capacity(v.len());
        out.push(0.0);
        for w in v.windows(2) {
            out.push((w[1] - w[0]).max(0.0));
        }
        Env { t0: self.env.t0, v: out }
    }
}

/// Match the song against the video, trying offsets (video minus song) from `lo` to
/// `hi` seconds. Returns the map, the share of (non-silent) windows that matched, and
/// how clearly they matched (on average, how much better each matched window fits its
/// offset on the map than any offset 0.5 s or more away from it).
///
/// Songs repeat themselves (a chorus, a 4-bar loop), so one window alone often fits
/// several offsets. Each window scores every offset; the map is then the path through
/// the windows that scores best overall when every change of offset costs `CHANGE`:
/// an offset changes only where the song clearly moved (a skit, a cut).
pub fn align(song: &Env, video: &Env, lo: f64, hi: f64) -> Option<Fit> {
    const CHANGE: f32 = 0.8;
    let w = (WIN * RATE) as usize;
    let step = (STEP * RATE) as usize;
    if song.v.len() < w || video.v.len() < w {
        return None;
    }
    // prefix sums of the video for each segment's mean and spread in O(1)
    let mut s1 = vec![0f64; video.v.len() + 1];
    let mut s2 = vec![0f64; video.v.len() + 1];
    for (i, &x) in video.v.iter().enumerate() {
        s1[i + 1] = s1[i] + x as f64;
        s2[i + 1] = s2[i] + (x as f64) * (x as f64);
    }
    let song_f0 = (song.t0 * RATE).round() as i64;
    let video_f0 = (video.t0 * RATE).round() as i64;
    let (lo_f, hi_f) = ((lo * RATE).floor() as i64, (hi * RATE).ceil() as i64);
    let nl = (hi_f - lo_f + 1).max(0) as usize;
    // every loud window's score at every offset: (window centre, scores)
    let mut wins: Vec<(f64, Vec<f32>)> = Vec::new();
    let mut a = 0usize;
    while a + w <= song.v.len() {
        let seg = &song.v[a..a + w];
        let mean = seg.iter().sum::<f32>() / w as f32;
        let s: Vec<f32> = seg.iter().map(|x| x - mean).collect();
        let norm = s.iter().map(|x| x * x).sum::<f32>().sqrt();
        let at = (song_f0 + a as i64) as f64 / RATE + WIN / 2.0;
        let fa = song_f0 + a as i64;
        a += step;
        if norm < 0.5 {
            continue; // quiet: nothing to match on
        }
        let mut scores = vec![0f32; nl];
        for (k, lag) in (lo_f..=hi_f).enumerate() {
            let vi = fa + lag - video_f0;
            if vi < 0 || vi as usize + w > video.v.len() {
                continue;
            }
            let vi = vi as usize;
            let dot: f32 = s.iter().zip(&video.v[vi..vi + w]).map(|(x, y)| x * y).sum();
            let sum = s1[vi + w] - s1[vi];
            let var = (s2[vi + w] - s2[vi]) - sum * sum / w as f64;
            if var > 1e-9 {
                scores[k] = dot / (norm * var.sqrt() as f32);
            }
        }
        wins.push((at, scores));
    }
    if wins.is_empty() {
        return None;
    }
    // candidate offsets: each window's few best peaks (0.5 s apart)
    let mut cands: Vec<usize> = Vec::new();
    for (_, sc) in &wins {
        let mut idx: Vec<usize> = (0..nl).filter(|&k| sc[k] >= 0.3 && (k == 0 || sc[k] >= sc[k - 1]) && (k + 1 == nl || sc[k] >= sc[k + 1])).collect();
        idx.sort_by(|&x, &y| sc[y].total_cmp(&sc[x]));
        let mut took: Vec<usize> = Vec::new();
        for k in idx {
            if took.iter().all(|&t| t.abs_diff(k) > (RATE / 2.0) as usize) {
                took.push(k);
                if took.len() == 4 {
                    break;
                }
            }
        }
        for k in took {
            if cands.iter().all(|&c| c.abs_diff(k) > 2) {
                cands.push(k);
            }
        }
    }
    if cands.is_empty() {
        return Some(Fit::default());
    }
    // a window's score for an offset: the best within a frame of it
    let fit = |sc: &[f32], k: usize| sc[k.saturating_sub(2)..(k + 3).min(nl)].iter().copied().fold(f32::MIN, f32::max);
    // Viterbi: best[c] = best path score ending in candidate c
    let n = cands.len();
    let mut best: Vec<f32> = cands.iter().map(|&k| fit(&wins[0].1, k)).collect();
    let mut back: Vec<Vec<usize>> = Vec::with_capacity(wins.len());
    back.push((0..n).collect());
    for (_, sc) in &wins[1..] {
        let top = (0..n).max_by(|&x, &y| best[x].total_cmp(&best[y])).unwrap_or(0);
        let mut next = vec![0f32; n];
        let mut from = vec![0usize; n];
        for c in 0..n {
            let (stay, switch) = (best[c], best[top] - CHANGE);
            (next[c], from[c]) = if stay >= switch { (stay, c) } else { (switch, top) };
            next[c] += fit(sc, cands[c]);
        }
        best = next;
        back.push(from);
    }
    let mut c = (0..n).max_by(|&x, &y| best[x].total_cmp(&best[y])).unwrap_or(0);
    let mut path = vec![0usize; wins.len()];
    for i in (0..wins.len()).rev() {
        path[i] = c;
        c = back[i][c];
    }
    #[cfg(test)]
    if std::env::var_os("SIEGE_MUSIC_ALIGN").is_some() {
        for (i, (at, sc)) in wins.iter().enumerate() {
            let k = cands[path[i]];
            println!("  window {at:6.1}s path lag {:7.2}s r {:.2}", (lo_f + k as i64) as f64 / RATE, fit(sc, k));
        }
    }
    // runs of one offset; a window on the path matched if it fits well there
    let matched: Vec<f32> = wins
        .iter()
        .zip(&path)
        .filter(|(w, c)| fit(&w.1, cands[**c]) >= MIN_R)
        .map(|((_, sc), c)| {
            let k = cands[*c];
            let away = (RATE / 2.0) as usize;
            let other = sc.iter().enumerate().filter(|(j, _)| j.abs_diff(k) >= away).map(|(_, &r)| r).fold(f32::MIN, f32::max);
            fit(sc, k) - other.max(0.0)
        })
        .collect();
    let share = matched.len() as f32 / wins.len() as f32;
    let margin = if matched.is_empty() { 0.0 } else { matched.iter().sum::<f32>() / matched.len() as f32 };
    let mut map: Map = Vec::new();
    let mut i = 0;
    while i < wins.len() {
        let mut j = i;
        while j + 1 < wins.len() && path[j + 1] == path[i] {
            j += 1;
        }
        // the run's offset, a little finer than a frame: the peak of a parabola through
        // the summed scores around it
        let k = cands[path[i]];
        let sum = |k: usize| wins[i..=j].iter().map(|(_, sc)| sc[k]).sum::<f32>() as f64;
        let k = (k.saturating_sub(2)..(k + 3).min(nl)).max_by(|&x, &y| sum(x).total_cmp(&sum(y))).unwrap_or(k);
        let mut lag = (lo_f + k as i64) as f64;
        if k > 0 && k + 1 < nl {
            let (y0, y1, y2) = (sum(k - 1), sum(k), sum(k + 1));
            let d = y0 - 2.0 * y1 + y2;
            if d.abs() > 1e-9 {
                lag += (0.5 * (y0 - y2) / d).clamp(-0.5, 0.5);
            }
        }
        let lag = lag / RATE;
        match map.last() {
            None => map.push((0.0, lag)),
            Some(&(_, prev)) => map.push((switch_at(song, video, wins[i - 1].0, wins[i].0, prev, lag), lag)),
        }
        i = j + 1;
    }
    Some(Fit { map, share, margin })
}

/// Where between song seconds `from` and `to` the offset changes from `a` to `b`: the
/// split that makes the song fit the video best on both sides.
fn switch_at(song: &Env, video: &Env, from: f64, to: f64, a: f64, b: f64) -> f64 {
    let f = |t: f64| (t * RATE).round() as i64;
    let at = |e: &Env, fr: i64| -> f32 {
        let i = fr - f(e.t0);
        if i < 0 { 0.0 } else { e.v.get(i as usize).copied().unwrap_or(0.0) }
    };
    let (fa, fb) = (f(from), f(to));
    if fb <= fa {
        return from;
    }
    let (la, lb) = ((a * RATE).round() as i64, (b * RATE).round() as i64);
    // score(split) = sum before of song*video(a) + sum after of song*video(b)
    let n = (fb - fa) as usize;
    let mut pa = vec![0f64; n + 1];
    let mut pb = vec![0f64; n + 1];
    for k in 0..n {
        let fr = fa + k as i64;
        let s = at(song, fr) as f64;
        pa[k + 1] = pa[k] + s * at(video, fr + la) as f64;
        pb[k + 1] = pb[k] + s * at(video, fr + lb) as f64;
    }
    let best = (0..=n).max_by(|&x, &y| (pa[x] + pb[n] - pb[x]).total_cmp(&(pa[y] + pb[n] - pb[y]))).unwrap_or(0);
    (fa + best as i64) as f64 / RATE
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A made-up onset envelope: random-ish beats, the same for the same seed.
    fn beats(n: usize, seed: u64) -> Vec<f32> {
        let mut x = seed;
        (0..n)
            .map(|_| {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let r = (x >> 33) as f32 / (1u64 << 31) as f32;
                if r > 0.85 { r } else { 0.0 }
            })
            .collect()
    }

    #[test]
    fn finds_an_intro() {
        // the video: 25 s of something else, then the song
        let song = beats(150 * 50, 1);
        let mut v = beats(25 * 50, 99);
        v.extend_from_slice(&song);
        v.extend(beats(10 * 50, 7));
        let Fit { map, share, margin } = align(&Env { t0: 0.0, v: song }, &Env { t0: 0.0, v }, -10.0, 50.0).unwrap();
        assert!(margin > 0.5, "{margin}");
        assert!(share > 0.9, "{share}");
        assert_eq!(map.len(), 1, "{map:?}");
        assert!((map[0].1 - 25.0).abs() < 0.03, "{map:?}");
        assert!((video_time(&map, 10.0) - 35.0).abs() < 0.03);
    }

    #[test]
    fn finds_a_skit_in_the_middle() {
        // the video: the song's first 60 s, a 12 s skit, the rest of the song
        let song = beats(140 * 50, 3);
        let mut v = song[..60 * 50].to_vec();
        v.extend(beats(12 * 50, 42));
        v.extend_from_slice(&song[60 * 50..]);
        let Fit { map, share, .. } = align(&Env { t0: 0.0, v: song }, &Env { t0: 0.0, v }, -5.0, 30.0).unwrap();
        assert!(share > 0.8, "{share}");
        assert_eq!(map.len(), 2, "{map:?}");
        assert!(map[0].1.abs() < 0.03 && (map[1].1 - 12.0).abs() < 0.03, "{map:?}");
        assert!((map[1].0 - 60.0).abs() < 0.5, "switch at {}", map[1].0);
        assert!((video_time(&map, 30.0) - 30.0).abs() < 0.03);
        assert!((video_time(&map, 90.0) - 102.0).abs() < 0.03);
    }

    #[test]
    fn a_different_song_does_not_match() {
        let song = beats(120 * 50, 5);
        let v = beats(150 * 50, 6);
        let share = align(&Env { t0: 0.0, v: song }, &Env { t0: 0.0, v }, -10.0, 40.0).unwrap().share;
        assert!(share < 0.3, "{share}");
    }

    /// Real audio: `SIEGE_MUSIC_ALIGN="<song audio url> <video audio url>" cargo test
    /// --release align_live -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn align_live() {
        let urls = std::env::var("SIEGE_MUSIC_ALIGN").unwrap();
        let (su, vu) = urls.split_once(' ').unwrap();
        let http = reqwest::blocking::Client::new();
        let t = std::time::Instant::now();
        let get = |u: &str| http.get(u).header("Range", "bytes=0-4000000").send().unwrap().bytes().unwrap().to_vec();
        let (sb, vb) = std::thread::scope(|s| {
            let a = s.spawn(|| get(su));
            let b = s.spawn(|| get(vu));
            (a.join().unwrap(), b.join().unwrap())
        });
        println!("fetch {} + {} bytes: {:?}", sb.len(), vb.len(), t.elapsed());
        let t = std::time::Instant::now();
        let env = |b: &[u8]| {
            let (init, frags) = crate::fmp4::parse_audio_header(b).unwrap();
            let mut ear = Ear::new(&init).unwrap();
            for f in &frags {
                let fb = &b[f.offset as usize..(f.offset + f.size as u64) as usize];
                for s in crate::fmp4::frag_table(init.timescale, fb).unwrap() {
                    ear.push(s.pts, &fb[s.pos..s.pos + s.size]);
                }
            }
            println!("  {init:?}: {} frames", ear.env.v.len());
            ear.envelope()
        };
        let (se, ve) = (env(&sb), env(&vb));
        println!("decode: {:?}", t.elapsed());
        let t = std::time::Instant::now();
        let d = (ve.v.len() as f64 - se.v.len() as f64) / RATE;
        let (lo, hi) = (d.min(0.0) - 15.0, d.max(0.0) + 15.0);
        let r = align(&se, &ve, lo, hi);
        println!("align: {:?} -> {r:?}", t.elapsed());
        // the first look: the song's first 30 s
        let cut = |e: &Env, secs: f64| Env { t0: e.t0, v: e.v[..((secs * RATE) as usize).min(e.v.len())].to_vec() };
        let r = align(&cut(&se, 30.0), &cut(&ve, 30.0 + hi), lo, hi);
        println!("first look -> {r:?}");
    }

    #[test]
    fn video_time_before_the_first_entry_uses_it() {
        let map = vec![(0.0, 2.0), (50.0, 5.0)];
        assert_eq!(video_time(&map, -1.0), 1.0);
        assert_eq!(video_time(&map, 49.0), 51.0);
        assert_eq!(video_time(&map, 50.0), 55.0);
        assert_eq!(video_time(&Vec::new(), 7.0), 7.0);
    }
}
