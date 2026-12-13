//! The frame around every page (laid out like YouTube's): the top bar (guide button,
//! mark, search box, a few icons), the guide on the left (full, or the mini rail), the
//! player bar along the bottom (the app's anchor), the mini player and the snackbar.
use egui::{Align2, Color32, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

use super::look::*;
use super::{Act, App, SleepTimer, Tab, View};
use std::time::{Duration, Instant};
use crate::art::Size;
use crate::settings::Repeat;
use crate::yt::Kind;

pub const TOP_H: f32 = 56.0;
pub const BAR_H: f32 = 72.0;
const GUIDE_W: f32 = 240.0;
const RAIL_W: f32 = 72.0;
/// Narrower than this (points), the guide shows as the rail.
const NARROW: f32 = 1000.0;

impl App {
    // ----- top bar -----

    pub(super) fn top_bar(&mut self, ui: &mut Ui) {
        egui::Panel::top("top").exact_size(TOP_H).frame(egui::Frame::new().fill(BG)).show(ui, |ui| {
            let r = ui.max_rect();
            let cy = r.center().y;
            // guide button + mark
            let mb = Rect::from_center_size(pos2(r.left() + 36.0, cy), vec2(40.0, 40.0));
            if round_button_at(ui, mb, ui.scope_id().with("guide-btn"), ic::MENU, 18.0, false, "").clicked() {
                // (narrow windows show the rail; the button opens the full guide over it)
                if self.view == View::Watch || ui.ctx().content_rect().width() < NARROW {
                    self.watch_guide = !self.watch_guide;
                } else {
                    self.set.guide_mini = !self.set.guide_mini;
                    self.dirty();
                }
            }
            let compact = r.width() < 860.0;
            let logo = Rect::from_min_size(pos2(r.left() + 72.0, cy - 14.0), vec2(if compact { 32.0 } else { 150.0 }, 28.0));
            let lr = ui.interact(logo, ui.scope_id().with("logo"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
            mark(ui, pos2(logo.left() + 15.0, cy));
            if !compact {
                ui.painter().text(pos2(logo.left() + 38.0, cy), Align2::LEFT_CENTER, "Siege Music", font(18.0, W::Bold), TEXT);
            }
            if lr.clicked() {
                self.go(View::Home);
            }

            // right: listen together, equalizer, mini player, downloads
            let mut x = r.right() - 24.0;
            let mut slot = |w: f32| {
                let rr = Rect::from_center_size(pos2(x - w / 2.0, cy), vec2(w, 40.0));
                x -= w + 4.0;
                rr
            };
            let mini = slot(40.0);
            if round_button_at(ui, mini, ui.scope_id().with("mini"), ic::MINI, 16.0, false, "Mini player").clicked() {
                self.toggle_mini();
            }
            let eq_r = slot(40.0);
            let eq_btn = round_button_at(ui, eq_r, ui.scope_id().with("eq"), ic::EQ, 16.0, self.set.eq_on, "Equalizer");
            let eq_open = egui::Popup::from_toggle_button_response(&eq_btn)
                .align(egui::RectAlign::BOTTOM_END)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| self.eq_panel(ui))
                .is_some();
            let tg_r = slot(40.0);
            let tg_btn = round_button_at(ui, tg_r, ui.scope_id().with("tg"), ic::PEOPLE, 16.0, self.together.is_some(), "Listen together");
            if let Some(tg) = &self.together
                && !tg.up
            {
                ui.painter().circle_filled(tg_r.center() + vec2(11.0, -11.0), 3.5, WARN);
            }
            let tg_open = egui::Popup::from_toggle_button_response(&tg_btn)
                .align(egui::RectAlign::BOTTOM_END)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| self.together_panel(ui))
                .is_some();
            let timer = slot(40.0);
            let timer_btn = round_button_at(ui, timer, ui.scope_id().with("sleep"), ic::TIMER, 17.0, self.sleep != SleepTimer::Off, &self.sleep_label());
            let sleep_open = egui::Popup::from_toggle_button_response(&timer_btn)
                .align(egui::RectAlign::BOTTOM_END)
                .show(|ui| self.sleep_menu(ui))
                .is_some();
            self.top_popup_open = eq_open || tg_open || sleep_open;
            if self.now.is_some() || !self.up_next.is_empty() || !self.user_q.is_empty() || self.view == View::Queue {
                let queue = slot(40.0);
                let active = self.view == View::Queue;
                if round_button_at(ui, queue, ui.scope_id().with("queue"), ic::PLAYLIST, 17.0, active, "Queue").clicked() {
                    if active { self.go_back(); } else { self.go(View::Queue); }
                }
            }
            if self.dl_active.is_some() || !self.dl_queue.is_empty() {
                let dr = slot(40.0);
                let tip = if self.gaming { "Downloads wait while a game is running" } else { "Downloading" };
                if round_button_at(ui, dr, ui.scope_id().with("dl"), ic::DOWNLOAD, 16.0, true, tip).clicked() {
                    self.go(View::Downloads);
                }
                if let Some(j) = &self.dl_active {
                    // progress ring as an arc of dots: a plain bar under the icon
                    let f = j.progress.fraction();
                    let b = Rect::from_min_size(pos2(dr.left() + 10.0, dr.bottom() - 7.0), vec2(20.0, 2.0));
                    ui.painter().rect_filled(b, 1.0, LINE);
                    ui.painter().rect_filled(Rect::from_min_size(b.min, vec2(20.0 * f, 2.0)), 1.0, if self.gaming { WARN } else { ACCENT });
                }
            }
            if let crate::update::State::Ready(found) = self.upd.state().0 {
                let ur = slot(40.0);
                let tip = format!("Download Siege Music {}", found.version);
                if round_button_at(ui, ur, ui.scope_id().with("update"), ic::UPDATE, 16.0, true, &tip).clicked() {
                    self.download_update();
                }
            }
            let right_edge = x;

            // the search box, centred
            let max_w = 640.0;
            let left_edge = logo.right() + 16.0;
            let back_w = if self.back.is_empty() { 0.0 } else { 48.0 };
            let room = (right_edge - left_edge - 16.0 - back_w).max(200.0);
            let w = room.min(max_w);
            let mut sx = r.center().x - w / 2.0;
            sx = sx.clamp(left_edge + back_w, (right_edge - 16.0 - w).max(left_edge + back_w));
            if back_w > 0.0 {
                let br = Rect::from_center_size(pos2(sx - 28.0, cy), vec2(40.0, 40.0));
                if round_button_at(ui, br, ui.scope_id().with("back"), ic::BACK, 16.0, false, "Back (Alt+Left)").clicked() {
                    self.go_back();
                }
            }
            let sbox = Rect::from_min_size(pos2(sx, cy - 20.0), vec2(w, 40.0));
            self.search_box(ui, sbox);
        });
    }

    fn sleep_label(&self) -> String {
        match self.sleep {
            SleepTimer::Off => "Sleep timer".into(),
            SleepTimer::EndOfSong => "Sleep timer · End of song".into(),
            SleepTimer::Until(deadline) => {
                let secs = deadline.saturating_duration_since(Instant::now()).as_secs();
                format!("Sleep timer · {}:{:02}", secs / 60, secs % 60)
            }
        }
    }

    fn sleep_menu(&mut self, ui: &mut Ui) {
        ui.set_min_width(202.0);
        if matches!(self.sleep, SleepTimer::Until(_)) {
            ui.ctx().request_repaint_after(Duration::from_secs(1));
        }
        ui.label(egui::RichText::new(self.sleep_label()).font(font(14.0, W::Medium)).color(TEXT));
        ui.separator();
        let button = |label: &str| egui::Button::new(egui::RichText::new(label.to_owned()).size(14.0)).frame(false).min_size(vec2(202.0, 30.0));
        if ui.add_enabled(self.now.is_some() && !self.waiting_radio, button("End of song")).clicked() {
            self.set_sleep(SleepTimer::EndOfSong);
            self.say("Playback will stop after this song");
            ui.close();
        }
        for minutes in [15, 30, 45, 60, 90] {
            if ui.add(button(&format!("{minutes} minutes"))).clicked() {
                self.set_sleep(SleepTimer::Until(Instant::now() + Duration::from_secs(minutes * 60)));
                self.say(format!("Playback will pause in {minutes} minutes"));
                ui.close();
            }
        }
        if self.sleep != SleepTimer::Off && ui.add(button("Cancel timer")).clicked() {
            self.set_sleep(SleepTimer::Off);
            self.say("Sleep timer cancelled");
            ui.close();
        }
    }

    fn search_box(&mut self, ui: &mut Ui, sbox: Rect) {
        // one rounded box: the magnifier (it searches) on the left, the clear button right
        let input = sbox;
        let btn = Rect::from_min_size(sbox.min, vec2(44.0, sbox.height()));
        let p = ui.painter();
        p.rect_filled(input, 8.0, SEARCH_BG);
        let has = !self.query.is_empty();
        let clear_w = if has { 40.0 } else { 0.0 };
        let edit_rect = Rect::from_min_max(pos2(btn.right(), input.top()), pos2(input.right() - 8.0 - clear_w, input.bottom()));
        let edit = egui::TextEdit::singleline(&mut self.query)
            .id(egui::Id::unique("search-box"))
            .hint_text(egui::RichText::new(if self.tab == Tab::Library { "Search library" } else { "Search" }).color(FAINT))
            .frame(egui::Frame::NONE)
            .margin(egui::Margin::ZERO)
            .align(egui::Align2::LEFT_CENTER)
            .font(font(15.0, W::Regular))
            .text_color(TEXT)
            .desired_width(edit_rect.width());
        let r = ui.put(edit_rect, edit);
        let focused = r.has_focus();
        let border = if focused { ACCENT } else { SEARCH_LINE };
        ui.painter().rect_stroke(input, 8.0, Stroke::new(1.0, border), StrokeKind::Inside);
        let br = ui.interact(btn, ui.scope_id().with("search-go"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        icon_at(ui, btn.center() + vec2(2.0, 0.0), ic::SEARCH, 16.0, if focused || br.hovered() { TEXT } else { DIM });
        if has {
            let cr = Rect::from_center_size(pos2(input.right() - 24.0, input.center().y), vec2(32.0, 32.0));
            if round_button_at(ui, cr, ui.scope_id().with("search-clear"), ic::CLOSE, 13.0, false, "").clicked() {
                self.query.clear();
                self.suggest.clear();
                self.suggest_for.clear();
                self.typed_at = None;
                self.focus_search = true;
            }
        }
        if self.focus_search {
            r.request_focus();
            self.focus_search = false;
        }
        if r.changed() {
            self.typed_at = (self.tab != Tab::Library && !self.query.trim().is_empty()).then(Instant::now);
            if self.view != View::Search && !self.query.trim().is_empty() {
                self.go(View::Search);
            }
        }
        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if enter || br.clicked() {
            self.typed_at = None;
            self.suggest_open = false;
            if !self.searching.contains_key(&self.tab) { self.searched.remove(&self.tab); }
            self.search(self.tab);
        }
        if (focused || r.lost_focus()) && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.suggest_open = false;
            self.typed_at = None;
            r.surrender_focus();
        } else if (r.gained_focus() || r.changed()) && !enter {
            self.suggest_open = self.tab != Tab::Library;
        }
        if !focused && !r.lost_focus() && ui.input(|i| i.pointer.any_pressed()) && !self.suggest_hover {
            self.suggest_open = false;
        }
        // suggestions under the box
        self.suggest_hover = false;
        let q = self.query.trim().to_string();
        // (open until a click elsewhere, Enter, a pick or another page closes it)
        if self.tab != Tab::Library && self.suggest_open && !q.is_empty() && self.suggest_for == q && !self.suggest.is_empty() {
            let list: Vec<String> = self.suggest.iter().take(8).cloned().collect();
            let mut pick = None;
            let area = egui::Area::new(egui::Id::unique("suggest")).order(egui::Order::Foreground).fixed_pos(pos2(input.left(), sbox.bottom() + 4.0));
            let resp = area.show(ui.ctx(), |ui| {
                egui::Frame::new().fill(RAISED).stroke(Stroke::new(1.0, LINE)).corner_radius(8).inner_margin(egui::Margin::symmetric(0, 8)).show(ui, |ui| {
                    ui.set_width(input.width());
                    for s in &list {
                        let (rr, resp) = ui.allocate_exact_size(vec2(input.width(), 32.0), Sense::click());
                        if resp.hovered() {
                            ui.painter().rect_filled(rr, 0.0, CHIP_HOVER);
                        }
                        icon_at(ui, pos2(rr.left() + 26.0, rr.center().y), ic::SEARCH, 14.0, TEXT);
                        text(ui, pos2(rr.left() + 52.0, rr.center().y - 10.0), s, font(15.0, W::Regular), TEXT, rr.width() - 70.0, 1);
                        if resp.clicked() {
                            pick = Some(s.clone());
                        }
                    }
                });
            });
            self.suggest_hover = resp.response.hovered() || resp.response.contains_pointer();
            if let Some(s) = pick {
                self.query = s;
                self.typed_at = None;
                self.suggest_open = false;
                self.search(self.tab);
            }
        }
    }

    // ----- guide -----

    pub(super) fn guide(&mut self, ui: &mut Ui) {
        let narrow = ui.ctx().content_rect().width() < NARROW;
        let mini = self.view != View::Watch && if narrow { !self.watch_guide } else { self.set.guide_mini };
        if mini {
            egui::Panel::left("rail").exact_size(RAIL_W).frame(egui::Frame::new().fill(SIDE).inner_margin(egui::Margin::symmetric(4, 4))).show(ui, |ui| {
                for (i, label, v) in [(ic::HOME, "Home", View::Home), (ic::EXPLORE, "Explore", View::Explore), (ic::LIBRARY, "You", View::Library), (ic::DOWNLOAD, "Downloads", View::Downloads)] {
                    let (rect, resp) = ui.allocate_exact_size(vec2(64.0, 74.0), Sense::click());
                    if resp.hovered() {
                        ui.painter().rect_filled(rect, 6.0, CHIP);
                    }
                    let on = self.view == v || (v == View::Explore && matches!(self.view, View::Genre(..)));
                    icon_at(ui, pos2(rect.center().x, rect.top() + 28.0), i, 20.0, if on { ACCENT } else { TEXT });
                    ui.painter().text(pos2(rect.center().x, rect.top() + 52.0), Align2::CENTER_CENTER, label, font(10.0, if on { W::Medium } else { W::Regular }), if on { ACCENT } else { DIM });
                    if resp.clicked() {
                        self.go(v);
                    }
                }
            });
            return;
        }
        egui::Panel::left("guide").exact_size(GUIDE_W).frame(egui::Frame::new().fill(SIDE).inner_margin(egui::Margin { left: 12, right: 4, top: 4, bottom: 8 })).show(ui, |ui| {
            egui::ScrollArea::vertical().id_salt("guide").auto_shrink([false, false]).scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let w = GUIDE_W - 28.0;
                if self.guide_item(ui, w, ic::HOME, "Home", self.view == View::Home, "") {
                    self.go(View::Home);
                }
                if self.guide_item(ui, w, ic::EXPLORE, "Explore", matches!(self.view, View::Explore | View::Genre(..)), "") {
                    self.go(View::Explore);
                }
                separator(ui, w);
                // "You >": the library page
                let (hr, hresp) = ui.allocate_exact_size(vec2(w, 40.0), Sense::click());
                let lib_on = self.view == View::Library;
                if hresp.hovered() || lib_on {
                    ui.painter().rect_filled(hr, 6.0, CHIP);
                }
                let col = if lib_on { ACCENT } else { TEXT };
                ui.painter().text(pos2(hr.left() + 12.0, hr.center().y), Align2::LEFT_CENTER, "You", font(16.0, W::Bold), col);
                icon_at(ui, pos2(hr.left() + 52.0, hr.center().y + 1.0), ic::CHEV_RIGHT, 11.0, col);
                if hresp.clicked() {
                    self.go(View::Library);
                }
                if self.guide_item(ui, w, ic::HISTORY, "History", self.view == View::Recent, "") {
                    self.go(View::Recent);
                }
                if self.guide_item(ui, w, ic::LIKE, "Liked songs", self.view == View::Liked, "") {
                    self.go(View::Liked);
                }
                let dl_note = match &self.dl_active {
                    Some(j) => format!("{:.0}%", j.progress.fraction() * 100.0),
                    None => String::new(),
                };
                if self.guide_item(ui, w, ic::DOWNLOAD, "Downloads", self.view == View::Downloads, &dl_note) {
                    self.go(View::Downloads);
                }
                let names: Vec<String> = self.lib.playlists.iter().map(|p| p.name.clone()).collect();
                for (i, name) in names.iter().enumerate() {
                    if self.guide_item(ui, w, ic::PLAYLIST, name, self.view == View::Playlist(i), "") {
                        self.go(View::Playlist(i));
                    }
                }
                if self.guide_item(ui, w, ic::ADD, "New playlist", false, "") {
                    let i = self.lib.create("");
                    self.save_lib();
                    self.renaming = Some((i, self.lib.playlists[i].name.clone()));
                    self.go(View::Playlist(i));
                }
            });
        });
    }

    fn guide_item(&mut self, ui: &mut Ui, w: f32, i: Ic, label: &str, on: bool, note: &str) -> bool {
        let (rect, resp) = ui.allocate_exact_size(vec2(w, 40.0), Sense::click());
        if on {
            ui.painter().rect_filled(rect, 6.0, if resp.hovered() { CHIP_HOVER } else { CHIP });
            ui.painter().rect_filled(Rect::from_min_size(pos2(rect.left(), rect.top() + 10.0), vec2(3.0, rect.height() - 20.0)), 1.5, ACCENT);
        } else if resp.hovered() {
            ui.painter().rect_filled(rect, 6.0, CHIP);
        }
        icon_at(ui, pos2(rect.left() + 24.0, rect.center().y), i, 18.0, if on { ACCENT } else { TEXT });
        let nw = if note.is_empty() { 0.0 } else { 40.0 };
        text(ui, pos2(rect.left() + 60.0, rect.center().y - 10.0), label, font(14.0, if on { W::Medium } else { W::Regular }), TEXT, rect.width() - 68.0 - nw, 1);
        if !note.is_empty() {
            ui.painter().text(pos2(rect.right() - 10.0, rect.center().y), Align2::RIGHT_CENTER, note, font(12.0, W::Regular), DIM);
        }
        resp.clicked()
    }

    // ----- the player bar -----

    pub(super) fn player_bar(&mut self, ui: &mut Ui) {
        let shown = self.loading.as_ref().map(|l| l.track.clone()).or_else(|| self.now.clone());
        let Some(t) = shown else { return };
        egui::Panel::bottom("bar").exact_size(BAR_H).frame(egui::Frame::new().fill(SIDE)).show(ui, |ui| {
            let r = ui.max_rect();
            // the whole bar opens the watch page (controls on it take their own clicks)
            let bg = ui.interact(r, ui.scope_id().with("bar-bg"), Sense::click());
            if bg.clicked() {
                self.toggle_watch();
            }
            let cy = r.center().y + 2.0;

            // left: previous, play / pause, next, time
            let mut x = r.left() + 8.0;
            let prev = Rect::from_center_size(pos2(x + 20.0, cy), vec2(40.0, 40.0));
            if round_button_at(ui, prev, ui.scope_id().with("prev"), ic::PREV, 18.0, false, "Previous (Ctrl+Left)").clicked() {
                self.prev();
            }
            x += 44.0;
            let play = Rect::from_center_size(pos2(x + 24.0, cy), vec2(48.0, 48.0));
            let playing = (self.now_slot.is_some() || self.loading.is_some() || self.waiting_radio) && !self.paused;
            if (self.loading.is_some() || self.waiting_radio) && playing {
                let pr = ui.interact(play, ui.scope_id().with("play"), Sense::click()).on_hover_text("Pause (Space)");
                egui::Spinner::new().size(40.0).color(ACCENT).paint_at(ui, play.shrink(4.0));
                icon_at(ui, play.center(), ic::PAUSE, 15.0, TEXT);
                if pr.clicked() { self.pause(); }
            } else {
                // the accent play button: the player's anchor
                let pr = ui.interact(play, ui.scope_id().with("play"), Sense::click()).on_hover_text("Play / pause (Space)");
                ui.painter().circle_filled(play.center(), 22.0, if pr.hovered() { ACCENT_HOT } else { ACCENT });
                icon_at(ui, play.center() + vec2(if playing { 0.0 } else { 1.5 }, 0.0), if playing { ic::PAUSE } else { ic::PLAY }, 20.0, ON_ACCENT);
                if pr.clicked() {
                    self.toggle();
                }
            }
            x += 52.0;
            let next = Rect::from_center_size(pos2(x + 20.0, cy), vec2(40.0, 40.0));
            if round_button_at(ui, next, ui.scope_id().with("next"), ic::NEXT, 18.0, false, "Next (Ctrl+Right)").clicked() {
                self.next();
            }
            x += 52.0;
            let dur = self.duration();
            let pos = self.shown_pos();
            let shown_pos = self.seek_preview.map(|f| f as f64 * dur).unwrap_or(pos);
            ui.painter().text(pos2(x, cy), Align2::LEFT_CENTER, format!("{} / {}", fmt_time(shown_pos), fmt_time(dur)), font(12.0, W::Regular), DIM);

            // right: video, volume, repeat, shuffle, open / close the watch page
            let mut rx = r.right() - 12.0;
            let mut slot = |w: f32| {
                let rr = Rect::from_center_size(pos2(rx - w / 2.0, cy), vec2(w, 40.0));
                rx -= w;
                rr
            };
            let on_watch = self.view == View::Watch;
            let ex = slot(40.0);
            if round_button_at(ui, ex, ui.scope_id().with("expand"), if on_watch { ic::CHEV_DOWN } else { ic::CHEV_UP }, 14.0, false, "").clicked() {
                self.toggle_watch();
            }
            let sh = slot(40.0);
            if round_button_at(ui, sh, ui.scope_id().with("shuffle"), ic::SHUFFLE, 16.0, self.set.shuffle, "Shuffle").clicked() {
                let on = !self.set.shuffle;
                self.set_shuffle(on);
            }
            let rp = slot(40.0);
            let (ri, rtip) = match self.set.repeat {
                Repeat::Off => (ic::REPEAT, "Repeat: off"),
                Repeat::All => (ic::REPEAT, "Repeat: all"),
                Repeat::One => (ic::REPEAT1, "Repeat: this song"),
            };
            if round_button_at(ui, rp, ui.scope_id().with("repeat"), ri, 16.0, self.set.repeat != Repeat::Off, rtip).clicked() {
                self.set.repeat = match self.set.repeat {
                    Repeat::Off => Repeat::All,
                    Repeat::All => Repeat::One,
                    Repeat::One => Repeat::Off,
                };
                self.drop_preload();
                self.dirty();
            }
            // narrow: no volume slider (the mute button and the keys stay), no like button
            // (it's in ⋮): the song keeps room for its name
            let narrow = r.width() < 900.0;
            if !narrow {
                let vol_w = 90.0;
                let vs = Rect::from_center_size(pos2(rx - vol_w / 2.0 - 4.0, cy), vec2(vol_w, 16.0));
                rx -= vol_w + 8.0;
                let v = ui.scope_builder(egui::UiBuilder::new().max_rect(vs), |ui| slider_bar(ui, vol_w, self.set.volume)).inner;
                if let Some(v) = v {
                    self.set_volume(v);
                }
            }
            let vb = Rect::from_center_size(pos2(rx - 20.0, cy), vec2(40.0, 40.0));
            rx -= 40.0;
            if round_button_at(ui, vb, ui.scope_id().with("mute"), if self.set.volume <= 0.0 { ic::MUTE } else { ic::VOLUME }, 16.0, false, "Mute (Ctrl+M)").clicked() {
                self.mute();
            }
            let vid = Rect::from_center_size(pos2(rx - 20.0, cy), vec2(40.0, 40.0));
            rx -= 44.0;
            let popped = self.video.as_ref().is_some_and(|v| !v.embedded);
            if round_button_at(ui, vid, ui.scope_id().with("video"), ic::VIDEO, 16.0, on_watch || popped, if on_watch { "Home" } else { "Video" }).clicked() {
                self.go(if on_watch { View::Home } else { View::Watch });
            }

            // middle: the song
            let mid_l = (x + 110.0).max(r.left() + 280.0);
            let mid_r = rx - 16.0;
            let mid_w = (mid_r - mid_l).min(560.0);
            let ml = mid_l + ((mid_r - mid_l) - mid_w) / 2.0;
            let img = Rect::from_min_size(pos2(ml, cy - 20.0), vec2(40.0, 40.0));
            self.thumb(ui, &t.id, img, Size::Row, R_ROW);
            let tx = img.right() + 16.0;
            let tw = (ml + mid_w - tx - if narrow { 44.0 } else { 88.0 }).max(40.0);
            let tr = text(ui, pos2(tx, cy - 21.0), &t.title, font(14.0, W::Medium), TEXT, tw, 1);
            let sub = if t.album.is_empty() || t.album == t.title { t.artist.clone() } else { format!("{} \u{b7} {}", t.artist, t.album) };
            let ar = text(ui, pos2(tx, cy + 1.0), &sub, font(14.0, W::Regular), DIM, tw, 1);
            let title_r = ui.interact(tr, ui.scope_id().with("bar-title"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
            if title_r.clicked() {
                self.toggle_watch();
            }
            if let Some(a) = t.artist_id.clone() {
                let ar = ui.interact(ar, ui.scope_id().with("bar-artist"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                if ar.clicked() {
                    self.go(View::Page(Kind::Artist, a));
                }
            }
            let liked = self.lib.is_liked(&t.id);
            let lk = Rect::from_center_size(pos2(ml + mid_w - 64.0, cy), vec2(40.0, 40.0));
            if !narrow && round_button_at(ui, lk, ui.scope_id().with("bar-like"), ic::LIKE, 16.0, liked, if liked { "Remove from Liked songs" } else { "Like (Ctrl+L)" }).clicked() {
                self.apply(Act::Like(t.clone()));
            }
            let mr = Rect::from_center_size(pos2(ml + mid_w - 22.0, cy), vec2(40.0, 40.0));
            let more = more_button(ui, mr, ui.scope_id().with("bar-more"), true);
            let mut act = None;
            egui::Popup::menu(&more).align(egui::RectAlign::TOP_END).show(|ui| {
                ui.set_min_width(220.0);
                act = self.track_menu(ui, &t, None, 0);
            });
            if let Some(a) = act {
                self.apply(a);
            }

            // the progress line along the top edge
            self.progress_line(ui, r, dur, pos);
        });
    }

    /// Where the song is now (paused at start-up: where it will resume).
    pub(super) fn shown_pos(&self) -> f64 {
        let dur = self.duration();
        let pos = if let Some(l) = &self.loading {
            l.seek_to.unwrap_or(l.start_at)
        } else {
            self.resume_at.unwrap_or_else(|| if self.now_slot.is_some() { self.deck.pos() } else { 0.0 })
        };
        // no length known (yet): the clock still runs
        if dur > 0.0 { pos.min(dur) } else { pos }
    }

    fn progress_line(&mut self, ui: &mut Ui, bar: Rect, dur: f64, pos: f64) {
        let hit = Rect::from_min_max(pos2(bar.left(), bar.top()), pos2(bar.right(), bar.top() + 10.0));
        let resp = ui.interact(hit, ui.scope_id().with("seek"), Sense::click_and_drag()).on_hover_cursor(egui::CursorIcon::PointingHand);
        let hot = resp.hovered() || resp.dragged();
        let h = if hot { 5.0 } else { 3.0 };
        let track = Rect::from_min_size(bar.min, vec2(bar.width(), h));
        let p = ui.painter();
        p.rect_filled(track, 0.0, Color32::from_rgb(70, 70, 70));
        if let Some(s) = &self.now_slot {
            let l = s.stream().progress();
            if l < 0.999 {
                p.rect_filled(Rect::from_min_size(track.min, vec2(track.width() * l.clamp(0.0, 1.0), h)), 0.0, Color32::from_rgb(110, 110, 110));
            }
        }
        if let Some(ptr) = resp.interact_pointer_pos().filter(|_| resp.dragged() || resp.clicked() || resp.drag_stopped()) {
            self.seek_preview = Some(((ptr.x - bar.left()) / bar.width()).clamp(0.0, 1.0));
        }
        let frac = self.seek_preview.unwrap_or(if dur > 0.0 { (pos / dur) as f32 } else { 0.0 }).clamp(0.0, 1.0);
        let x = bar.left() + bar.width() * frac;
        p.rect_filled(Rect::from_min_max(track.min, pos2(x, track.bottom())), 0.0, ACCENT);
        if hot {
            p.circle_filled(pos2(x, track.center().y), 7.0, ACCENT);
            if let Some(hp) = resp.hover_pos() {
                let at = ((hp.x - bar.left()) / bar.width()).clamp(0.0, 1.0) as f64 * dur;
                let s = fmt_time(at);
                let g = p.layout_no_wrap(s, font(12.0, W::Medium), TEXT);
                let b = Rect::from_center_size(pos2(hp.x.clamp(bar.left() + 24.0, bar.right() - 24.0), bar.top() + 22.0), g.size() + vec2(12.0, 6.0));
                p.rect_filled(b, 4.0, Color32::from_black_alpha(220));
                p.galley(b.min + vec2(6.0, 3.0), g, TEXT);
            }
        }
        if (resp.drag_stopped() || resp.clicked())
            && let Some(v) = self.seek_preview.take()
        {
            self.seek(v as f64 * dur);
        }
    }

    /// The watch page, or back from it.
    pub(super) fn toggle_watch(&mut self) {
        if self.view == View::Watch {
            self.go_back();
            if self.view == View::Watch {
                self.view = View::Home;
            }
        } else {
            self.go(View::Watch);
        }
    }

    // ----- mini player -----

    pub(super) fn mini_ui(&mut self, ui: &mut Ui) {
        egui::CentralPanel::default().frame(egui::Frame::new().fill(RAISED).inner_margin(egui::Margin::same(8))).show(ui, |ui| {
            let r = ui.max_rect();
            let shown = self.loading.as_ref().map(|l| l.track.clone()).or_else(|| self.now.clone());
            let img = Rect::from_min_size(r.min, vec2(r.height() * 16.0 / 9.0, r.height()));
            if let Some(t) = &shown {
                self.thumb(ui, &t.id, img, Size::Row, 4);
                let tx = img.right() + 10.0;
                let tw = r.right() - tx - 150.0;
                text(ui, pos2(tx, r.top() + 6.0), &t.title, font(14.0, W::Medium), TEXT, tw, 1);
                text(ui, pos2(tx, r.top() + 27.0), &t.artist, font(12.0, W::Regular), DIM, tw, 1);
                let dur = self.duration();
                if dur > 0.0 {
                    let pos = self.resume_at.unwrap_or_else(|| self.deck.pos());
                    let y = r.bottom() - 2.0;
                    ui.painter().line_segment([pos2(tx, y), pos2(r.right(), y)], Stroke::new(2.0, Color32::from_rgb(70, 70, 70)));
                    let x = tx + (r.right() - tx) * (pos / dur).clamp(0.0, 1.0) as f32;
                    ui.painter().line_segment([pos2(tx, y), pos2(x, y)], Stroke::new(2.0, ACCENT));
                }
            } else {
                text(ui, pos2(r.left() + 4.0, r.center().y - 9.0), "Nothing playing", font(13.0, W::Regular), FAINT, r.width() - 160.0, 1);
            }
            let cr = Rect::from_min_max(pos2(r.right() - 160.0, r.top()), pos2(r.right(), r.bottom() - 6.0));
            ui.scope_builder(egui::UiBuilder::new().max_rect(cr).layout(egui::Layout::right_to_left(egui::Align::Center)), |ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                if round_button(ui, ic::FULL, 32.0, 13.0, false, "Back to the full window").clicked() {
                    self.toggle_mini();
                }
                if round_button(ui, ic::PIN, 32.0, 13.0, self.set.on_top, "Keep on top").clicked() {
                    let on = !self.set.on_top;
                    self.set_on_top(on);
                }
                if round_button(ui, ic::NEXT, 32.0, 14.0, false, "Next").clicked() {
                    self.next();
                }
                let playing = (self.now_slot.is_some() || self.loading.is_some() || self.waiting_radio) && !self.paused;
                if round_button(ui, if playing { ic::PAUSE } else { ic::PLAY }, 36.0, 17.0, false, "Play / pause").clicked() {
                    self.toggle();
                }
                if round_button(ui, ic::PREV, 32.0, 14.0, false, "Previous").clicked() {
                    self.prev();
                }
            });
        });
    }

    /// The snackbar: bottom left, over the page.
    pub(super) fn toast(&mut self, ui: &mut Ui) {
        let Some((s, _)) = &self.status else { return };
        let s = s.clone();
        let screen = ui.ctx().content_rect();
        let has_bar = !self.set.mini && (self.now.is_some() || self.loading.is_some());
        let (pos, pivot) = if self.set.mini {
            (pos2(screen.center().x, screen.bottom() - 4.0), Align2::CENTER_BOTTOM)
        } else {
            (pos2(screen.left() + 24.0, screen.bottom() - if has_bar { BAR_H + 16.0 } else { 24.0 }), Align2::LEFT_BOTTOM)
        };
        let undo = self.undo.is_some();
        egui::Area::new(egui::Id::unique("toast")).order(egui::Order::Foreground).fixed_pos(pos).pivot(pivot).interactable(undo).show(ui.ctx(), |ui| {
            egui::Frame::new().fill(CHIP_HOVER).stroke(Stroke::new(1.0, Color32::from_rgb(64, 64, 64))).corner_radius(8).inner_margin(egui::Margin::symmetric(16, 12)).show(ui, |ui| {
                ui.set_max_width((screen.width() * 0.6).min(520.0));
                ui.horizontal(|ui| {
                    if undo && ui.add(egui::Button::new(egui::RichText::new("Undo").color(ACCENT).font(font(14.0, W::Medium))).frame(false)).clicked() {
                        self.undo_last();
                    }
                    ui.add(egui::Label::new(egui::RichText::new(s).color(TEXT).font(font(14.0, W::Regular))).truncate());
                });
            });
        });
    }

    /// The search tab names, as chips.
    pub(super) fn tab_name(tab: Tab) -> &'static str {
        match tab {
            Tab::Songs => "Songs",
            Tab::Videos => "Videos",
            Tab::Albums => "Albums",
            Tab::Artists => "Artists",
            Tab::Playlists => "Playlists",
            Tab::Library => "Library",
        }
    }
}

/// The Siege Music logo (assets/logo-64.rgba), made into a texture once.
pub(super) fn logo_texture(ctx: &egui::Context) -> egui::TextureHandle {
    static LOGO: std::sync::OnceLock<egui::TextureHandle> = std::sync::OnceLock::new();
    LOGO.get_or_init(|| {
        let img = egui::ColorImage::from_rgba_unmultiplied([64, 64], include_bytes!("../../assets/logo-64.rgba"));
        ctx.load_texture("logo", img, egui::TextureOptions::LINEAR)
    })
    .clone()
}

/// The Siege Music mark: the round logo, 30 points across, centred on `c`.
fn mark(ui: &Ui, c: egui::Pos2) {
    let tex = logo_texture(ui.ctx());
    let r = Rect::from_center_size(c, vec2(30.0, 30.0));
    ui.painter().image(tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
}

fn separator(ui: &mut Ui, w: f32) {
    let (r, _) = ui.allocate_exact_size(vec2(w, 25.0), Sense::hover());
    ui.painter().line_segment([pos2(r.left(), r.center().y), pos2(r.right(), r.center().y)], Stroke::new(1.0, LINE));
}
