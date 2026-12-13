//! Siege Music: a light YouTube Music player. Streams audio only, no browser, no ads,
//! no sign-in. One process: a CPU-drawn window (no GPU driver), a small network thread
//! and one decode thread per playing song.
#![windows_subsystem = "windows"]

mod app;
mod art;
mod cache;
mod deck;
mod downloads;
mod engine;
mod eq;
mod feed;
mod fonts;
mod import;
mod library;
mod lyrics;
mod mem;
mod raster;
mod selftest;
mod settings;
mod smtc;
mod soft;
mod splash;
mod storage;
mod stream;
mod together;
mod update;
mod yt;

#[global_allocator]
static ALLOC: mem::Counting = mem::Counting;

use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let test = args.first().is_some_and(|a| a == "--selftest" || a == "--bench");
    let import = args.first().is_some_and(|a| a == "--import-spotify");
    let cli = args.first().is_some_and(|a| a == "--version" || a == "--update" || a == "--lyrics");
    if test || import || cli {
        // a windows-subsystem program has no console: borrow the one it was started from
        unsafe {
            use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    } else if already_running() {
        return;
    }
    if args.first().is_some_and(|a| a == "--version") {
        println!("siege-music {} {}", update::VERSION, update::COMMIT);
        return;
    }
    if args.first().is_some_and(|a| a == "--update") {
        std::process::exit(update::cli(args.iter().any(|a| a == "--quiet")));
    }
    if import {
        std::process::exit(import::run(&args));
    }
    if args.first().is_some_and(|a| a == "--lyrics") {
        std::process::exit(lyrics::cli(&args));
    }

    let el = soft::event_loop();
    let ctx = egui::Context::default();
    fonts::install(&ctx);
    ctx.set_request_repaint_callback(soft::waker(el.create_proxy()));

    let mut test_link = None;
    if test {
        let _ = std::fs::remove_file(std::env::temp_dir().join("siege-music-debug.log"));
        selftest::LOG.store(true, std::sync::atomic::Ordering::Relaxed);
        let (tx, rx) = channel();
        let probe = Arc::new(Mutex::new(selftest::Probe::default()));
        let c = ctx.clone();
        selftest::spawn(args.clone(), probe.clone(), tx, move || c.request_repaint());
        test_link = Some((probe, rx));
    }
    let app = app::App::new(ctx.clone(), test_link);
    let mut vp = egui::ViewportBuilder::default()
        .with_title("Siege Music")
        .with_app_id("siege-music")
        .with_inner_size([1180.0, 740.0])
        .with_min_inner_size([720.0, 480.0])
        // the logo (scripts/logo.py) on the title bar and taskbar
        .with_icon(std::sync::Arc::new(egui::IconData { rgba: include_bytes!("../assets/logo-64.rgba").to_vec(), width: 64, height: 64 }));
    if test && std::env::var_os("SIEGE_MUSIC_ONSCREEN").is_none() {
        vp = vp.with_position([-4000.0, -4000.0]); // off-screen
    } else if test {
        // on screen for screenshots, but never taking the keyboard from what you're doing
        vp = vp.with_position([40.0, 40.0]).with_active(false);
    }
    // test runs: another window size ("w,h" in points), e.g. the smallest, 720,480
    if let Some((w, h)) = std::env::var("SIEGE_MUSIC_TEST_SIZE").ok().filter(|_| test).and_then(|s| s.split_once(',').and_then(|(w, h)| Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?)))) {
        vp = vp.with_inner_size([w, h]);
    }
    // the painting at launch (test runs only when asked, so timings stay clean)
    let splash = if test { std::env::var_os("SIEGE_MUSIC_TEST_SPLASH").is_some() } else { settings::Settings::load().splash };
    soft::run(el, ctx, app, vp, splash.then(splash::Splash::new));
}

/// One player at a time: a second start just exits (the first keeps playing).
fn already_running() -> bool {
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::core::w;
    unsafe {
        // the handle stays open for the life of the process on purpose
        let _ = CreateMutexW(None, false, w!("Local\\siege-music-single-instance"));
        GetLastError() == ERROR_ALREADY_EXISTS
    }
}
