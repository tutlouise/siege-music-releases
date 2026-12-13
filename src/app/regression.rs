//! Drive real App transitions with a deterministic engine inbox and no audio device.
use super::*;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

fn player() -> (App, UnboundedReceiver<Cmd>) {
    let (cmd, rx) = unbounded_channel();
    let mut app = App::init(egui::Context::default(), Some((Default::default(), channel().1)), Some(cmd));
    app.set.autoplay = false;
    (app, rx)
}

fn song(id: &str) -> Track {
    Track { id: id.into(), title: id.into(), artist: "artist".into(), album: String::new(), secs: Some(100), artist_id: None, album_id: None }
}

fn list(ids: &str) -> Vec<Track> {
    ids.split_whitespace().map(song).collect()
}

fn ids<'a>(tracks: impl IntoIterator<Item = &'a Track>) -> Vec<&'a str> {
    tracks.into_iter().map(|t| t.id.as_str()).collect()
}

fn slot(token: u64) -> Arc<Slot> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    deck::new_slot(token, crate::stream::Stream::from_file(&path).unwrap(), 0.0, 1.0)
}

fn reply(a: &mut App, msg: Msg) {
    assert!(a.msg_tx.send(msg).is_ok());
    a.take_messages();
}

fn loaded(a: &mut App, token: u64) {
    reply(a, Msg::Loaded { token, slot: slot(token), resolve_ms: 1, secs: Some(100) });
}

#[test]
fn pause_and_seek_during_load_survive_the_response() {
    let (mut a, _rx) = player();
    a.play_single(song("a"));
    let token = a.loading.as_ref().unwrap().token;
    reply(&mut a, Msg::Media(Button::Pause));
    a.seek(42.0);
    assert_eq!(a.shown_pos(), 42.0);
    loaded(&mut a, token);
    assert!(a.paused);
    assert_eq!(a.shown_pos(), 42.0);
    assert_eq!(a.now_slot.as_ref().unwrap().token, token);
    assert!(a.now_slot.as_ref().unwrap().first_sound().is_none());
}

#[test]
fn old_results_do_not_replace_a_selection_or_restart_an_empty_queue() {
    let (mut a, _rx) = player();
    a.play_single(song("a"));
    let old = a.token;
    a.play_single(song("b"));
    let current = a.token;
    loaded(&mut a, old);
    assert_eq!(a.loading.as_ref().unwrap().token, current);
    a.next();
    loaded(&mut a, current);
    assert!(a.loading.is_none() && a.now_slot.is_none() && a.paused);
    assert_eq!(a.now.as_ref().unwrap().id, "b");
}

#[test]
fn failed_load_while_paused_does_not_skip_the_queue() {
    let (mut a, _rx) = player();
    a.play_list("list", list("a b c"), 0);
    a.pause();
    let token = a.token;
    reply(&mut a, Msg::LoadFailed { token, track: song("a"), error: "offline".into() });
    assert!(a.paused && a.loading.is_none());
    assert_eq!(ids(&a.up_next), ["b", "c"]);
}

#[test]
fn a_failed_preload_never_deletes_the_next_song_or_duplicates() {
    let (mut a, _rx) = player();
    a.user_q = list("a b a").into();
    a.preload = Some(Preload { token: 4, track: song("a"), from_user: true, repeat_one: false, slot: None });
    reply(&mut a, Msg::LoadFailed { token: 4, track: song("a"), error: "transient".into() });
    a.advanced_to(3, true);
    assert_eq!(a.preload.as_ref().unwrap().token, 4);
    assert_eq!(ids(&a.user_q), ["a", "b", "a"]);
    a.next();
    assert_eq!(a.now.as_ref().unwrap().id, "a");
    assert_eq!(ids(&a.user_q), ["b", "a"]);
}

#[test]
fn late_mix_and_radio_results_cannot_resurrect_an_old_queue() {
    let (mut a, _rx) = player();
    a.set.autoplay = true;
    a.play_single(song("a"));
    let old = a.radio_for.as_ref().unwrap().1;
    a.play_mix("mix".into(), "old".into());
    let mix = a.mix_wait.unwrap();
    a.play_single(song("a"));
    reply(&mut a, Msg::Mix { token: mix, title: "old".into(), result: Ok(list("x y")) });
    reply(&mut a, Msg::Radio { token: old, result: Ok(list("old")) });
    assert!(a.up_next.is_empty());
    let token = a.radio_for.as_ref().unwrap().1;
    a.set_autoplay(false);
    reply(&mut a, Msg::Radio { token, result: Ok(list("b c")) });
    assert!(a.up_next.is_empty());
    assert_eq!(a.now.as_ref().unwrap().id, "a");
}

#[test]
fn explicit_next_waits_for_one_radio_request_then_deduplicates() {
    let (mut a, _rx) = player();
    a.set.autoplay = true;
    a.play_single(song("a"));
    let token = a.radio_for.as_ref().unwrap().1;
    a.next();
    assert!(a.waiting_radio);
    assert_eq!(a.radio_for.as_ref().unwrap().1, token);
    reply(&mut a, Msg::Radio { token, result: Ok(list("a b b c b d c")) });
    assert!(!a.waiting_radio);
    assert_eq!(a.now.as_ref().unwrap().id, "b");
    assert_eq!(ids(&a.up_next), ["c", "d"]);
    a.apply(Act::Queue(song("d")));
    a.set_autoplay(false);
    assert!(a.up_next.is_empty());
    assert_eq!(ids(&a.user_q), ["d"]);
}

#[test]
fn empty_radio_is_retryable_and_pause_is_honored_while_waiting() {
    let (mut a, _rx) = player();
    a.set.autoplay = true;
    a.play_single(song("a"));
    a.next();
    let token = a.radio_for.as_ref().unwrap().1;
    reply(&mut a, Msg::Radio { token, result: Ok(list("a")) });
    assert!(a.paused && !a.waiting_radio && a.radio_for.is_none());
    a.next();
    let again = a.radio_for.as_ref().unwrap().1;
    assert_ne!(token, again);
    a.pause();
    reply(&mut a, Msg::Radio { token: again, result: Ok(list("b")) });
    assert!(a.paused && a.loading.is_none());
    a.toggle();
    assert_eq!(a.now.unwrap().id, "b");
}

#[test]
fn sleep_timer_stops_repeat_one_and_preserves_the_next_pick() {
    let (mut a, _rx) = player();
    a.now = Some(song("a"));
    a.now_slot = Some(slot(9));
    a.paused = false;
    a.set.repeat = Repeat::One;
    a.user_q.push_back(song("b"));
    a.preload = Some(Preload { token: 10, track: song("a"), from_user: false, repeat_one: true, slot: None });
    a.set_sleep(SleepTimer::EndOfSong);
    a.keep_preloaded();
    assert!(a.preload.is_none());
    let (tx, rx) = channel();
    a.events = rx;
    assert!(tx.send(deck::Event::Finished { token: 9, error: None }).is_ok());
    a.take_messages();
    assert_eq!(a.sleep, SleepTimer::Off);
    assert!(a.paused && a.set.resume_next);
    assert_eq!(ids(&a.user_q), ["b"]);
    a.toggle();
    assert_eq!(a.now.unwrap().id, "b");
}

#[test]
fn timed_pause_fires_once_and_cancel_disarms_it() {
    let (mut a, _rx) = player();
    a.play_single(song("a"));
    let now = Instant::now();
    let until = now + Duration::from_secs(10);
    a.set_sleep(SleepTimer::Until(until));
    a.sleep_tick(now);
    assert!(!a.paused);
    a.set_sleep(SleepTimer::Off);
    a.sleep_tick(until);
    assert!(!a.paused);
    a.set_sleep(SleepTimer::Until(until));
    a.sleep_tick(until);
    assert!(a.paused);
    a.toggle();
    a.sleep_tick(until);
    assert!(!a.paused);
}

#[test]
fn long_session_restores_manual_priority_original_order_and_repeat_context() {
    let (mut a, _rx) = player();
    a.set.shuffle = true;
    a.set.repeat = Repeat::All;
    let songs: Vec<_> = (0..375).map(|i| song(&i.to_string())).collect();
    a.play_list("Long playlist", songs.clone(), 23);
    a.user_q = list("a a b").into();
    a.seek(27.0);
    a.snapshot();
    let bytes = serde_json::to_vec(&a.set).unwrap();
    let (mut b, _rx2) = player();
    b.set = serde_json::from_slice(&bytes).unwrap();
    b.restore_session();
    assert_eq!(b.shown_pos(), 27.0);
    assert_eq!(b.up_next_name, "Long playlist");
    assert_eq!(ids(&b.user_q), ["a", "a", "b"]);
    assert_eq!(b.up_next.len(), 374);
    b.set_shuffle(false);
    assert_eq!(ids(&b.up_next), ids(songs.iter().filter(|s| s.id != "23")));
    b.up_next.clear();
    b.user_q.clear();
    assert_eq!(b.take_next().unwrap().id, "0");
    assert_eq!(b.up_next.len(), 374);
}

#[test]
fn restores_legacy_sessions_and_bounds_malformed_counts() {
    let (mut a, _rx) = player();
    a.set = serde_json::from_value(serde_json::json!({"queue": list("a b"), "now": song("l"), "pos": 44.0})).unwrap();
    a.restore_session();
    assert_eq!(ids(&a.up_next), ["a", "b"]);
    assert!(a.user_q.is_empty() && a.paused);
    a.prev();
    assert_eq!(a.shown_pos(), 0.0);
    a.seek(200.0);
    assert!(a.shown_pos() < 100.0);
    a.seek(f64::NAN);
    assert!(a.shown_pos().is_finite());
    a.set.queue = list("x y");
    a.set.queued_by_user = usize::MAX;
    a.restore_session();
    assert_eq!(ids(&a.user_q), ["x", "y"]);
}

#[test]
fn unshuffle_keeps_added_tracks_and_counts_duplicates() {
    let mut q: VecDeque<_> = list("x c b a d b x").into();
    session::restore_order(&mut q, &["a".into(), "b".into(), "c".into(), "b".into()]);
    assert_eq!(ids(&q), ["a", "b", "c", "b", "x", "d", "x"]);
}

#[test]
fn retrying_the_same_query_ignores_both_kinds_of_late_results() {
    let (mut a, mut rx) = player();
    a.query = "first".into();
    a.search(Tab::Songs);
    let old = a.token;
    a.query = "other".into();
    a.search(Tab::Songs);
    a.query = "first".into();
    a.search(Tab::Songs);
    let failed = a.token;
    a.search(Tab::Videos);
    let video = a.token;
    reply(&mut a, Msg::SearchFailed { token: old, error: "old".into() });
    reply(&mut a, Msg::Songs { token: old, items: list("wrong"), corrected: None });
    assert!(a.songs.is_empty() && a.search_errors.is_empty());
    reply(&mut a, Msg::SearchFailed { token: failed, error: "offline".into() });
    assert_eq!(a.searching.get(&Tab::Videos), Some(&video));
    a.search(Tab::Songs);
    let retry = a.token;
    assert_ne!(failed, retry);
    assert!(!a.search_errors.contains_key(&Tab::Songs));
    reply(&mut a, Msg::Songs { token: retry, items: list("right"), corrected: None });
    assert_eq!(ids(&a.songs), ["right"]);
    a.go(View::Liked);
    a.search(Tab::Songs);
    assert_eq!(a.view, View::Search);
    let mut attempts = 0;
    while let Ok(c) = rx.try_recv() {
        if matches!(c, Cmd::Search { .. }) {
            attempts += 1;
        }
    }
    assert_eq!(attempts, 4);
}

#[test]
fn offline_search_does_not_send_a_query_and_keeps_the_displayed_order() {
    let (mut a, mut rx) = player();
    a.lib.liked = list("a b");
    a.lib.create_with("Night", list("b c d"));
    a.open_library_search();
    a.query = "night".into();
    a.search(Tab::Library);
    a.typed_at = Some(Instant::now() - Duration::from_secs(1));
    a.live_search();
    assert!(rx.try_recv().is_err());
    assert_eq!(ids(&a.local_hits), ["b", "c", "d"]);
    a.apply(Act::Play(Src::Local, 1));
    assert_eq!(a.now.as_ref().unwrap().id, "c");
    assert_eq!(ids(&a.up_next), ["d"]);
}

#[test]
fn leaving_search_cancels_the_debounce() {
    let (mut a, mut rx) = player();
    a.go(View::Search);
    a.query = "abc".into();
    a.typed_at = Some(Instant::now() - Duration::from_secs(1));
    a.go_back();
    a.live_search();
    assert_eq!(a.view, View::Home);
    assert!(rx.try_recv().is_err());
}

#[test]
fn clear_upcoming_can_be_undone_without_losing_manual_or_automatic_songs() {
    let (mut a, _rx) = player();
    a.set.autoplay = true;
    a.now = Some(song("a"));
    a.user_q = list("b c").into();
    a.up_next = list("d e").into();
    a.set.autoplay_ids.insert("e".into());
    a.context = list("a d");
    a.clear_queue(true);
    assert!(!a.set.autoplay && a.upcoming().is_none());
    a.undo_last();
    assert!(a.set.autoplay);
    assert_eq!(ids(&a.user_q), ["b", "c"]);
    assert_eq!(ids(&a.up_next), ["d", "e"]);
    assert_eq!(ids(&a.context), ["a", "d"]);
    a.set_autoplay(false);
    assert_eq!(ids(&a.up_next), ["d"]);
    a.clear_queue(false);
    assert_eq!(ids(&a.up_next), ["d"]);
    a.undo_last();
    assert_eq!(ids(&a.user_q), ["b", "c"]);
}

#[test]
fn saving_the_queue_uses_playback_order_and_excludes_played_history() {
    let (mut a, _rx) = player();
    a.now = Some(song("b"));
    a.played = list("a");
    a.user_q = list("c c d").into();
    a.up_next = list("e f").into();
    a.apply(Act::SaveQueue);
    assert_eq!(ids(&a.lib.playlists[0].tracks), ["b", "c", "d", "e", "f"]);
    assert_eq!(ids(&a.user_q), ["c", "c", "d"]);
    assert_eq!(a.view, View::Playlist(0));
}

#[test]
fn invalid_queue_edits_are_noops_and_a_direct_pick_preserves_manual_requests() {
    let (mut a, _rx) = player();
    a.user_q = list("m n").into();
    a.up_next = list("a b c").into();
    a.apply(Act::Move(Src::UserQueue, 2, -1));
    a.apply(Act::Move(Src::UpNext, usize::MAX, 1));
    a.apply(Act::Play(Src::UpNext, 3));
    a.apply(Act::Play(Src::UserQueue, 2));
    assert_eq!(ids(&a.user_q), ["m", "n"]);
    assert_eq!(ids(&a.up_next), ["a", "b", "c"]);
    a.apply(Act::Play(Src::UpNext, 1));
    assert_eq!(a.now.as_ref().unwrap().id, "b");
    assert_eq!(ids(&a.up_next), ["c"]);
    assert_eq!(ids(&a.user_q), ["m", "n"]);
}

#[test]
fn undo_restores_playlist_position_track_order_and_newer_history() {
    let (mut a, _rx) = player();
    a.lib.create_with("Road", list("a b c"));
    a.lib.create_with("Home", list("d"));
    a.apply(Act::Remove(Src::Playlist(0), 1));
    assert_eq!(ids(&a.lib.playlists[0].tracks), ["a", "c"]);
    a.undo_last();
    a.apply(Act::DeletePlaylist(0));
    assert_eq!(a.lib.playlists[0].name, "Home");
    a.undo_last();
    assert_eq!(ids(&a.lib.playlists[0].tracks), ["a", "b", "c"]);
    a.set.history = list("a b c");
    a.apply(Act::ClearHistory);
    a.remember_recent(&song("b"));
    a.undo_last();
    assert_eq!(ids(&a.set.history), ["b", "a", "c"]);
}

#[test]
fn downloads_deduplicate_and_resume_without_cancelled_jobs() {
    let (mut a, _rx) = player();
    a.set.downloads_paused = true;
    let progress = Arc::new(Progress::default());
    a.dl_active = Some(DlJob { track: song("a"), progress: progress.clone() });
    a.download_all(list("a b b c c a"));
    a.download_all(list("a b c"));
    assert_eq!(ids(&a.dl_queue), ["b", "c"]);
    a.snapshot();
    assert_eq!(ids(&a.set.pending_downloads), ["a", "b", "c"]);
    progress.cancel.store(true, Ordering::Relaxed);
    a.snapshot();
    let (mut b, _rx2) = player();
    b.set = a.set;
    b.restore_session();
    assert_eq!(ids(&b.dl_queue), ["b", "c"]);
    assert!(b.set.downloads_paused);
}

#[test]
fn scroll_uses_the_same_collection_until_a_library_edit() {
    let (mut a, _rx) = player();
    a.lib.liked = list("a b c");
    let (one, _) = a.collection(Src::Liked);
    let (two, _) = a.collection(Src::Liked);
    assert!(Arc::ptr_eq(&one, &two));
    a.apply(Act::Like(song("b")));
    let (edited, _) = a.collection(Src::Liked);
    assert!(!Arc::ptr_eq(&one, &edited));
    assert_eq!(ids(edited.iter()), ["a", "c"]);
}

#[test]
fn genres_leave_the_loading_state_on_error_and_song_warming_stays_bounded() {
    let (mut a, _rx) = player();
    reply(&mut a, Msg::Genres(Err("offline".into())));
    assert!(a.genres_failed);
    for i in 0..350 {
        a.prefetch(&format!("id{i}"));
    }
    assert!(a.prefetched.len() <= 256);
}

#[test]
fn small_and_wide_windows_draw_long_lists_and_each_queue_section() {
    let (mut a, _rx) = player();
    let ctx = a.ctx.clone();
    crate::fonts::install(&ctx);
    a.lib.liked = (0..301).map(|i| song(&format!("song {i}"))).collect();
    a.lib.create_with("Playlist", a.lib.liked.clone());
    a.set.history = list("a b c");
    a.now = Some(song("now"));
    a.resume_at = Some(15.0);
    a.tab = Tab::Library;
    a.query = "song".into();
    let draw = |a: &mut App, size| {
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size)), ..Default::default() };
        let out = ctx.run_ui(input, |ui| {
            a.top_bar(ui);
            a.player_bar(ui);
            a.guide(ui);
            egui::CentralPanel::default().show(ui, |ui| a.page(ui));
            a.toast(ui);
        });
        assert!(!out.shapes.is_empty());
    };
    for size in [vec2(720.0, 480.0), vec2(1180.0, 740.0)] {
        for page in [View::Liked, View::Downloads, View::Playlist(0), View::Search, View::Library, View::Queue] {
            a.go(page);
            draw(&mut a, size);
        }
        a.user_q = list("d e").into();
        a.up_next = a.lib.liked.clone().into();
        a.up_next_name = "Liked songs".into();
        draw(&mut a, size);
        a.mix = Some(Mix { title: "mix".into(), done: list("a b") });
        draw(&mut a, size);
        a.clear_queue(true);
        draw(&mut a, size);
    }
}
