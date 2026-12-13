//! Hidden test modes, run against the real window (placed off-screen, volume 0):
//!
//! * `--selftest <query>`: search, play the 6th result (not fetched ahead) 20 s with the
//!   equalizer on, skip to the next, seek
//!   past what has arrived, seek near the end and let it run into the next song
//!   (preloaded, gapless), download the top result and play it from the file, then print
//!   one JSON line of timings, memory and CPU.
//! * `--bench idle <secs> [view]` / `--bench play <secs> <query>`: print `ready` when idle /
//!   when the first song sounds, then exit after `secs` (for an outside meter).
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What the test drives the player with.
pub enum Auto {
    Search(String),
    PlayFirst,
    /// Play the result at this index (one that wasn't fetched ahead: a cold start).
    PlayAt(usize),
    /// Equalizer on with a preset that touches every band.
    EqOn,
    /// Open a view by name (home, explore, search:<query>, videos:<query>).
    Show(String),
    Next,
    /// Seek to this fraction of the song.
    SeekFrac(f64),
    /// Seek to this many seconds before the end.
    SeekEnd(f64),
    /// Download the first search result (into a temp folder).
    DownloadFirst,
    /// Play the first downloaded song from its file.
    PlayDownloaded,
    /// Scroll the page at this many points a second (0: stop), like a wheel held down.
    Scroll(f32),
    /// Minimize the window.
    Minimize,
    Quit,
}

/// What the player shows the test, refreshed every frame.
#[derive(Clone, Default)]
pub struct Probe {
    pub frames: u64,
    pub results: usize,
    pub queue: usize,
    pub token: u64,
    pub now_title: String,
    pub sounding: bool,
    pub pos: f64,
    pub dur: f64,
    pub preloaded: bool,
    pub status: String,
    /// (token, click->first sound ms, resolve ms, first piece ms)
    pub starts: Vec<(u64, u64, u64, u64)>,
    /// tokens that took over gaplessly
    pub advanced: Vec<u64>,
    pub gap_frames: u64,
    pub underrun_frames: u64,
    pub max_frame_ms: f64,
    pub tiles: u64,
    pub downloaded: usize,
    pub download_failed: usize,
    /// listen together: the song, playing, and `pos` read at `pos_ms` (Unix ms)
    pub now_id: String,
    pub playing: bool,
    pub pos_ms: u64,
    pub friends: usize,
}

pub type Shared = Arc<Mutex<Probe>>;

/// Test runs: how long each whole paint took (interface, triangles, pixels, present), ms.
pub static PAINTS: Mutex<Vec<f32>> = Mutex::new(Vec::new());
/// ...and its parts: (interface, triangles) ms; the rest is pixels + present.
pub static PARTS: Mutex<Vec<(f32, f32, f32, f32)>> = Mutex::new(Vec::new());

/// A scroll test is running (the debug log skips its per-frame lines).
pub static SCROLLING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn scrolling() -> bool {
    SCROLLING.load(std::sync::atomic::Ordering::Relaxed)
}

/// Note one paint's time (test runs only).
pub fn painted(ms: f32, ui_ms: f32, tess_ms: f32) {
    if LOG.load(std::sync::atomic::Ordering::Relaxed) {
        let mut p = PAINTS.lock().unwrap();
        if p.len() < 100_000 {
            p.push(ms);
            let us = |a: &std::sync::atomic::AtomicU64| a.load(std::sync::atomic::Ordering::Relaxed) as f32 / 1000.0;
            PARTS.lock().unwrap().push((ui_ms, tess_ms, us(&crate::raster::PREP_US), us(&crate::raster::DRAW_US)));
        }
    }
}

/// Test runs only (`SIEGE_MUSIC_TEST_INPUT=<file>`): clicks typed into that file reach the
/// window as if from the mouse, without moving the real one (so a covered or background
/// test window can be driven). One command per line, in physical client pixels:
/// `click x y`, `rclick x y`, `drag x0 y0 x1 y1`, `scroll x y dy`, `text <chars>`,
/// `key <Name>` (an egui key name, e.g. Enter, Escape, Space).
/// Lines are taken as they are added; the file is read from where it was last read.
pub fn injected(ppp: f32) -> Option<Vec<egui::Event>> {
    use std::collections::VecDeque;
    struct Inj {
        path: std::path::PathBuf,
        read: u64,
        steps: VecDeque<Vec<egui::Event>>,
    }
    static INJ: Mutex<Option<Inj>> = Mutex::new(None);
    let mut g = INJ.lock().unwrap();
    if g.is_none() {
        let path = std::path::PathBuf::from(std::env::var_os("SIEGE_MUSIC_TEST_INPUT")?);
        let read = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        *g = Some(Inj { path, read, steps: VecDeque::new() });
    }
    let inj = g.as_mut()?;
    if let Ok(all) = std::fs::read(&inj.path)
        && all.len() as u64 > inj.read
    {
        let new = String::from_utf8_lossy(&all[inj.read as usize..]).to_string();
        let done = new.rfind('\n').map(|i| i + 1).unwrap_or(0);
        inj.read += done as u64;
        for line in new[..done].lines() {
            let mut w = line.split_whitespace();
            let cmd = w.next().unwrap_or("");
            let rest: Vec<&str> = w.collect();
            let n: Vec<f32> = rest.iter().filter_map(|s| s.parse().ok()).collect();
            let p = |i: usize| egui::pos2(n.get(i).copied().unwrap_or(0.0) / ppp, n.get(i + 1).copied().unwrap_or(0.0) / ppp);
            let mv = |at: egui::Pos2| egui::Event::PointerMoved(at);
            let btn = |at: egui::Pos2, button, pressed| egui::Event::PointerButton { pos: at, button, pressed, modifiers: Default::default() };
            match cmd {
                "click" | "rclick" => {
                    let b = if cmd == "click" { egui::PointerButton::Primary } else { egui::PointerButton::Secondary };
                    inj.steps.extend([vec![mv(p(0))], vec![btn(p(0), b, true)], vec![btn(p(0), b, false)], vec![]]);
                }
                "drag" => {
                    let (a, b) = (p(0), p(2));
                    inj.steps.extend([vec![mv(a)], vec![btn(a, egui::PointerButton::Primary, true)]]);
                    for k in 1..=10 {
                        inj.steps.push_back(vec![mv(a + (b - a) * (k as f32 / 10.0))]);
                    }
                    inj.steps.extend([vec![btn(b, egui::PointerButton::Primary, false)], vec![]]);
                }
                "scroll" => {
                    let dy = n.get(2).copied().unwrap_or(0.0) / ppp;
                    inj.steps.extend([vec![mv(p(0))], vec![egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: egui::vec2(0.0, dy), modifiers: Default::default(), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel }]]);
                }
                "text" => inj.steps.push_back(vec![egui::Event::Text(rest.join(" "))]),
                "key" => {
                    if let Some(k) = rest.first().and_then(|s| egui::Key::from_name(s)) {
                        let ev = |pressed| egui::Event::Key { key: k, physical_key: None, pressed, repeat: false, modifiers: Default::default() };
                        inj.steps.extend([vec![ev(true)], vec![ev(false)]]);
                    }
                }
                _ => {}
            }
        }
    }
    Some(inj.steps.pop_front().unwrap_or_default())
}

/// Test runs write a debug log to %TEMP%\siege-music-debug.log; normal runs write nothing.
pub static LOG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn log(s: &str) {
    if !LOG.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(std::env::temp_dir().join("siege-music-debug.log")) {
        let _ = writeln!(f, "{s}");
    }
}

pub fn private_mb() -> f64 {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS_EX::default();
    unsafe {
        let _ = GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS,
            size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        );
    }
    c.PrivateUsage as f64 / 1048576.0
}

pub fn cpu_secs() -> f64 {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let (mut a, mut b, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe {
        let _ = GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u);
    }
    let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as f64 / 1e7;
    t(k) + t(u)
}

fn r1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

struct Driver {
    probe: Shared,
    tx: Sender<Auto>,
    wake: Box<dyn Fn() + Send>,
}

impl Driver {
    fn get(&self) -> Probe {
        self.probe.lock().unwrap().clone()
    }
    fn send(&self, a: Auto) {
        let _ = self.tx.send(a);
        (self.wake)();
    }
    /// Wait (polling the probe every 50 ms) until `ok`, at most `secs`.
    fn wait(&self, secs: f64, ok: impl Fn(&Probe) -> bool) -> Option<f64> {
        let t0 = Instant::now();
        while t0.elapsed().as_secs_f64() < secs {
            if ok(&self.get()) {
                return Some(t0.elapsed().as_secs_f64() * 1000.0);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        None
    }
    /// Have the window run a frame now, so the probe is current.
    fn fresh(&self) {
        let f = self.get().frames;
        self.send(Auto::Scroll(0.0));
        self.wait(1.0, |p| p.frames > f);
    }

    fn cpu_over(&self, secs: f64) -> f64 {
        let (c0, t0) = (cpu_secs(), Instant::now());
        std::thread::sleep(Duration::from_secs_f64(secs));
        100.0 * (cpu_secs() - c0) / t0.elapsed().as_secs_f64()
    }
    fn start_for(&self, token: u64) -> Option<(u64, u64, u64, u64)> {
        self.get().starts.iter().find(|s| s.0 == token).copied()
    }
}

fn out(json: String) {
    println!("{json}");
    let _ = std::fs::write(std::env::temp_dir().join("siege-music-selftest.json"), &json);
}

pub fn spawn(mode: Vec<String>, probe: Shared, tx: Sender<Auto>, wake: impl Fn() + Send + 'static) {
    let d = Driver { probe, tx, wake: Box::new(wake) };
    std::thread::spawn(move || {
        let started = Instant::now();
        let up = d.wait(30.0, |p| p.frames > 0);
        match mode.first().map(String::as_str) {
            Some("--bench") => bench(&d, &mode),
            _ => selftest(&d, mode.get(1).cloned().unwrap_or_else(|| "daft punk".into()), started, up),
        }
        d.send(Auto::Quit);
        std::thread::sleep(Duration::from_secs(3));
        std::process::exit(0);
    });
}

/// `--bench scroll <secs> <view> [points/s]`: open the view, let it fill, then scroll it
/// for `secs` and print the paint times (p50 / p99 / max ms), frames and CPU.
fn scroll_bench(d: &Driver, mode: &[String]) {
    let secs: f64 = mode.get(2).and_then(|s| s.parse().ok()).unwrap_or(6.0);
    let speed: f32 = mode.get(4).and_then(|s| s.parse().ok()).unwrap_or(1500.0);
    if let Some(v) = mode.get(3) {
        d.send(Auto::Show(v.clone()));
    }
    std::thread::sleep(Duration::from_secs(10)); // the page and its pictures arrive
    let idle_cpu = d.cpu_over(3.0);
    PAINTS.lock().unwrap().clear();
    PARTS.lock().unwrap().clear();
    let (c0, t0, f0) = (cpu_secs(), Instant::now(), d.get().frames);
    SCROLLING.store(true, std::sync::atomic::Ordering::Relaxed);
    d.send(Auto::Scroll(speed));
    std::thread::sleep(Duration::from_secs_f64(secs));
    d.send(Auto::Scroll(0.0));
    SCROLLING.store(false, std::sync::atomic::Ordering::Relaxed);
    let el = t0.elapsed().as_secs_f64();
    let cpu = 100.0 * (cpu_secs() - c0) / el;
    let frames = d.get().frames - f0;
    let mut p = PAINTS.lock().unwrap().clone();
    p.sort_by(|a, b| a.total_cmp(b));
    let q = |f: f64| p.get(((p.len() as f64 - 1.0) * f).round() as usize).copied().unwrap_or(-1.0);
    let parts = PARTS.lock().unwrap().clone();
    let med = |mut v: Vec<f32>| {
        v.sort_by(|a, b| a.total_cmp(b));
        v.get(v.len() / 2).copied().unwrap_or(-1.0)
    };
    let (ui_p50, tess_p50) = (med(parts.iter().map(|x| x.0).collect()), med(parts.iter().map(|x| x.1).collect()));
    let (prep_p50, draw_p50) = (med(parts.iter().map(|x| x.2).collect()), med(parts.iter().map(|x| x.3).collect()));
    std::thread::sleep(Duration::from_secs(2));
    let after_cpu = d.cpu_over(3.0);
    let line = format!(
        "{{\"view\":{:?},\"scroll_s\":{secs},\"frames\":{frames},\"fps\":{:.1},\"paint_p50_ms\":{:.2},\"paint_p99_ms\":{:.2},\"paint_max_ms\":{:.2},\"ui_p50_ms\":{ui_p50:.2},\"tess_p50_ms\":{tess_p50:.2},\"prep_p50_ms\":{prep_p50:.2},\"draw_p50_ms\":{draw_p50:.2},\"scroll_cpu_pct\":{:.1},\"idle_cpu_before_pct\":{:.2},\"idle_cpu_after_pct\":{:.2},\"private_mb\":{:.1}}}",
        mode.get(3).cloned().unwrap_or_default(),
        frames as f64 / el,
        q(0.5),
        q(0.99),
        p.last().copied().unwrap_or(-1.0),
        cpu,
        idle_cpu,
        after_cpu,
        private_mb()
    );
    println!("{line}");
    let _ = std::fs::write(std::env::temp_dir().join("siege-music-scroll.json"), &line);
}

/// What asked for each frame (test runs only): "file:line" -> frames.
static CAUSES: Mutex<Option<std::collections::HashMap<String, u32>>> = Mutex::new(None);

pub fn causes(c: &[egui::RepaintCause]) {
    if !LOG.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let mut m = CAUSES.lock().unwrap();
    let m = m.get_or_insert_with(Default::default);
    for c in c {
        let f = c.file.rsplit(['/', '\\']).next().unwrap_or(c.file);
        *m.entry(format!("{f}:{}", c.line)).or_default() += 1;
    }
}

/// Each thread's CPU seconds so far, by name (test runs).
fn thread_secs() -> std::collections::HashMap<String, f64> {
    use windows::Win32::Foundation::{CloseHandle, FILETIME};
    use windows::Win32::System::Diagnostics::ToolHelp::*;
    use windows::Win32::System::Threading::*;
    let mut out = std::collections::HashMap::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) else { return out };
        let mut te = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
        let me = GetCurrentProcessId();
        let mut ok = Thread32First(snap, &mut te).is_ok();
        while ok {
            if te.th32OwnerProcessID == me
                && let Ok(h) = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, false, te.th32ThreadID)
            {
                let (mut a, mut b, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
                let _ = GetThreadTimes(h, &mut a, &mut b, &mut k, &mut u);
                let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as f64 / 1e7;
                let name = GetThreadDescription(h).ok().and_then(|p| p.to_string().ok()).filter(|s| !s.is_empty()).unwrap_or_else(|| format!("#{}", te.th32ThreadID));
                *out.entry(name).or_insert(0.0) += t(k) + t(u);
                let _ = CloseHandle(h);
            }
            ok = Thread32Next(snap, &mut te).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

/// `--bench cpu <secs> <view> [query]`: play a song, show the view, let it settle, then
/// print the CPU it takes to keep playing with the window up (frames, tiles, paint ms).
fn cpu_bench(d: &Driver, mode: &[String]) {
    let secs: f64 = mode.get(2).and_then(|s| s.parse().ok()).unwrap_or(60.0);
    let idle = mode.get(1).map(String::as_str) == Some("idle");
    if idle {
        // the selftest's idle: just started, on Home (or the view named)
        std::thread::sleep(Duration::from_secs(3));
        if let Some(v) = mode.get(3) {
            d.send(Auto::Show(v.clone()));
            std::thread::sleep(Duration::from_secs(2));
        }
    } else {
        let q = mode.get(4).cloned().unwrap_or_else(|| "daft punk".into());
        d.send(Auto::Search(q));
        d.wait(20.0, |p| p.results > 0);
        d.send(Auto::PlayFirst);
        d.wait(30.0, |p| p.sounding);
        match mode.get(3).map(String::as_str) {
            Some("min") => d.send(Auto::Minimize),
            Some(v) => d.send(Auto::Show(v.to_string())),
            None => {}
        }
        std::thread::sleep(Duration::from_secs(12)); // the page and its pictures arrive
    }
    PAINTS.lock().unwrap().clear();
    PARTS.lock().unwrap().clear();
    let (f0, t0) = (d.get().frames, d.get().tiles);
    *CAUSES.lock().unwrap() = None;
    let th0 = thread_secs();
    let cpu = d.cpu_over(secs);
    let mut th: Vec<(String, f64)> = thread_secs().into_iter().map(|(k, v)| { let d0 = th0.get(&k).copied().unwrap_or(0.0); (k, 100.0 * (v - d0) / secs) }).filter(|x| x.1 > 0.005).collect();
    th.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut ca: Vec<(String, u32)> = CAUSES.lock().unwrap().take().unwrap_or_default().into_iter().collect();
    ca.sort_by_key(|a| std::cmp::Reverse(a.1));
    ca.truncate(10);
    let parts = PARTS.lock().unwrap().clone();
    let med = |mut v: Vec<f32>| {
        v.sort_by(|a, b| a.total_cmp(b));
        v.get(v.len() / 2).copied().unwrap_or(-1.0)
    };
    let pm = (med(parts.iter().map(|x| x.0).collect()), med(parts.iter().map(|x| x.1).collect()), med(parts.iter().map(|x| x.2).collect()), med(parts.iter().map(|x| x.3).collect()));
    let _ = std::fs::write(std::env::temp_dir().join("siege-music-cpu-detail.txt"), format!("threads {th:.3?}\ncauses {ca:?}\nui/tess/prep/draw p50 ms {pm:.2?}\n"));
    let p = PAINTS.lock().unwrap().clone();
    let line = format!(
        "{{\"view\":{:?},\"secs\":{secs},\"playing_cpu_pct\":{cpu:.2},\"frames\":{},\"tiles\":{},\"paint_ms_total\":{:.1},\"paint_max_ms\":{:.2},\"private_mb\":{:.1},\"heap_mb\":{:.1},\"regions\":{}}}",
        mode.get(3).cloned().unwrap_or_default(),
        d.get().frames - f0,
        d.get().tiles - t0,
        p.iter().sum::<f32>(),
        p.iter().cloned().fold(0.0f32, f32::max),
        private_mb(),
        crate::mem::live_mb(),
        crate::mem::regions()
    );
    println!("{line}");
    let _ = std::fs::write(std::env::temp_dir().join("siege-music-cpu.json"), &line);
}

fn bench(d: &Driver, mode: &[String]) {
    if mode.get(1).map(String::as_str) == Some("scroll") {
        return scroll_bench(d, mode);
    }
    if matches!(mode.get(1).map(String::as_str), Some("cpu" | "idle")) {
        return cpu_bench(d, mode);
    }
    let secs: f64 = mode.get(2).and_then(|s| s.parse().ok()).unwrap_or(40.0);
    if mode.get(1).map(String::as_str) == Some("play") {
        let q = mode.get(3).cloned().unwrap_or_else(|| "daft punk".into());
        d.send(Auto::Search(q));
        d.wait(20.0, |p| p.results > 0);
        d.send(Auto::PlayFirst);
        d.wait(30.0, |p| p.sounding);
        let p = d.get();
        let ms = p.starts.last().map(|s| s.1).unwrap_or(0);
        println!("ready click_to_sound_ms={ms}");
        if let Some(v) = mode.get(4) {
            d.send(Auto::Show(v.clone()));
        }
    } else {
        if let Some(v) = mode.get(3) {
            d.send(Auto::Show(v.clone()));
        }
        println!("ready");
    }
    // scripted actions, e.g. SIEGE_MUSIC_TEST_ACTS="15:seek=0.5,25:next" (seconds after ready)
    let t0 = Instant::now();
    let mut acts: Vec<(f64, String)> = std::env::var("SIEGE_MUSIC_TEST_ACTS")
        .unwrap_or_default()
        .split(',')
        .filter_map(|a| a.split_once(':').and_then(|(t, w)| Some((t.parse().ok()?, w.to_string()))))
        .collect();
    acts.sort_by(|a, b| a.0.total_cmp(&b.0));
    for (at, what) in acts {
        std::thread::sleep(Duration::from_secs_f64((at - t0.elapsed().as_secs_f64()).max(0.0)));
        let p = d.get();
        println!("act {what} at {at} (was {} {:.1})", p.now_id, p.pos);
        match what.split_once('=') {
            Some(("seek", f)) => d.send(Auto::SeekFrac(f.parse().unwrap_or(0.5))),
            _ if what == "next" => d.send(Auto::Next),
            _ => {}
        }
    }
    std::thread::sleep(Duration::from_secs_f64((secs - t0.elapsed().as_secs_f64()).max(0.0)));
    d.fresh();
    let p = d.get();
    println!("end now_id={} playing={} pos={:.3} pos_ms={} friends={}", p.now_id, p.playing, p.pos, p.pos_ms, p.friends);
}

fn selftest(d: &Driver, query: String, started: Instant, up: Option<f64>) {
    let mut j: Vec<(String, String)> = Vec::new();
    let mut put = |k: &str, v: String| j.push((k.to_string(), v));
    put("window_up_ms", format!("{:.0}", up.unwrap_or(-1.0)));
    std::thread::sleep(Duration::from_secs(3));
    put("idle_private_mb", format!("{:.1}", private_mb()));
    put("idle_heap_mb", format!("{:.1}", crate::mem::live_mb()));
    put("idle_regions", crate::mem::regions());
    let at = crate::raster::ATLAS.load(std::sync::atomic::Ordering::Relaxed);
    put("idle_textures", format!("\"{:.1} MB, text atlas {}x{}\"", crate::raster::TEX_BYTES.load(std::sync::atomic::Ordering::Relaxed) as f64 / 1048576.0, at >> 32, at & 0xffff_ffff));
    put("idle_cpu_pct", format!("{:.2}", d.cpu_over(5.0)));

    d.send(Auto::Search(query));
    let s = d.wait(20.0, |p| p.results > 0);
    put("search_ms", format!("{:.0}", s.unwrap_or(-1.0)));
    put("results", d.get().results.to_string());

    // a result that wasn't fetched ahead (only the top 3 are): the cold path
    d.send(Auto::PlayAt(5));
    let tok0 = d.get().token;
    d.wait(1.0, |p| p.token != tok0);
    let t1 = d.get().token;
    let ok1 = d.wait(30.0, |p| p.sounding && p.token == t1).is_some();
    let s1 = d.start_for(t1);
    put("song1", format!("{:?}", d.get().now_title));
    put("song1_click_to_sound_ms", s1.map(|s| s.1 as i64).unwrap_or(-1).to_string());
    put("song1_resolve_ms", s1.map(|s| s.2 as i64).unwrap_or(-1).to_string());
    put("song1_first_piece_ms", s1.map(|s| s.3 as i64).unwrap_or(-1).to_string());
    let auto = d.wait(10.0, |p| p.queue > 0).is_some();
    put("autoplay_filled_up_next", auto.to_string());
    if ok1 {
        d.send(Auto::EqOn); // measure with the equalizer running
        let (f0, t0) = (d.get().frames, d.get().tiles);
        put("playing_cpu_pct", format!("{:.2}", d.cpu_over(20.0)));
        put("playing_frames_20s", (d.get().frames - f0).to_string());
        put("playing_tiles_20s", (d.get().tiles - t0).to_string());
        put("playing_private_mb", format!("{:.1}", private_mb()));
        put("playing_heap_mb", format!("{:.1}", crate::mem::live_mb()));
        d.fresh(); // (the window paints once a second while playing: get a current probe)
        let p = d.get();
        put("pos_after_20s", format!("{:.1}", p.pos));
    }

    // next
    d.send(Auto::Next);
    d.wait(2.0, |p| p.token != t1);
    let t2 = d.get().token;
    let ok2 = d.wait(30.0, |p| p.sounding && p.token == t2).is_some();
    let s2 = d.start_for(t2);
    put("song2", format!("{:?}", d.get().now_title));
    put("next_to_sound_ms", s2.map(|s| s.1 as i64).unwrap_or(-1).to_string());

    if ok2 {
        // seek straight away (most of the song hasn't arrived yet): the window must not stall
        d.probe.lock().unwrap().max_frame_ms = 0.0;
        d.send(Auto::SeekFrac(0.6));
        std::thread::sleep(Duration::from_millis(100));
        let target = d.get().dur * 0.6;
        let sk = d.wait(20.0, |p| p.sounding && p.pos >= target + 0.3);
        put("seek_60pct_to_sound_ms", format!("{:.0}", sk.unwrap_or(-1.0)));
        put("max_frame_ms_while_seeking", format!("{:.1}", d.get().max_frame_ms));

        // near the end: the next song should preload and take over without a gap
        let gap0 = d.get().gap_frames;
        d.send(Auto::SeekEnd(18.0));
        let pre = d.wait(25.0, |p| p.preloaded).is_some();
        put("preloaded_before_end", pre.to_string());
        let adv = d.wait(40.0, |p| p.token != t2);
        let p = d.get();
        put("advanced_gaplessly", p.advanced.contains(&p.token).to_string());
        put("gap_ms", format!("{:.1}", (p.gap_frames - gap0) as f64 * 1000.0 / 44100.0));
        put("advanced_after_ms", format!("{:.0}", adv.unwrap_or(-1.0)));
        put("song3", format!("{:?}", p.now_title));
        d.wait(5.0, |p| p.sounding);
    }

    // download the top result whole, then play it from the file
    d.send(Auto::DownloadFirst);
    let dl = d.wait(60.0, |p| p.downloaded > 0 || p.download_failed > 0);
    let got = d.get().downloaded > 0;
    put("download_ok", got.to_string());
    put("download_ms", format!("{:.0}", dl.unwrap_or(-1.0)));
    if got {
        let t0 = d.get().token;
        d.send(Auto::PlayDownloaded);
        d.wait(2.0, |p| p.token != t0);
        let t = d.get().token;
        let ok = d.wait(10.0, |p| p.sounding && p.token == t).is_some();
        put("downloaded_plays", ok.to_string());
        put("downloaded_click_to_sound_ms", d.start_for(t).map(|s| s.1 as i64).unwrap_or(-1).to_string());
    }
    let p = d.get();
    put("underrun_ms", format!("{:.0}", p.underrun_frames as f64 * 1000.0 / 44100.0));
    put("status", format!("{:?}", p.status));
    put("end_private_mb", format!("{:.1}", private_mb()));
    put("end_heap_mb", format!("{:.1}", crate::mem::live_mb()));
    put("end_regions", crate::mem::regions());
    put("end_texture_mb", format!("{:.1}", crate::raster::TEX_BYTES.load(std::sync::atomic::Ordering::Relaxed) as f64 / 1048576.0));
    std::thread::sleep(Duration::from_secs(8));
    put("settled_private_mb", format!("{:.1}", private_mb()));
    put("settled_heap_mb", format!("{:.1}", crate::mem::live_mb()));
    put("frames_painted", p.frames.to_string());
    put("total_s", format!("{}", r1(started.elapsed().as_secs_f64())));
    let body = j.iter().map(|(k, v)| format!("\"{k}\":{v}")).collect::<Vec<_>>().join(",");
    out(format!("{{{body}}}"));
}
