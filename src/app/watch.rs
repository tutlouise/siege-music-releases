//! The watch page, like youtube.com's: the player (16:9) on the left with the title,
//! the channel row and the action pills under it; on the right the mix / queue panel
//! (played songs above the one playing, which is highlighted) and related songs, or,
//! under the Lyrics tab, the song's lyrics with the line being sung lit.
//!
//! The player area is where the song's video goes: `App::watch_video_rect` says where
//! it is each frame. Until then it shows the song's big thumbnail on black.
use egui::{Align2, Color32, CornerRadius, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

use super::look::*;
use super::{Act, App, Src, View};
use crate::art::Size;
use crate::engine::ShelfReq;
use crate::yt::{Kind, Track};

/// Which row of the panel: (source, index in it).
struct Row<'a> {
    t: &'a Track,
    src: Src,
    i: usize,
    /// its number in the list (1-based)
    n: usize,
    current: bool,
}

impl App {
    pub(super) fn watch_view(&mut self, ui: &mut Ui) {
        let shown = self.loading.as_ref().map(|l| l.track.clone()).or_else(|| self.now.clone());
        let full = ui.available_rect_before_wrap();
        let Some(t) = shown else {
            ui.add_space(80.0);
            ui.vertical_centered(|ui| {
                ui.label(egui::RichText::new("Nothing playing").font(font(18.0, W::Medium)).color(DIM));
            });
            return;
        };
        let wide = full.width() >= 1000.0;
        let pad = 24.0;
        let (player, info_w, secondary) = if wide {
            let sec_w = (full.width() * 0.3).clamp(300.0, 402.0);
            let max_w = full.width() - pad * 3.0 - sec_w;
            let max_h = (full.height() - pad - 150.0).max(200.0);
            let pw = max_w.min(max_h * 16.0 / 9.0);
            let left = full.left() + (full.width() - (pw + pad + sec_w)) / 2.0;
            let player = Rect::from_min_size(pos2(left, full.top() + pad), vec2(pw, pw * 9.0 / 16.0));
            let sec = Rect::from_min_max(pos2(player.right() + pad, full.top() + pad), pos2(player.right() + pad + sec_w, full.bottom()));
            (player, pw, sec)
        } else {
            // narrow: the player stays put on top (the video is a window of its own: it
            // can't scroll under the top bar); the rest scrolls under it
            let pw = (full.width() - pad * 2.0).min((full.height() * 0.5).max(160.0) * 16.0 / 9.0);
            let player = Rect::from_min_size(pos2(full.left() + (full.width() - pw) / 2.0, full.top() + 12.0), vec2(pw, pw * 9.0 / 16.0));
            let sec = Rect::from_min_max(pos2(full.left() + pad, player.bottom() + 12.0), pos2(full.right() - pad, full.bottom()));
            (player, pw, sec)
        };
        self.watch_rect = Some(player);
        self.player_area(ui, player, &t);
        if wide {
            let info = Rect::from_min_size(pos2(player.left(), player.bottom() + 12.0), vec2(info_w, 120.0));
            ui.scope_builder(egui::UiBuilder::new().max_rect(info), |ui| self.watch_info(ui, info, &t));
            if secondary.height() > 60.0 {
                ui.scope_builder(egui::UiBuilder::new().max_rect(secondary), |ui| self.watch_side(ui, secondary, player.height(), &t, false));
            }
        } else if secondary.height() > 40.0 {
            ui.scope_builder(egui::UiBuilder::new().max_rect(secondary), |ui| self.watch_side(ui, secondary, player.height().max(260.0), &t, true));
        }
    }

    /// Where the song's video goes on the watch page this frame (egui points, window
    /// client area; multiply by `pixels_per_point` for pixels). None on other pages
    /// and in the mini player. Valid after `ui()` for the frame it drew.
    pub fn watch_video_rect(&self) -> Option<Rect> {
        self.watch_rect
    }

    fn player_area(&mut self, ui: &mut Ui, r: Rect, t: &Track) {
        let resp = ui.interact(r, ui.scope_id().with("player"), Sense::click());
        ui.painter().rect_filled(r, 8.0, Color32::BLACK);
        self.thumb(ui, &t.id, r, Size::Big, 8);
        if self.loading.is_some() {
            ui.painter().rect_filled(r, 8.0, Color32::from_black_alpha(110));
            egui::Spinner::new().size(48.0).color(ACCENT).paint_at(ui, Rect::from_center_size(r.center(), vec2(48.0, 48.0)));
        } else if self.paused || self.resume_at.is_some() || self.now_slot.is_none() {
            // paused: the accent play button
            ui.painter().circle_filled(r.center(), 34.0, ACCENT);
            icon_at(ui, r.center() + vec2(2.5, 0.0), ic::PLAY, 28.0, ON_ACCENT);
        }
        if resp.clicked() {
            self.toggle();
        }
    }

    fn watch_info(&mut self, ui: &mut Ui, r: Rect, t: &Track) {
        let tr = text(ui, r.min, &t.title, font(20.0, W::Bold), TEXT, r.width(), 2);
        let row_top = tr.bottom() + 12.0;
        // the artist, the album under it
        let nx = r.left();
        let name_w = (r.width() * 0.36).clamp(140.0, 320.0);
        let nr = text(ui, pos2(nx, row_top + 1.0), &t.artist, font(16.0, W::Medium), TEXT, name_w, 1);
        if let Some(a) = t.artist_id.clone() {
            let resp = ui.interact(nr, ui.scope_id().with("w-artist"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
            if resp.clicked() {
                self.go(View::Page(Kind::Artist, a));
            }
        }
        if !t.album.is_empty() {
            let ar = text(ui, pos2(nx, row_top + 23.0), &t.album, font(13.0, W::Regular), DIM, name_w, 1);
            if let Some(a) = t.album_id.clone() {
                let resp = ui.interact(ar, ui.scope_id().with("w-album"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                if resp.clicked() {
                    self.go(View::Page(Kind::Album, a));
                }
            }
        }
        // actions: like, share, download, save, more
        let liked = self.lib.is_liked(&t.id);
        let dl = if self.dl.has(&t.id) {
            "Downloaded".to_string()
        } else if let Some(j) = self.dl_active.as_ref().filter(|j| j.track.id == t.id) {
            format!("{:.0}%", j.progress.fraction() * 100.0)
        } else if self.dl_queue.iter().any(|x| x.id == t.id) {
            "Waiting".to_string()
        } else {
            "Download".to_string()
        };
        let labels: [(Ic, &str); 4] = [(ic::LIKE, if liked { "Liked" } else { "Like" }), (ic::SHARE, "Share"), (ic::DOWNLOAD, dl.as_str()), (ic::SAVE, "Save")];
        let f = font(14.0, W::Medium);
        let widths: Vec<f32> = labels.iter().map(|(_, l)| text_width(ui, l, f.clone()) + 58.0).collect();
        let total: f32 = widths.iter().sum::<f32>() + 8.0 * labels.len() as f32 + 36.0;
        let fits = nr.right().max(r.left() + name_w * 0.6) + 24.0 + total <= r.right();
        let (bx, by) = if fits { (r.right() - total, row_top + 2.0) } else { (r.left(), row_top + 48.0) };
        let br = Rect::from_min_size(pos2(bx, by), vec2(total + 8.0, 36.0));
        let mut act = None;
        let mut save_resp = None;
        ui.scope_builder(egui::UiBuilder::new().max_rect(br).layout(egui::Layout::left_to_right(egui::Align::Center)), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let like = pill(ui, Some(ic::LIKE), labels[0].1, if liked { Pill::Accent } else { Pill::Grey }, true);
            if like.on_hover_text(if liked { "Remove from Liked songs" } else { "Like (Ctrl+L)" }).clicked() {
                act = Some(Act::Like(t.clone()));
            }
            if pill(ui, Some(ic::SHARE), "Share", Pill::Grey, true).on_hover_text("Copy link").clicked() {
                act = Some(Act::Share(t.clone()));
            }
            let can_dl = dl == "Download";
            if pill(ui, Some(ic::DOWNLOAD), &dl, Pill::Grey, can_dl).clicked() {
                act = Some(Act::Download(t.clone()));
            }
            save_resp = Some(pill(ui, Some(ic::SAVE), "Save", Pill::Grey, true));
            let more = pill(ui, Some(ic::MORE), "", Pill::Grey, true);
            egui::Popup::menu(&more).show(|ui| {
                ui.set_min_width(220.0);
                if let Some(a) = self.track_menu(ui, t, None, 0) {
                    act = Some(a);
                }
                let popped = self.video.as_ref().is_some_and(|v| !v.embedded);
                if ui.add(egui::Button::new(egui::RichText::new(if popped { "Video in this page" } else { "Pop out video" }).size(14.0)).frame(false).min_size(vec2(200.0, 30.0))).clicked() {
                    act = Some(Act::VideoWindow);
                    ui.close();
                }
            });
        });
        if let Some(s) = save_resp {
            egui::Popup::menu(&s).show(|ui| {
                ui.set_min_width(220.0);
                ui.label(egui::RichText::new("Save to...").font(font(16.0, W::Medium)).color(TEXT));
                ui.separator();
                if ui.button("New playlist").clicked() {
                    act = Some(Act::NewPlaylistWith(t.clone()));
                    ui.close();
                }
                for (pi, p) in self.lib.playlists.iter().enumerate() {
                    let has = p.tracks.iter().any(|x| x.id == t.id);
                    if ui.add(egui::Button::new(format!("{}{}", if has { "\u{2713} " } else { "" }, p.name)).frame(false)).clicked() {
                        act = Some(Act::AddTo(pi, t.clone()));
                        ui.close();
                    }
                }
            });
        }
        if let Some(a) = act {
            self.apply(a);
        }
    }

    /// The right side: tabs (Up next, Lyrics), then the mix / queue panel and related
    /// songs, or the lyrics.
    /// `with_info`: the title and actions first (the narrow layout, where they scroll too;
    /// the tabs then scroll under them, where on a wide window they stay put).
    fn watch_side(&mut self, ui: &mut Ui, r: Rect, player_h: f32, t: &Track, with_info: bool) {
        let key = format!("rel:{}", t.id);
        let id = t.id.clone();
        self.want_shelves(&key, || ShelfReq::Related(id));
        if !with_info {
            self.side_tabs(ui);
        }
        let mut acts: Vec<Act> = Vec::new();
        let mut seek = None;
        let salt = if self.side_lyrics { "watch-lyrics" } else { "watch-side" };
        egui::ScrollArea::vertical().id_salt(salt).auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let w = r.width() - 8.0;
            ui.set_width(w);
            if with_info {
                // two title lines, the artist, and the actions (on a second row when narrow)
                let (info, _) = ui.allocate_exact_size(vec2(w, 176.0), Sense::hover());
                ui.scope_builder(egui::UiBuilder::new().max_rect(info), |ui| self.watch_info(ui, info, t));
                ui.add_space(12.0); // (the cursor is back at the info's last line)
                self.side_tabs(ui);
            }
            if self.side_lyrics {
                seek = self.lyrics_box(ui, w, t);
                return;
            }
            self.queue_box(ui, w, player_h, &mut acts);
            ui.add_space(16.0);
            // related songs (YouTube Music's "up next" for this one)
            // (songs already in the mix / queue above aren't offered again)
            let listed: std::collections::HashSet<&str> = self.user_q.iter().chain(self.up_next.iter()).chain(self.mix.iter().flat_map(|m| m.done.iter())).map(|x| x.id.as_str()).collect();
            let songs: Vec<Track> = self.shelves.get(&key).and_then(|(_, v)| v.iter().find(|s| !s.tracks.is_empty())).map(|s| s.tracks.iter().filter(|x| x.id != t.id && !listed.contains(x.id.as_str())).cloned().collect()).unwrap_or_default();
            let lists: Vec<crate::yt::Item> = self.shelves.get(&key).map(|(_, v)| v.iter().flat_map(|s| s.items.iter().filter(|i| i.kind != Kind::Artist).cloned()).take(6).collect()).unwrap_or_default();
            if songs.is_empty() && self.shelf_wait.contains(&key) {
                for _ in 0..4 {
                    let (rr, _) = ui.allocate_exact_size(vec2(w, 102.0), Sense::hover());
                    ui.painter().rect_filled(Rect::from_min_size(rr.min, vec2(168.0, 94.0)), 8.0, PLACEHOLDER);
                    ui.painter().rect_filled(Rect::from_min_size(rr.min + vec2(176.0, 4.0), vec2((w - 200.0).max(40.0), 14.0)), 4.0, PLACEHOLDER);
                    ui.painter().rect_filled(Rect::from_min_size(rr.min + vec2(176.0, 28.0), vec2((w - 260.0).max(30.0), 12.0)), 4.0, PLACEHOLDER);
                }
            }
            for s in &songs {
                if let Some(a) = self.related_row(ui, w, s) {
                    acts.push(a);
                }
            }
            for it in &lists {
                let (rr, resp) = ui.allocate_exact_size(vec2(w, 102.0), Sense::click());
                if !ui.is_rect_visible(rr) {
                    continue;
                }
                let img = Rect::from_min_size(rr.min, vec2(168.0, 94.0));
                let tint = self.art.tint(&crate::feed::sized(&it.thumb, 320), Size::Card).unwrap_or(Color32::from_rgb(80, 80, 80));
                stack(ui, img, tint);
                self.cover_box(ui, &crate::feed::sized(&it.thumb, 320), img, tint);
                icon_badge(ui, img, ic::PLAYLIST, if it.kind == Kind::Album { "Album" } else { "Playlist" });
                let x = img.right() + 8.0;
                let tr = text(ui, pos2(x, rr.top()), &it.title, font(14.0, W::Medium), TEXT, rr.right() - x, 2);
                text(ui, pos2(x, tr.bottom() + 4.0), &it.sub, font(12.0, W::Regular), DIM, rr.right() - x, 2);
                if resp.clicked() {
                    acts.push(Act::Open(it.kind, it.id.clone()));
                }
            }
            ui.add_space(24.0);
        });
        if let Some(s) = seek {
            self.seek(s);
        }
        for a in acts {
            self.apply(a);
        }
    }

    /// The side panel's tabs: Up next, Lyrics.
    fn side_tabs(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if chip(ui, "Up next", !self.side_lyrics).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                self.side_lyrics = false;
            }
            if chip(ui, "Lyrics", self.side_lyrics).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && !self.side_lyrics {
                self.side_lyrics = true;
                self.lyric_seen = None; // open on the line being sung
            }
        });
        ui.add_space(12.0);
    }

    /// The song's lyrics. Timed ones light the line being sung and keep it in view, and
    /// a click on a line plays from it (returned as the second to seek to). Untimed ones
    /// are shown as text.
    fn lyrics_box(&mut self, ui: &mut Ui, w: f32, t: &Track) -> Option<f64> {
        self.want_lyrics(t);
        let got = self.lyrics.get(&t.id).map(|(_, l)| l.clone());
        let note = |ui: &mut Ui, big: &str, small: &str| {
            ui.add_space(40.0);
            let r = text(ui, ui.cursor().min, big, font(18.0, W::Medium), TEXT, w, 2);
            ui.advance_cursor_after_rect(r);
            ui.add_space(8.0);
            let r = text(ui, ui.cursor().min, small, font(14.0, W::Regular), DIM, w, 3);
            ui.advance_cursor_after_rect(r);
        };
        let l = match got {
            // on the way
            None => {
                for i in 0..10 {
                    let (rr, _) = ui.allocate_exact_size(vec2(w, 34.0), Sense::hover());
                    let lw = w * [0.7, 0.55, 0.8, 0.45, 0.65][i % 5];
                    ui.painter().rect_filled(Rect::from_min_size(rr.min + vec2(0.0, 6.0), vec2(lw, 18.0)), 4.0, PLACEHOLDER);
                }
                return None;
            }
            Some(None) => {
                note(ui, "No lyrics", "None were found for this song.");
                return None;
            }
            Some(Some(l)) if l.instrumental => {
                note(ui, "Instrumental", "This song has no words.");
                return None;
            }
            Some(Some(l)) => l,
        };
        // the line being sung (only for the song that is playing, not one still loading)
        let playing = self.loading.is_none() && self.now.as_ref().is_some_and(|n| n.id == t.id);
        let pos = self.deck.pos();
        let cur = if playing { l.line_at(pos) } else { None };
        let mut seek = None;
        let (f, gap) = if l.synced { (font(18.0, W::Bold), 14.0) } else { (font(15.0, W::Regular), 6.0) };
        ui.add_space(4.0);
        for (i, line) in l.lines.iter().enumerate() {
            let timed = playing && line.at.is_some();
            if line.text.is_empty() {
                // a break: a note when timed (an instrumental stretch), a gap between verses
                let (rr, _) = ui.allocate_exact_size(vec2(w, if l.synced { 24.0 + gap } else { 14.0 }), Sense::hover());
                if l.synced {
                    icon_at(ui, pos2(rr.left() + 9.0, rr.top() + 12.0), ic::NOTE, 18.0, if cur == Some(i) { TEXT } else { FAINT });
                }
                continue;
            }
            let g = galley(ui.painter(), &line.text, f.clone(), TEXT, w, 6);
            let (rr, resp) = ui.allocate_exact_size(vec2(w, g.size().y + gap), if timed { Sense::click() } else { Sense::hover() });
            let col = match cur {
                _ if !l.synced => TEXT,
                Some(c) if c == i => TEXT,
                _ if timed && resp.hovered() => DIM,
                Some(c) if c > i => Color32::from_rgb(130, 130, 130), // sung
                _ => FAINT,                                           // to come
            };
            ui.painter().galley_with_override_text_color(rr.min, g, col);
            if timed {
                let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                if resp.clicked() {
                    seek = line.at;
                }
            }
            if cur == Some(i) && self.lyric_seen.as_ref() != Some(&(t.id.clone(), i)) {
                ui.scroll_to_rect(rr, Some(egui::Align::Center));
                self.lyric_seen = Some((t.id.clone(), i));
            }
        }
        ui.add_space(16.0);
        let credit = if l.synced { format!("Lyrics from {}", l.source) } else { format!("Lyrics from {} \u{b7} not timed to the song", l.source) };
        let r = text(ui, ui.cursor().min, &credit, font(12.0, W::Regular), FAINT, w, 2);
        ui.advance_cursor_after_rect(r);
        ui.add_space(24.0);
        // wake for the next line (the clock's once-a-second frame would be up to 1 s late)
        if playing && !self.paused
            && let Some(next) = l.lines[cur.map_or(0, |c| c + 1)..].iter().find_map(|x| x.at).filter(|&a| a > pos)
        {
            ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(next - pos + 0.02));
        }
        seek
    }

    /// A related song: thumbnail, title, artist, album. Clicking plays it (and its mix).
    fn related_row(&mut self, ui: &mut Ui, w: f32, t: &Track) -> Option<Act> {
        let (rr, resp) = ui.allocate_exact_size(vec2(w, 102.0), Sense::click());
        if !ui.is_rect_visible(rr) {
            return None;
        }
        let img = Rect::from_min_size(rr.min, vec2(168.0, 94.0));
        if resp.hovered() {
            ui.painter().rect_filled(Rect::from_min_max(rr.min - vec2(4.0, 4.0), pos2(rr.right() + 4.0, img.bottom() + 4.0)), 8.0, CHIP);
        }
        self.thumb(ui, &t.id, img, Size::Card, R_PIC);
        if let Some(s) = t.secs {
            duration_badge(ui, img, &fmt_time(s as f64), false);
        }
        self.thumb_state(ui, img, &t.id, resp.hovered(), R_PIC as f32);
        let x = img.right() + 10.0;
        let tw = rr.right() - x - 24.0;
        let playing = self.now.as_ref().is_some_and(|n| n.id == t.id);
        let tr = text(ui, pos2(x, rr.top()), &t.title, font(14.0, W::Medium), if playing { ACCENT } else { TEXT }, tw, 2);
        let ar = text(ui, pos2(x, tr.bottom() + 4.0), &t.artist, font(13.0, W::Regular), DIM, tw, 1);
        if !t.album.is_empty() && t.album != t.title {
            text(ui, pos2(x, ar.bottom() + 2.0), &t.album, font(13.0, W::Regular), FAINT, tw, 1);
        }
        let mr = Rect::from_center_size(pos2(rr.right() - 12.0, rr.top() + 12.0), vec2(28.0, 28.0));
        let more = more_button(ui, mr, ui.scope_id().with(("rel-more", &t.id)), resp.hovered());
        let mut act = None;
        egui::Popup::menu(&more).show(|ui| {
            ui.set_min_width(220.0);
            act = self.track_menu(ui, t, None, 0);
        });
        resp.context_menu(|ui| {
            ui.set_min_width(220.0);
            act = self.track_menu(ui, t, None, 0);
        });
        if act.is_some() {
            return act;
        }
        self.prefetch_on_hover(&resp, &t.id);
        if resp.clicked() && !more.clicked() {
            let playing = self.now.as_ref().is_some_and(|n| n.id == t.id) && self.loading.is_none();
            return Some(if playing { Act::Toggle } else { Act::StartMix(t.clone()) });
        }
        None
    }

    pub(super) fn queue_view(&mut self, ui: &mut Ui) {
        let space = ui.available_rect_before_wrap().shrink2(vec2(24.0, 16.0));
        let rect = Rect::from_center_size(space.center(), vec2(space.width().min(900.0), space.height()));
        let mut acts = Vec::new();
        ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
            self.queue_box(ui, rect.width(), rect.height(), &mut acts);
        });
        for a in acts { self.apply(a); }
    }

    /// Fixed-height rows keep the whole queue reachable without cloning it each frame.
    fn queue_box(&mut self, ui: &mut Ui, w: f32, player_h: f32, acts: &mut Vec<Act>) {
        let full = self.view == View::Queue;
        let in_mix = self.mix.is_some();
        let played = self.mix.as_ref().map_or(0, |m| m.done.len());
        let current = usize::from(self.now.is_some());
        let manual = self.user_q.len();
        let upcoming = self.up_next.len();
        let cur_n = played + current;
        let total = cur_n + manual + upcoming;
        let header = manual > 0;
        let next_header = !in_mix && upcoming > 0 && !self.up_next_name.is_empty() && cur_n + manual > 0;
        let first_manual = cur_n + usize::from(header);
        let first_next = first_manual + manual + usize::from(next_header);
        let rows = first_next + upcoming;
        let empty = manual + upcoming == 0;

        // header
        let title = match &self.mix {
            Some(m) => m.title.clone(),
            None if !self.up_next_name.is_empty() => self.up_next_name.clone(),
            None => "Queue".to_string(),
        };
        let open = full || self.panel_open;
        let head_h = 76.0;
        let list_h = if full {
            (player_h - head_h).max(80.0)
        } else if open {
            (player_h - head_h).clamp(220.0, 560.0).min((rows + usize::from(empty)) as f32 * 64.0 + 16.0).max(80.0)
        } else { 0.0 };
        let (frame, _) = ui.allocate_exact_size(vec2(w, head_h + list_h), Sense::hover());
        let head = Rect::from_min_size(frame.min, vec2(w, head_h));
        let round = if open { CornerRadius { nw: 8, ne: 8, sw: 0, se: 0 } } else { CornerRadius::same(8) };
        ui.painter().rect_filled(head, round, RAISED);
        text(ui, pos2(head.left() + 16.0, head.top() + 12.0), &title, font(18.0, W::Bold), TEXT, w - 108.0, 1);
        let sub = if current == 0 { songs(total) } else { format!("{} \u{b7} {} / {}", if in_mix { "Mix" } else { "Queue" }, cur_n, total) };
        text(ui, pos2(head.left() + 16.0, head.top() + 44.0), &sub, font(12.0, W::Regular), DIM, w * 0.45, 1);
        let more_rect = Rect::from_center_size(pos2(head.right() - 66.0, head.top() + 22.0), vec2(34.0, 34.0));
        let more = more_button(ui, more_rect, ui.scope_id().with("queue-more"), true).on_hover_text("Queue options");
        egui::Popup::menu(&more).show(|ui| {
            let item = |name: &str| egui::Button::new(egui::RichText::new(name.to_owned()).size(14.0)).frame(false).min_size(vec2(210.0, 32.0));
            if ui.add_enabled(!empty || current > 0, item("Save queue as playlist")).on_hover_text("Current song and upcoming songs").clicked() {
                acts.push(Act::SaveQueue);
                ui.close();
            }
            if ui.add_enabled(!empty || self.radio_for.is_some(), item("Clear upcoming songs")).on_hover_text("Also turns off Autoplay").clicked() {
                acts.push(Act::ClearQueue(true));
                ui.close();
            }
        });
        let ch = Rect::from_center_size(pos2(head.right() - 28.0, head.top() + 22.0), vec2(34.0, 34.0));
        if round_button_at(ui, ch, ui.scope_id().with("panel-open"), if open { ic::CLOSE } else { ic::CHEV_DOWN }, 13.0, false, if open { "Close queue" } else { "Show queue" }).clicked() {
            if full { self.go_back(); } else { self.panel_open = !open; }
        }
        // Autoplay switch
        let sw = Rect::from_min_size(pos2(head.right() - 52.0, head.top() + 46.0), vec2(36.0, 14.0));
        let lab = "Autoplay";
        let lw = text_width(ui, lab, font(12.0, W::Regular));
        ui.painter().text(pos2(sw.left() - 8.0, sw.center().y), Align2::RIGHT_CENTER, lab, font(12.0, W::Regular), DIM);
        let resp = ui.interact(sw.expand2(vec2(lw / 2.0 + 8.0, 6.0)).translate(vec2(-lw / 2.0 - 4.0, 0.0)), ui.scope_id().with("autoplay"), Sense::click());
        let on = self.set.autoplay;
        ui.painter().rect_filled(sw, 7.0, if on { ACCENT.gamma_multiply(0.45) } else { Color32::from_rgb(80, 80, 80) });
        let knob = if on { pos2(sw.right() - 7.0, sw.center().y) } else { pos2(sw.left() + 7.0, sw.center().y) };
        ui.painter().circle_filled(knob, 9.0, if on { ACCENT } else { Color32::from_rgb(200, 200, 200) });
        if resp.clicked() {
            self.set_autoplay(!on);
            return; // Switching Autoplay may have removed upcoming rows.
        }
        if !open {
            return;
        }
        let list = Rect::from_min_max(pos2(frame.left(), head.bottom()), frame.max);
        ui.painter().rect_stroke(frame, 8.0, Stroke::new(1.0, LINE), StrokeKind::Inside);
        ui.scope_builder(egui::UiBuilder::new().max_rect(list.shrink2(vec2(1.0, 6.0))), |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let mut scroll = egui::ScrollArea::vertical().id_salt(("panel", full)).auto_shrink([false, false]);
            if let Some(t) = &self.now && self.mix_scrolled.as_deref() != Some(t.id.as_str()) {
                self.mix_scrolled = Some(t.id.clone());
                scroll = scroll.vertical_scroll_offset((played as f32 * 64.0 - (list_h - 64.0) / 2.0).max(0.0));
            }
            scroll.show_rows(ui, 64.0, rows + usize::from(empty), |ui, range| {
                let rw = ui.available_width();
                for k in range {
                    if k == rows || (header && k == cur_n) || (next_header && k + 1 == first_next) {
                        let (hr, _) = ui.allocate_exact_size(vec2(rw, 64.0), Sense::hover());
                        if k == rows {
                            let label = if self.radio_for.is_some() { "Finding songs..." } else { "Nothing next" };
                            ui.painter().text(pos2(hr.left() + 16.0, hr.center().y), Align2::LEFT_CENTER, label, font(13.0, W::Regular), DIM);
                        } else if header && k == cur_n {
                            ui.painter().text(pos2(hr.left() + 16.0, hr.center().y), Align2::LEFT_CENTER, format!("Next in queue · {manual}"), font(14.0, W::Medium), TEXT);
                            let cr = Rect::from_center_size(pos2(hr.right() - 36.0, hr.center().y), vec2(56.0, 32.0));
                            let c = ui.interact(cr, ui.scope_id().with("clear-q"), Sense::click());
                            ui.painter().text(cr.center(), Align2::CENTER_CENTER, "Clear", font(13.0, W::Medium), if c.hovered() { TEXT } else { ACCENT });
                            if c.clicked() { acts.push(Act::ClearQueue(false)); }
                        } else {
                            text(ui, pos2(hr.left() + 16.0, hr.center().y - 10.0), &format!("Next from {}", self.up_next_name), font(14.0, W::Medium), TEXT, rw - 32.0, 1);
                        }
                        continue;
                    }
                    let (track, src, i, n) = if k < played {
                        (self.mix.as_ref().and_then(|m| m.done.get(k)), Src::Mix, k, k + 1)
                    } else if k < cur_n {
                        (self.now.as_ref(), Src::Mix, played, cur_n)
                    } else if k < first_next {
                        let i = k - first_manual;
                        (self.user_q.get(i), Src::UserQueue, i, cur_n + i + 1)
                    } else {
                        let i = k - first_next;
                        (self.up_next.get(i), Src::UpNext, i, cur_n + manual + i + 1)
                    };
                    if let Some(t) = track.cloned() {
                        let row = Row { t: &t, src, i, n, current: k == played && current > 0 };
                        if let Some(a) = self.panel_row(ui, rw, &row) { acts.push(a); }
                    }
                }
            });
        });
    }

    fn panel_row(&mut self, ui: &mut Ui, w: f32, row: &Row) -> Option<Act> {
        let (rr, resp) = ui.allocate_exact_size(vec2(w, 64.0), Sense::click());
        if !ui.is_rect_visible(rr) {
            return None;
        }
        if row.current {
            ui.painter().rect_filled(rr, 0.0, Color32::from_rgb(40, 34, 30));
            ui.painter().rect_filled(Rect::from_min_size(rr.min, vec2(3.0, rr.height())), 0.0, ACCENT);
        } else if resp.hovered() {
            ui.painter().rect_filled(rr, 0.0, CHIP);
        }
        let mc = pos2(rr.left() + 16.0, rr.center().y);
        if row.current {
            let loading = self.loading.as_ref().is_some_and(|l| l.track.id == row.t.id);
            if loading {
                egui::Spinner::new().size(12.0).color(ACCENT).paint_at(ui, Rect::from_center_size(mc, vec2(12.0, 12.0)));
            } else {
                icon_at(ui, mc, if self.paused { ic::PLAY } else { ic::VOLUME }, 11.0, ACCENT);
            }
        } else if resp.hovered() {
            icon_at(ui, mc, ic::PLAY, 10.0, DIM);
        } else {
            ui.painter().text(mc, Align2::CENTER_CENTER, row.n.to_string(), font(12.0, W::Regular), DIM);
        }
        let img = Rect::from_min_size(pos2(rr.left() + 32.0, rr.top() + 4.0), vec2(100.0, 56.0));
        self.thumb(ui, &row.t.id, img, Size::Row, R_ROW);
        if let Some(s) = row.t.secs {
            duration_badge(ui, img, &fmt_time(s as f64), false);
        }
        let x = img.right() + 8.0;
        let tw = rr.right() - x - 32.0;
        let tr = text(ui, pos2(x, rr.top() + 6.0), &row.t.title, font(14.0, W::Medium), if row.current { ACCENT } else { TEXT }, tw, 2);
        text(ui, pos2(x, tr.bottom() + 3.0), &row.t.artist, font(12.0, W::Regular), DIM, tw, 1);
        let mr = Rect::from_center_size(pos2(rr.right() - 16.0, rr.center().y), vec2(28.0, 28.0));
        let more = more_button(ui, mr, ui.scope_id().with(("panel-more", row.n)), resp.hovered());
        let mut act = None;
        let src = (!matches!(row.src, Src::Mix)).then_some(&row.src);
        egui::Popup::menu(&more).show(|ui| {
            ui.set_min_width(220.0);
            act = self.track_menu(ui, row.t, src, row.i);
        });
        resp.context_menu(|ui| {
            ui.set_min_width(220.0);
            act = self.track_menu(ui, row.t, src, row.i);
        });
        if act.is_some() {
            return act;
        }
        self.prefetch_on_hover(&resp, &row.t.id);
        if resp.clicked() && !more.clicked() {
            if row.current {
                return Some(Act::Toggle);
            }
            return Some(Act::Play(row.src.clone(), row.i));
        }
        None
    }
}
