//! Pages that are lists, like youtube.com's: search results (big thumbnails on the
//! left), an artist's channel page, playlist / album pages (the info panel on the
//! left, the songs on the right), History and the library ("You").
use egui::{Align2, Color32, Rect, Sense, Stroke, Ui, pos2, vec2};

use super::look::*;
use super::{Act, App, Src, Tab, View};
use crate::art::{self, Size};
use crate::feed::{self, Card};
use crate::yt::{Item, Kind, Track};

/// What a playlist page shows in its left panel.
pub(super) struct Info {
    pub title: String,
    /// Under the title, bold: the artist / channel.
    pub owner: String,
    /// "Album · 2024 · 12 songs".
    pub meta: String,
    pub cover: String,
    /// The cover is square (an album's): shown whole on its own colour.
    pub square: bool,
    pub src: Src,
    pub can_save: bool,
}

impl App {
    // ---------- the song menu (⋮ and right-click) ----------

    /// The menu for one song; `src`/`i`: where it is listed (for move / remove).
    pub(super) fn track_menu(&self, ui: &mut Ui, t: &Track, src: Option<&Src>, i: usize) -> Option<Act> {
        let mut out = None;
        let mut item = |ui: &mut Ui, label: &str, a: Act| {
            if ui.add(egui::Button::new(egui::RichText::new(label).size(14.0)).frame(false).min_size(vec2(200.0, 30.0))).clicked() {
                out = Some(a);
                ui.close();
            }
        };
        let liked = self.lib.is_liked(&t.id);
        let downloaded = self.dl.has(&t.id);
        item(ui, "Start mix", Act::StartMix(t.clone()));
        item(ui, "Play next", Act::PlayNext(t.clone()));
        item(ui, "Add to queue", Act::Queue(t.clone()));
        if self.lib.playlists.is_empty() {
            item(ui, "Save to new playlist", Act::NewPlaylistWith(t.clone()));
        } else {
            ui.menu_button(egui::RichText::new("Save to playlist").size(14.0), |ui| {
                item(ui, "New playlist", Act::NewPlaylistWith(t.clone()));
                ui.separator();
                egui::ScrollArea::vertical().id_salt("save-to").max_height(260.0).show(ui, |ui| {
                    ui.set_max_width(300.0);
                    for (pi, p) in self.lib.playlists.iter().enumerate() {
                        item(ui, &p.name, Act::AddTo(pi, t.clone()));
                    }
                });
            });
        }
        item(ui, if liked { "Remove from Liked songs" } else { "Like" }, Act::Like(t.clone()));
        if downloaded {
            item(ui, "Remove download", Act::Undownload(t.id.clone()));
        } else {
            item(ui, "Download", Act::Download(t.clone()));
        }
        item(ui, "Copy link", Act::Share(t.clone()));
        if let Some(a) = &t.artist_id {
            item(ui, "Go to artist", Act::Open(Kind::Artist, a.clone()));
        }
        if let Some(a) = &t.album_id {
            item(ui, "Go to album", Act::Open(Kind::Album, a.clone()));
        }
        let Some(src) = src else { return out };
        if matches!(src, Src::UserQueue | Src::UpNext | Src::Playlist(_)) {
            ui.separator();
            item(ui, "Move up", Act::Move(src.clone(), i, -1));
            item(ui, "Move down", Act::Move(src.clone(), i, 1));
        }
        let what = match src {
            Src::Playlist(_) => Some("Remove from this playlist"),
            Src::Recent => Some("Remove from history"),
            Src::UserQueue | Src::UpNext => Some("Remove from queue"),
            _ => None,
        };
        if let Some(w) = what {
            item(ui, w, Act::Remove(src.clone(), i));
        }
        out
    }

    /// A click on a song in a page: play it, and show it like YouTube does (the
    /// watch page). The song playing pauses / resumes instead.
    pub(super) fn click_song(&mut self, t: &Track, a: Act) {
        let playing = self.now.as_ref().is_some_and(|n| n.id == t.id) && self.loading.is_none();
        if playing {
            if self.view != View::Watch {
                self.go(View::Watch);
            } else {
                self.toggle();
            }
            return;
        }
        self.apply(a);
        self.go(View::Watch);
    }

    /// The overlay on a playing / loading / hovered thumbnail.
    pub(super) fn thumb_state(&self, ui: &Ui, img: Rect, id: &str, hovered: bool, r: f32) {
        let playing = self.now.as_ref().is_some_and(|n| n.id == id);
        let loading = self.loading.as_ref().is_some_and(|l| l.track.id == id);
        if loading {
            ui.painter().rect_filled(img, r, VEIL);
            egui::Spinner::new().size(18.0).color(TEXT).paint_at(ui, Rect::from_center_size(img.center(), vec2(18.0, 18.0)));
        } else if playing {
            ui.painter().rect_filled(img, r, VEIL);
            let i = if self.paused || self.resume_at.is_some() { ic::PLAY } else if hovered { ic::PAUSE } else { ic::VOLUME };
            icon_at(ui, img.center(), i, 18.0, TEXT);
        }
    }

    // ---------- rows ----------

    /// A search-results row: a big picture, the title, the artist, the album.
    pub(super) fn big_row(&mut self, ui: &mut Ui, t: &Track, i: usize, src: &Src, tw: f32) -> Option<Act> {
        let th = tw * 9.0 / 16.0;
        let w = ui.available_width();
        let (rect, resp) = ui.allocate_exact_size(vec2(w, th + 16.0), Sense::click());
        if !ui.is_rect_visible(rect) {
            return None;
        }
        let hovered = resp.hovered();
        let img = Rect::from_min_size(rect.min, vec2(tw, th));
        if hovered {
            ui.painter().rect_filled(Rect::from_min_max(rect.min - vec2(6.0, 6.0), pos2(rect.right() + 6.0, img.bottom() + 6.0)), 10.0, CHIP);
        }
        self.thumb(ui, &t.id, img, if tw > 170.0 { Size::Card } else { Size::Row }, R_PIC);
        let playing = self.now.as_ref().is_some_and(|n| n.id == t.id);
        let loading = self.loading.as_ref().is_some_and(|l| l.track.id == t.id);
        if loading {
            self.thumb_state(ui, img, &t.id, hovered, R_PIC as f32);
        } else if hovered || playing {
            play_badge(ui, img, playing && !self.paused);
        } else if let Some(s) = t.secs {
            duration_badge(ui, img, &fmt_time(s as f64), true);
        }
        let x = img.right() + 18.0;
        let text_w = rect.right() - x - 40.0;
        let tr = text(ui, pos2(x, rect.top() + 2.0), &t.title, font(17.0, W::Medium), if playing { ACCENT } else { TEXT }, text_w, 2);
        let ar = text(ui, pos2(x, tr.bottom() + 6.0), &t.artist, font(14.0, W::Regular), DIM, text_w, 1);
        let mut meta = Vec::new();
        if !t.album.is_empty() && t.album != t.title {
            meta.push(t.album.clone());
        }
        if self.dl.has(&t.id) {
            meta.push("Downloaded".to_string());
        }
        if !meta.is_empty() {
            text(ui, pos2(x, ar.bottom() + 2.0), &meta.join(" \u{b7} "), font(13.0, W::Regular), FAINT, text_w, 1);
        }
        self.row_end(ui, rect, resp, t, i, src, pos2(rect.right() - 20.0, rect.top() + 14.0))
    }

    /// The menu, hover prefetch and click of a song row.
    #[allow(clippy::too_many_arguments)]
    fn row_end(&mut self, ui: &mut Ui, rect: Rect, resp: egui::Response, t: &Track, i: usize, src: &Src, more_at: egui::Pos2) -> Option<Act> {
        let mr = Rect::from_center_size(more_at, vec2(32.0, 32.0));
        let more = more_button(ui, mr, ui.scope_id().with(("more", rect.min.x as i32, rect.min.y as i32)), resp.hovered());
        let mut menu_act = None;
        egui::Popup::menu(&more).show(|ui| {
            ui.set_min_width(220.0);
            menu_act = self.track_menu(ui, t, Some(src), i);
        });
        resp.context_menu(|ui| {
            ui.set_min_width(220.0);
            menu_act = self.track_menu(ui, t, Some(src), i);
        });
        if menu_act.is_some() {
            return menu_act;
        }
        self.prefetch_on_hover(&resp, &t.id);
        if resp.clicked() && !more.clicked() {
            return Some(Act::Click(t.clone(), Box::new(Act::Play(src.clone(), i))));
        }
        None
    }

    /// A playlist-page row: number, thumbnail, title, artist · album, length.
    pub(super) fn list_row(&mut self, ui: &mut Ui, t: &Track, i: usize, src: &Src, numbered: bool) -> Option<Act> {
        let w = ui.available_width();
        let h = 84.0;
        let (rect, resp) = ui.allocate_exact_size(vec2(w, h), Sense::click());
        if !ui.is_rect_visible(rect) {
            return None;
        }
        let playing = self.now.as_ref().is_some_and(|n| n.id == t.id);
        if resp.hovered() || playing {
            ui.painter().rect_filled(rect, 8.0, if resp.hovered() { CHIP } else { Color32::from_rgb(26, 26, 26) });
        }
        let mut x = rect.left() + 8.0;
        if numbered {
            let c = pos2(x + 14.0, rect.center().y);
            if playing {
                icon_at(ui, c, if self.paused { ic::PLAY } else { ic::VOLUME }, 13.0, ACCENT);
            } else {
                ui.painter().text(c, Align2::CENTER_CENTER, (i + 1).to_string(), font(14.0, W::Regular), DIM);
            }
            x += 36.0;
        }
        let img = Rect::from_min_size(pos2(x, rect.top() + 8.0), vec2(120.0, 67.5));
        self.thumb(ui, &t.id, img, Size::Row, R_ROW);
        if let Some(s) = t.secs {
            duration_badge(ui, img, &fmt_time(s as f64), false);
        }
        if self.loading.as_ref().is_some_and(|l| l.track.id == t.id) {
            self.thumb_state(ui, img, &t.id, false, R_ROW as f32);
        }
        let tx = img.right() + 12.0;
        let tw = rect.right() - tx - 48.0;
        let tr = text(ui, pos2(tx, rect.top() + 12.0), &t.title, font(15.0, W::Medium), if playing { ACCENT } else { TEXT }, tw, 2);
        let mut sub = t.artist.clone();
        if !t.album.is_empty() && t.album != t.title {
            sub = format!("{sub} \u{b7} {}", t.album);
        }
        if self.dl.has(&t.id) {
            icon_at(ui, pos2(tx + 6.0, tr.bottom() + 12.0), ic::DOWNLOAD, 11.0, ACCENT);
            text(ui, pos2(tx + 18.0, tr.bottom() + 3.0), &sub, font(13.0, W::Regular), DIM, tw - 18.0, 1);
        } else {
            text(ui, pos2(tx, tr.bottom() + 3.0), &sub, font(13.0, W::Regular), DIM, tw, 1);
        }
        self.row_end(ui, rect, resp, t, i, src, pos2(rect.right() - 24.0, rect.center().y))
    }

    // ---------- search ----------

    fn local_results(&mut self, ui: &mut Ui) {
        if self.local_hits.is_empty() {
            empty_note(ui, if self.query.trim().is_empty() { "No songs in your library" } else { "No matches in your library" });
            return;
        }
        ui.horizontal_wrapped(|ui| {
            if pill(ui, Some(ic::PLAY), "Play all", Pill::Accent, true).clicked() {
                self.apply(Act::PlayList(Src::Local, 0, false));
            }
            if pill(ui, Some(ic::SHUFFLE), "Shuffle", Pill::Grey, true).clicked() {
                self.apply(Act::PlayList(Src::Local, 0, true));
            }
            if pill(ui, Some(ic::ADD), "Add to queue", Pill::Grey, true).clicked() {
                self.apply(Act::QueueAll(self.local_hits.clone()));
            }
            ui.label(egui::RichText::new(songs(self.local_hits.len())).color(DIM));
        });
        ui.add_space(8.0);
        let list = std::mem::take(&mut self.local_hits);
        let mut action = None;
        ui.spacing_mut().item_spacing.y = 0.0;
        self.page_scroll(("library-results", self.query.trim())).show_rows(ui, 84.0, list.len(), |ui, range| {
            for i in range {
                if let Some(a) = self.list_row(ui, &list[i], i, &Src::Local, false) { action = Some(a); }
            }
        });
        self.local_hits = list;
        if let Some(a) = action { self.apply(a); }
    }

    pub(super) fn search_view(&mut self, ui: &mut Ui) {
        let full = ui.available_rect_before_wrap();
        let col_w = (full.width() - 48.0).min(1096.0);
        let left = full.left() + (full.width() - col_w) / 2.0;
        let col = Rect::from_min_max(pos2(left, full.top() + 12.0), pos2(left + col_w, full.bottom()));
        ui.scope_builder(egui::UiBuilder::new().max_rect(col), |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = if col_w < 600.0 { 6.0 } else { 12.0 };
                for tab in [Tab::Songs, Tab::Videos, Tab::Albums, Tab::Artists, Tab::Playlists, Tab::Library] {
                    let on = self.tab == tab;
                    if chip(ui, Self::tab_name(tab), on).clicked() && !on {
                        self.typed_at = None;
                        self.suggest_open = false;
                        self.tab = tab;
                        self.search(tab);
                    }
                }
                if self.searching.contains_key(&self.tab) {
                    ui.add(egui::Spinner::new().size(16.0).color(DIM));
                }
            });
            ui.add_space(8.0);
            if self.tab == Tab::Library {
                self.find_local();
                self.local_results(ui);
                return;
            }
            if self.query.trim().is_empty() {
                empty_note(ui, "Search for music");
                return;
            }
            if self.searched.get(&self.tab).is_none_or(|s| s != self.query.trim()) {
                if self.typed_at.is_none() {
                    empty_note(ui, "Press Enter to search");
                }
                return;
            }
            if let Some(error) = self.search_errors.get(&self.tab) {
                ui.add_space(12.0);
                ui.label(egui::RichText::new("Search failed").font(font(16.0, W::Medium)).color(TEXT)).on_hover_text(error);
                if pill(ui, None, "Try again", Pill::Grey, true).clicked() { self.search(self.tab); }
                return;
            }
            if self.tab == Tab::Songs && let Some(c) = self.corrected.clone() {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Showing results for").font(font(14.0, W::Regular)).color(DIM));
                    ui.label(egui::RichText::new(c).font(font(14.0, W::Medium)).color(ACCENT).italics());
                });
                ui.add_space(4.0);
            }
            let tw = (col_w * 0.36).clamp(200.0, 360.0);
            match self.tab {
                Tab::Songs | Tab::Videos => {
                    let (list, src) = if self.tab == Tab::Songs { (std::mem::take(&mut self.songs), Src::Search) } else { (std::mem::take(&mut self.videos), Src::Videos) };
                    if list.is_empty() && !self.searching.contains_key(&self.tab) && self.searched.contains_key(&self.tab) {
                        empty_note(ui, "No results");
                    }
                    let mut acts = Vec::new();
                    let row_h = tw * 9.0 / 16.0 + 16.0;
                    ui.spacing_mut().item_spacing.y = 0.0;
                    self.page_scroll(("results", self.tab as u8, self.query.trim())).show_rows(ui, row_h, list.len(), |ui, range| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for i in range {
                            if let Some(a) = self.big_row(ui, &list[i], i, &src, tw) {
                                acts.push(a);
                            }
                        }
                    });
                    if self.tab == Tab::Songs {
                        self.songs = list;
                    } else {
                        self.videos = list;
                    }
                    for a in acts {
                        self.apply(a);
                    }
                }
                tab => {
                    let items = self.items.remove(&tab).unwrap_or_default();
                    if items.is_empty() && !self.searching.contains_key(&tab) && self.searched.contains_key(&tab) {
                        empty_note(ui, "No results");
                    }
                    let mut open = None;
                    // artists: compact rows (a round picture the row's height); albums and
                    // playlists: big pictures like the songs
                    let row_h = if tab == Tab::Artists { 112.0 } else { tw * 9.0 / 16.0 + 16.0 };
                    ui.spacing_mut().item_spacing.y = 0.0;
                    self.page_scroll(("items", tab as u8, self.query.trim())).show_rows(ui, row_h, items.len(), |ui, range| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for i in range {
                            if self.item_row(ui, &items[i], tw, row_h) {
                                open = Some((items[i].kind, items[i].id.clone()));
                            }
                        }
                    });
                    for it in &items {
                        if it.kind == Kind::Artist && !it.thumb.is_empty() {
                            self.avatars.entry(it.id.clone()).or_insert_with(|| it.thumb.clone());
                        }
                    }
                    self.items.insert(tab, items);
                    if let Some((k, id)) = open {
                        self.go(View::Page(k, id));
                    }
                }
            }
        });
    }

    /// An album / artist / playlist result. Returns whether it was clicked.
    fn item_row(&mut self, ui: &mut Ui, it: &Item, tw: f32, row_h: f32) -> bool {
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
        if !ui.is_rect_visible(rect) {
            return false;
        }
        let area = if it.kind == Kind::Artist {
            Rect::from_min_size(rect.min, vec2(row_h - 16.0, row_h - 16.0))
        } else {
            Rect::from_min_size(rect.min, vec2(tw, tw * 9.0 / 16.0))
        };
        if resp.hovered() {
            ui.painter().rect_filled(Rect::from_min_max(rect.min - vec2(6.0, 6.0), pos2(rect.right() + 6.0, area.bottom() + 6.0)), 10.0, CHIP);
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        match it.kind {
            Kind::Artist => {
                self.round_picture(ui, &feed::sized(&it.thumb, 320), area.center(), area.height() / 2.0, Size::Row);
            }
            _ => {
                let tint = self.art.tint(&it.thumb, Size::Card).unwrap_or(Color32::from_rgb(80, 80, 80));
                stack(ui, area, tint);
                self.cover_box(ui, &feed::sized(&it.thumb, 320), area, tint);
                let label = if it.kind == Kind::Album { "Album" } else if crate::yt::is_mix(&it.id) { "Mix" } else { "Playlist" };
                icon_badge(ui, area, if label == "Mix" { ic::MIX } else { ic::PLAYLIST }, label);
            }
        }
        let x = area.right() + 16.0;
        let w = rect.right() - x - 16.0;
        let ty = if it.kind == Kind::Artist { area.center().y - 22.0 } else { rect.top() };
        let tr = text(ui, pos2(x, ty), &it.title, font(17.0, W::Medium), TEXT, w, 2);
        text(ui, pos2(x, tr.bottom() + 6.0), &it.sub, font(14.0, W::Regular), DIM, w, 2);
        resp.clicked()
    }

    /// A cover in a 16:9 box: square covers sit whole on their own colour.
    pub(super) fn cover_box(&mut self, ui: &Ui, url: &str, area: Rect, tint: Color32) {
        if url.is_empty() {
            ui.painter().rect_filled(area, R_PIC as f32, PLACEHOLDER);
            icon_at(ui, area.center(), ic::NOTE, 30.0, DIM);
            return;
        }
        let dark = Color32::from_rgb(tint.r() / 2, tint.g() / 2, tint.b() / 2);
        ui.painter().rect_filled(area, R_PIC as f32, dark);
        let sq = Rect::from_center_size(area.center(), vec2(area.height(), area.height()));
        self.picture(ui, url, sq, Size::Card, 0);
    }

    // ---------- artist (a channel page) ----------

    pub(super) fn artist_view(&mut self, ui: &mut Ui, id: String) {
        let key = (Kind::Artist, id.clone());
        let Some(p) = self.pages.remove(&key) else {
            self.page_missing(ui, Kind::Artist, id);
            return;
        };
        let src = Src::Page(Kind::Artist, id.clone());
        let mut acts: Vec<Act> = Vec::new();
        let mut open = None;
        let full = ui.available_rect_before_wrap();
        egui::ScrollArea::vertical().id_salt(("artist", id.as_str())).auto_shrink([false, false]).show(ui, |ui| {
            let col_w = (full.width() - 48.0).min(1284.0);
            let left = full.left() + (full.width() - col_w) / 2.0;
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.add_space(left - full.left());
                ui.vertical(|ui| {
                    ui.set_width(col_w);
                    // banner
                    let bh = (col_w / 6.2).max(110.0);
                    let (banner, _) = ui.allocate_exact_size(vec2(col_w, bh), Sense::hover());
                    if p.thumb.is_empty() {
                        ui.painter().rect_filled(banner, 10.0, PLACEHOLDER);
                    } else {
                        self.picture(ui, &feed::sized(&p.thumb, 960), banner, Size::Wide, 10);
                    }
                    ui.add_space(16.0);
                    // avatar, name, numbers, buttons
                    let (head, _) = ui.allocate_exact_size(vec2(col_w, 160.0), Sense::hover());
                    let av = pos2(head.left() + 80.0, head.center().y);
                    match self.avatars.get(&id).cloned() {
                        Some(u) => self.round_picture(ui, &feed::sized(&u, 320), av, 80.0, Size::Card),
                        None if !p.thumb.is_empty() => self.round_picture(ui, &feed::sized(&p.thumb, 960), av, 80.0, Size::Wide),
                        None => letter_avatar(ui, av, 80.0, &p.title),
                    }
                    let x = head.left() + 184.0;
                    let nr = text(ui, pos2(x, head.top() + 14.0), &p.title, font(36.0, W::Bold), TEXT, col_w - 200.0, 1);
                    let mut meta = vec![songs(p.tracks.len())];
                    if !p.albums.is_empty() {
                        meta.push(format!("{} albums and singles", p.albums.len()));
                    }
                    text(ui, pos2(x, nr.bottom() + 6.0), &meta.join(" \u{b7} "), font(14.0, W::Regular), DIM, col_w - 200.0, 1);
                    let br = Rect::from_min_size(pos2(x, nr.bottom() + 40.0), vec2(col_w - 200.0, 36.0));
                    ui.scope_builder(egui::UiBuilder::new().max_rect(br).layout(egui::Layout::left_to_right(egui::Align::Center)), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let empty = p.tracks.is_empty();
                        if pill(ui, Some(ic::PLAY), "Play", Pill::Accent, !empty).clicked() {
                            acts.push(Act::PlayList(src.clone(), 0, false));
                        }
                        if let Some(r) = p.radio.clone()
                            && pill(ui, Some(ic::MIX), "Mix", Pill::Grey, true).clicked()
                        {
                            acts.push(Act::PlayMix(r, format!("Mix - {}", p.title)));
                        }
                        if pill(ui, Some(ic::SHUFFLE), "Shuffle", Pill::Grey, !empty).clicked() {
                            acts.push(Act::PlayList(src.clone(), 0, true));
                        }
                    });
                    ui.add_space(8.0);
                    // tabs
                    let tabs = ["Home", "Songs", "Albums"];
                    let (tr, _) = ui.allocate_exact_size(vec2(col_w, 48.0), Sense::hover());
                    ui.painter().line_segment([pos2(tr.left(), tr.bottom()), pos2(tr.right(), tr.bottom())], Stroke::new(1.0, LINE));
                    let mut tx = tr.left();
                    for (k, name) in tabs.iter().enumerate() {
                        let w = text_width(ui, name, font(16.0, W::Medium)) + 24.0;
                        let r = Rect::from_min_size(pos2(tx, tr.top()), vec2(w, 48.0));
                        let resp = ui.interact(r, ui.scope_id().with(("atab", k)), Sense::click());
                        let on = self.artist_tab == k as u8;
                        ui.painter().text(r.center(), Align2::CENTER_CENTER, *name, font(16.0, W::Medium), if on { ACCENT } else if resp.hovered() { TEXT } else { DIM });
                        if on {
                            ui.painter().rect_filled(Rect::from_min_max(pos2(r.left() + 6.0, r.bottom() - 3.0), pos2(r.right() - 6.0, r.bottom())), 1.5, ACCENT);
                        } else if resp.hovered() {
                            ui.painter().rect_filled(Rect::from_min_max(pos2(r.left() + 6.0, r.bottom() - 2.0), pos2(r.right() - 6.0, r.bottom())), 1.0, FAINT);
                        }
                        if resp.clicked() {
                            self.artist_tab = k as u8;
                        }
                        tx += w + 8.0;
                    }
                    ui.add_space(16.0);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    match self.artist_tab {
                        1 => {
                            for (i, t) in p.tracks.iter().enumerate() {
                                if let Some(a) = self.list_row(ui, t, i, &src, true) {
                                    acts.push(a);
                                }
                            }
                        }
                        2 => {
                            if let Some(o) = self.item_grid(ui, &p.albums, col_w, usize::MAX) {
                                open = Some(o);
                            }
                        }
                        _ => {
                            if !p.tracks.is_empty() {
                                section_title(ui, "Popular");
                                for (i, t) in p.tracks.iter().take(5).enumerate() {
                                    if let Some(a) = self.list_row(ui, t, i, &src, true) {
                                        acts.push(a);
                                    }
                                }
                            }
                            if !p.albums.is_empty() {
                                ui.add_space(24.0);
                                section_title(ui, "Albums and singles");
                                if let Some(o) = self.item_grid(ui, &p.albums, col_w, 1) {
                                    open = Some(o);
                                }
                            }
                        }
                    }
                    ui.add_space(32.0);
                });
            });
        });
        self.pages.insert(key, p);
        for a in acts {
            self.apply(a);
        }
        if let Some((k, id)) = open {
            self.go(View::Page(k, id));
        }
    }

    /// Album / playlist cards in rows (at most `rows` rows). Returns the one clicked.
    pub(super) fn item_grid(&mut self, ui: &mut Ui, items: &[Item], width: f32, rows: usize) -> Option<(Kind, String)> {
        let (cols, cw, th) = super::home::grid_metrics(width);
        let card_h = th + 100.0;
        let mut open = None;
        for (r, chunk) in items.chunks(cols).enumerate() {
            if r >= rows {
                break;
            }
            let (row, _) = ui.allocate_exact_size(vec2(width, card_h + 16.0), Sense::hover());
            if !ui.is_rect_visible(row) {
                continue;
            }
            for (k, it) in chunk.iter().enumerate() {
                let rect = Rect::from_min_size(pos2(row.left() + k as f32 * (cw + 16.0), row.top() + 8.0), vec2(cw, card_h));
                let card = Card::item(it, feed::From::Home);
                if self.card_ui(ui, rect, th, &card).clicked {
                    open = Some((it.kind, it.id.clone()));
                }
            }
        }
        open
    }

    // ---------- playlist / album pages ----------

    pub(super) fn page_missing(&mut self, ui: &mut Ui, kind: Kind, id: String) {
        ui.add_space(60.0);
        ui.vertical_centered(|ui| {
            if self.page_wait.contains(&(kind, id.clone())) {
                ui.add(egui::Spinner::new().size(32.0).color(DIM));
            } else if pill(ui, None, "Try again", Pill::Grey, true).clicked() {
                self.go(View::Page(kind, id.clone()));
            }
        });
    }

    pub(super) fn page_view(&mut self, ui: &mut Ui, kind: Kind, id: String) {
        if kind == Kind::Artist {
            self.artist_view(ui, id);
            return;
        }
        let key = (kind, id.clone());
        let Some(p) = self.pages.remove(&key) else {
            self.page_missing(ui, kind, id);
            return;
        };
        let (owner, meta) = match p.sub.split_once(" \u{b7} ") {
            Some((o, m)) if kind == Kind::Album => (o.to_string(), format!("Album \u{b7} {m}")),
            Some((o, m)) => (o.to_string(), m.to_string()),
            None => (String::new(), p.sub.clone()),
        };
        let info = Info { title: p.title.clone(), owner, meta, cover: p.thumb.clone(), square: kind == Kind::Album, src: Src::Page(kind, id.clone()), can_save: true };
        let tracks = p.tracks.clone();
        self.pages.insert(key, p);
        self.playlist_page(ui, info, &tracks);
    }

    /// A playlist page like YouTube's: the info panel (cover on its colour, title,
    /// buttons) on the left, the songs on the right; on a narrow window, one above the other.
    pub(super) fn playlist_page(&mut self, ui: &mut Ui, info: Info, list: &[Track]) {
        let full = ui.available_rect_before_wrap();
        let wide = full.width() >= 900.0 && full.height() >= 490.0;
        let mut acts = Vec::new();
        if wide {
            let panel = Rect::from_min_max(pos2(full.left() + 24.0, full.top() + 16.0), pos2(full.left() + 24.0 + 360.0, full.bottom() - 16.0));
            ui.scope_builder(egui::UiBuilder::new().max_rect(panel), |ui| self.info_panel(ui, &info, list, panel, &mut acts));
            let right = Rect::from_min_max(pos2(panel.right() + 24.0, full.top() + 8.0), pos2(full.right() - 16.0, full.bottom()));
            ui.scope_builder(egui::UiBuilder::new().max_rect(right), |ui| self.page_rows(ui, &info, list, &mut acts));
        } else {
            let h = if full.height() < 450.0 { 188.0 } else { 218.0 };
            let panel = Rect::from_min_max(pos2(full.left() + 16.0, full.top() + 12.0), pos2(full.right() - 16.0, full.top() + 12.0 + h));
            ui.scope_builder(egui::UiBuilder::new().max_rect(panel), |ui| self.info_panel(ui, &info, list, panel, &mut acts));
            let right = Rect::from_min_max(pos2(full.left() + 8.0, panel.bottom() + 12.0), pos2(full.right() - 8.0, full.bottom()));
            ui.scope_builder(egui::UiBuilder::new().max_rect(right), |ui| self.page_rows(ui, &info, list, &mut acts));
        }
        for a in acts {
            self.apply(a);
        }
    }

    fn page_rows(&mut self, ui: &mut Ui, info: &Info, list: &[Track], acts: &mut Vec<Act>) {
        if list.is_empty() {
            let note = match info.src {
                Src::Liked => "No liked songs",
                Src::Downloads => "No downloads",
                Src::Recent => "No history",
                _ => "No songs",
            };
            empty_note(ui, note);
            return;
        }
        if list.len() > 5 {
            ui.horizontal(|ui| {
                let width = (ui.available_width() - 110.0).clamp(120.0, 400.0);
                ui.add(egui::TextEdit::singleline(&mut self.filter).hint_text("Find in list").desired_width(width));
                if !self.filter.is_empty() && round_button(ui, ic::CLOSE, 28.0, 12.0, false, "Clear filter").clicked() {
                    self.filter.clear();
                }
                if !self.filter.trim().is_empty() {
                    if self.filtered_rows.as_ref().is_none_or(|(src, q, _)| src != &info.src || q != &self.filter) {
                        let filter = super::find::Filter::new(&self.filter);
                        let hits = list.iter().enumerate().filter_map(|(i, t)| filter.matches(t, "").then_some(i)).collect();
                        self.filtered_rows = Some((info.src.clone(), self.filter.clone(), hits));
                    }
                    if let Some((_, _, hits)) = &self.filtered_rows {
                        ui.label(egui::RichText::new(songs(hits.len())).color(DIM));
                    }
                }
            });
            ui.add_space(8.0);
        } else {
            self.filter.clear();
        }
        let filtered = !self.filter.trim().is_empty();
        let count = if filtered { self.filtered_rows.as_ref().map_or(0, |(_, _, hits)| hits.len()) } else { list.len() };
        if count == 0 {
            empty_note(ui, "No matches");
            return;
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        self.page_scroll(("rows", format!("{:?}", info.src), self.filter.as_str())).show_rows(ui, 84.0, count, |ui, range| {
            for row in range {
                let i = if filtered {
                    let Some(&i) = self.filtered_rows.as_ref().and_then(|(_, _, hits)| hits.get(row)) else { continue };
                    i
                } else { row };
                if i >= list.len() { continue; }
                if let Some(a) = self.list_row(ui, &list[i], i, &info.src, true) {
                    acts.push(a);
                }
            }
        });
    }

    fn info_panel(&mut self, ui: &mut Ui, info: &Info, list: &[Track], panel: Rect, acts: &mut Vec<Act>) {
        let wide = panel.width() <= 400.0;
        let cover_size = Size::Card;
        let cover_url = if info.square { feed::sized(&info.cover, 320) } else { info.cover.clone() };
        let tint = self.art.tint(&cover_url, cover_size).unwrap_or(Color32::from_rgb(70, 70, 70));
        // the panel: the cover's colour fading into the page
        let top = Color32::from_rgb((tint.r() as f32 * 0.55) as u8, (tint.g() as f32 * 0.55) as u8, (tint.b() as f32 * 0.55) as u8);
        gradient(ui, panel, top, Color32::from_rgb(24, 24, 24));
        let pad = if wide { 24.0 } else { 16.0 };
        let inner = panel.shrink(pad);
        let (cover, tx, ty, tw) = if wide {
            let cw = inner.width();
            let c = Rect::from_min_size(inner.min, vec2(cw, cw * 9.0 / 16.0));
            (c, inner.left(), c.bottom() + 20.0, cw)
        } else {
            let ch = inner.height().min(180.0).min(((inner.width() - 340.0) * 9.0 / 16.0).max(42.0));
            let c = Rect::from_min_size(inner.min, vec2(ch * 16.0 / 9.0, ch));
            (c, c.right() + 24.0, inner.top(), inner.right() - c.right() - 24.0)
        };
        if info.square {
            self.cover_box(ui, &cover_url, cover, tint);
        } else if info.cover.is_empty() {
            ui.painter().rect_filled(cover, R_PIC as f32, PLACEHOLDER);
            icon_at(ui, cover.center(), ic::NOTE, 34.0, DIM);
        } else {
            self.picture(ui, &cover_url, cover, cover_size, R_PIC);
        }
        let mut y = ty;
        // title (your own playlist: click it to rename)
        let renaming = matches!((&info.src, &self.renaming), (Src::Playlist(i), Some((ri, _))) if ri == i);
        if renaming {
            if let (Src::Playlist(_), Some((ri, name))) = (&info.src, &mut self.renaming) {
                let r = ui.put(Rect::from_min_size(pos2(tx, y), vec2(tw, 40.0)), egui::TextEdit::singleline(name).font(font(24.0, W::Bold)));
                if r.lost_focus() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    let (i, n) = (*ri, name.clone());
                    self.renaming = None;
                    if !ui.input(|i| i.key_pressed(egui::Key::Escape)) && !n.trim().is_empty() {
                        self.lib.rename(i, &n);
                        self.save_lib();
                    }
                } else {
                    r.request_focus();
                }
            }
            y += 48.0;
        } else {
            let title_lines = if wide && panel.height() > 535.0 { 3 } else { 1 };
            let tr = text(ui, pos2(tx, y), &info.title, font(if wide { 28.0 } else { 23.0 }, W::Bold), TEXT, tw, title_lines);
            if let Src::Playlist(i) = info.src {
                let r = ui.interact(tr, ui.scope_id().with("rename"), Sense::click()).on_hover_text("Rename");
                if r.clicked() {
                    self.renaming = Some((i, info.title.clone()));
                }
            }
            y = tr.bottom() + if wide { 12.0 } else { 4.0 };
        }
        if !info.owner.is_empty() {
            let r = text(ui, pos2(tx, y), &info.owner, font(14.0, W::Medium), TEXT, tw, 1);
            y = r.bottom() + 6.0;
        }
        if !info.meta.is_empty() {
            let r = text(ui, pos2(tx, y), &info.meta, font(12.0, W::Regular), Color32::from_rgb(220, 220, 220), tw, if wide { 2 } else { 1 });
            y = r.bottom() + if wide { 14.0 } else { 6.0 };
        }
        // round buttons: download, save, more
        let empty = list.is_empty();
        let mut bx = tx;
        if matches!(info.src, Src::Downloads) {
            let manage = Rect::from_min_size(pos2(bx, y), vec2(170.0, 36.0));
            let label = if self.set.downloads_paused { "Downloads paused" } else { "Manage downloads" };
            let button = ui.put(manage, egui::Button::new(egui::RichText::new(label).size(14.0)).corner_radius(18.0));
            egui::Popup::from_toggle_button_response(&button)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| {
                    ui.set_width(316.0);
                    self.download_settings(ui);
                });
            bx += 180.0;
        } else {
            let missing = list.iter().any(|t| !self.dl.has(&t.id));
            let dlb = Rect::from_min_size(pos2(bx, y), vec2(36.0, 36.0));
            ui.painter().circle_filled(dlb.center(), 18.0, Color32::from_white_alpha(25));
            if round_button_at(ui, dlb, ui.scope_id().with("pl-dl"), ic::DOWNLOAD, 15.0, !missing && !empty, if !missing && !empty { "Downloaded" } else { "Download" }).clicked() && missing {
                acts.push(Act::DownloadAll(list.to_vec()));
            }
            bx += 44.0;
        }
        if info.can_save && !matches!(info.src, Src::Playlist(_) | Src::Liked | Src::Downloads | Src::Recent) {
            let sb = Rect::from_min_size(pos2(bx, y), vec2(36.0, 36.0));
            ui.painter().circle_filled(sb.center(), 18.0, Color32::from_white_alpha(25));
            if round_button_at(ui, sb, ui.scope_id().with("pl-save"), ic::SAVE, 15.0, false, "Save as your playlist").clicked() && !empty {
                acts.push(Act::SaveAs(info.title.clone(), list.to_vec()));
            }
            bx += 44.0;
        }
        let mb = Rect::from_min_size(pos2(bx, y), vec2(36.0, 36.0));
        ui.painter().circle_filled(mb.center(), 18.0, Color32::from_white_alpha(25));
        let more = round_button_at(ui, mb, ui.scope_id().with("pl-more"), ic::MORE, 15.0, false, "");
        egui::Popup::menu(&more).show(|ui| {
            ui.set_min_width(200.0);
            if ui.button("Add all to queue").clicked() {
                acts.push(Act::QueueAll(list.to_vec()));
                ui.close();
            }
            if let Src::Playlist(i) = info.src {
                if ui.button("Rename").clicked() {
                    self.renaming = Some((i, info.title.clone()));
                    ui.close();
                }
                if ui.button("Delete playlist").clicked() {
                    acts.push(Act::DeletePlaylist(i));
                    ui.close();
                }
            }
            if matches!(info.src, Src::Recent) && ui.button("Clear history").clicked() {
                acts.push(Act::ClearHistory);
                ui.close();
            }
            if matches!(info.src, Src::Downloads) && ui.button("Open folder").clicked() {
                let _ = std::fs::create_dir_all(&self.dl.dir);
                let _ = std::process::Command::new("explorer.exe").arg(&self.dl.dir).spawn();
                ui.close();
            }
        });
        y += if wide { 52.0 } else { 42.0 };
        // play all, shuffle, mix
        let br = Rect::from_min_size(pos2(tx, y), vec2(tw, 36.0));
        let page_mix = match &info.src {
            Src::Page(k, id) => self.pages.get(&(*k, id.clone())).and_then(|p| p.radio.clone()),
            _ => None,
        };
        let is_mix_page = page_mix.as_deref().is_some_and(|r| matches!(&info.src, Src::Page(Kind::Playlist, id) if id == r));
        ui.scope_builder(egui::UiBuilder::new().max_rect(br).layout(egui::Layout::left_to_right(egui::Align::Center)), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if pill(ui, Some(ic::PLAY), "Play all", Pill::Accent, !empty).clicked() {
                acts.push(Act::PlayList(info.src.clone(), 0, false));
            }
            if pill(ui, Some(ic::SHUFFLE), "Shuffle", Pill::Grey, !empty).clicked() {
                acts.push(Act::PlayList(info.src.clone(), 0, true));
            }
            if let Some(r) = page_mix.filter(|_| !is_mix_page)
                && pill(ui, Some(ic::MIX), "Mix", Pill::Grey, true).clicked()
            {
                acts.push(Act::PlayMix(r, format!("Mix - {}", info.title)));
            }
        });
        if matches!(info.src, Src::Downloads) && wide {
            let detail = if let Some(j) = &self.dl_active {
                format!("{} · {:.0}%", j.track.title, j.progress.fraction() * 100.0)
            } else if !self.dl_queue.is_empty() {
                format!("{} waiting", self.dl_queue.len())
            } else if !self.set.failed_downloads.is_empty() {
                format!("{} failed", self.set.failed_downloads.len())
            } else {
                self.dl.dir.display().to_string()
            };
            if y + 82.0 < panel.bottom() {
                text(ui, pos2(tx, y + 56.0), &detail, font(13.0, W::Regular), DIM, tw, 1);
            }
        }
    }

    /// Downloads: what's downloading, the speed limit, the cache of songs you played.
    fn download_settings(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing.y = 8.0;
        let active = self.dl_active.is_some();
        let pending = self.dl_queue.len() + usize::from(active);
        if let Some(j) = &self.dl_active {
            let f = j.progress.fraction();
            ui.add(egui::Label::new(egui::RichText::new(format!("{} · {:.0}%", j.track.title, f * 100.0)).font(font(13.0, W::Regular)).color(TEXT)).truncate());
            ui.add(egui::ProgressBar::new(f).desired_height(3.0).fill(ACCENT));
        }
        if pending > 0 || self.set.downloads_paused {
            if self.gaming {
                ui.label(egui::RichText::new("Waiting for game to close").color(WARN));
            }
            ui.horizontal(|ui| {
                if ui.button(if self.set.downloads_paused { "Resume" } else { "Pause" }).clicked() {
                    self.set.downloads_paused = !self.set.downloads_paused;
                    self.dirty();
                    self.pump_downloads();
                }
                if active && ui.button("Cancel").clicked() {
                    if let Some(j) = &self.dl_active { j.progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed); }
                    self.dirty();
                }
                if !self.dl_queue.is_empty() && ui.button(format!("Cancel all ({pending})")).clicked() {
                    self.dl_queue.clear();
                    if let Some(j) = &self.dl_active { j.progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed); }
                    self.set.downloads_paused = false;
                    self.dirty();
                }
            });
        }
        if !self.set.failed_downloads.is_empty() {
            ui.horizontal(|ui| {
                if ui.button(format!("Retry failed ({})", self.set.failed_downloads.len())).clicked() {
                    let failed = std::mem::take(&mut self.set.failed_downloads);
                    self.download_all(failed);
                }
                if ui.button("Dismiss").clicked() {
                    self.set.failed_downloads.clear();
                    self.dirty();
                }
            });
        }
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Speed limit").font(font(12.0, W::Regular)).color(DIM));
            let label = |m: f32| if m <= 0.0 { "No limit".to_string() } else { format!("{m:.0} MB/s") };
            egui::ComboBox::from_id_salt("cap").selected_text(label(self.set.download_mib)).show_ui(ui, |ui| {
                for m in [1.0, 2.0, 5.0, 10.0, 0.0] {
                    if ui.selectable_value(&mut self.set.download_mib, m, label(m)).changed() {
                        self.dirty();
                        self.pump_downloads();
                    }
                }
            });
        });
        let (n, bytes) = crate::cache::get().usage();
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(format!("Played-song cache: {n} songs, {}", fmt_mb(bytes))).font(font(12.0, W::Regular)).color(DIM));
        });
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Cache limit").font(font(12.0, W::Regular)).color(DIM));
            let label = |m: u32| if m >= 1024 { format!("{} GB", m / 1024) } else { format!("{m} MB") };
            let before = self.set.cache_mb;
            egui::ComboBox::from_id_salt("cachecap").selected_text(label(self.set.cache_mb)).show_ui(ui, |ui| {
                for m in [256, 512, 1024, 2048, 4096] {
                    ui.selectable_value(&mut self.set.cache_mb, m, label(m));
                }
            });
            if self.set.cache_mb != before {
                crate::cache::get().set_limit(self.set.cache_mb as u64 * 1048576);
                self.dirty();
            }
            if n > 0 && ui.small_button("Clear").clicked() {
                crate::cache::get().clear();
            }
        });
        let dir = self.dl.dir.display().to_string();
        ui.add(egui::Label::new(egui::RichText::new(dir).font(font(11.0, W::Regular)).color(FAINT)).truncate());
    }

    // ---------- History (YouTube's: big rows) ----------

    pub(super) fn history_view(&mut self, ui: &mut Ui) {
        let full = ui.available_rect_before_wrap();
        let col_w = (full.width() - 48.0).min(1096.0);
        let left = full.left() + (full.width() - col_w) / 2.0;
        let col = Rect::from_min_max(pos2(left, full.top() + 16.0), pos2(left + col_w, full.bottom()));
        let list = std::mem::take(&mut self.set.history);
        let mut acts = Vec::new();
        ui.scope_builder(egui::UiBuilder::new().max_rect(col), |ui| {
            let (head, _) = ui.allocate_exact_size(vec2(col_w, 56.0), Sense::hover());
            ui.painter().text(pos2(head.left(), head.center().y), Align2::LEFT_CENTER, "History", font(36.0, W::Bold), TEXT);
            if !list.is_empty() {
                let w = 150.0;
                let br = Rect::from_min_size(pos2(head.right() - w, head.center().y - 18.0), vec2(w, 36.0));
                let r = ui.scope_builder(egui::UiBuilder::new().max_rect(br).layout(egui::Layout::right_to_left(egui::Align::Center)), |ui| pill(ui, None, "Clear history", Pill::Grey, true)).inner;
                if r.clicked() {
                    acts.push(Act::ClearHistory);
                }
            }
            ui.add_space(12.0);
            if list.is_empty() {
                empty_note(ui, "No history");
                return;
            }
            let tw = (col_w * 0.3).clamp(180.0, 246.0);
            egui::ScrollArea::vertical().id_salt("history").auto_shrink([false, false]).show_rows(ui, tw * 9.0 / 16.0 + 16.0, list.len(), |ui, range| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for i in range {
                    if let Some(a) = self.big_row(ui, &list[i], i, &Src::Recent, tw) {
                        acts.push(a);
                    }
                }
            });
        });
        // (a song started meanwhile went to the front of the history)
        let mut list = list;
        for t in std::mem::take(&mut self.set.history).into_iter().rev() {
            list.retain(|x| x.id != t.id);
            list.insert(0, t);
        }
        self.set.history = list;
        for a in acts {
            self.apply(a);
        }
    }

    // ---------- You (the library) ----------

    pub(super) fn library_view(&mut self, ui: &mut Ui) {
        let full = ui.available_rect_before_wrap();
        let mut go = None;
        let mut acts = Vec::new();
        egui::ScrollArea::vertical().id_salt("library").auto_shrink([false, false]).show(ui, |ui| {
            let col_w = (full.width() - 48.0).min(1284.0);
            let left = full.left() + (full.width() - col_w) / 2.0;
            ui.horizontal(|ui| {
                ui.add_space(left - full.left());
                ui.vertical(|ui| {
                    ui.set_width(col_w);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.add_space(16.0);
                    if pill(ui, Some(ic::SEARCH), "Search library", Pill::Grey, true).clicked() {
                        self.open_library_search();
                    }
                    ui.add_space(10.0);
                    let (cols, cw, th) = super::home::grid_metrics(col_w);
                    let card_h = th + 100.0;
                    // History: one row
                    if self.section_head(ui, col_w, "History", !self.set.history.is_empty()) {
                        go = Some(View::Recent);
                    }
                    if self.set.history.is_empty() {
                        empty_note(ui, "No history");
                    } else {
                        let cards: Vec<Card> = self.set.history.iter().take(cols).map(|t| Card::song(t, &t.album, feed::From::Again)).collect();
                        let (row, _) = ui.allocate_exact_size(vec2(col_w, card_h + 16.0), Sense::hover());
                        for (k, c) in cards.iter().enumerate() {
                            let rect = Rect::from_min_size(pos2(row.left() + k as f32 * (cw + 16.0), row.top() + 8.0), vec2(cw, card_h));
                            let out = self.card_ui(ui, rect, th, c);
                            if out.clicked {
                                acts.push(Act::Click(self.set.history[k].clone(), Box::new(Act::Play(Src::Recent, k))));
                            }
                            if let Some(a) = out.act {
                                acts.push(a);
                            }
                        }
                    }
                    ui.add_space(24.0);
                    // Playlists: Liked songs, Downloads, yours
                    self.section_head(ui, col_w, "Playlists", false);
                    let (downloaded, _) = self.collection(Src::Downloads);
                    let card_info = |name: &str, tracks: &[Track], view| {
                        let thumb = tracks.first().map(|t| art::video_thumb(&t.id)).unwrap_or_default();
                        (name.to_string(), tracks.len(), thumb, view)
                    };
                    let mut lists = vec![card_info("Liked songs", &self.lib.liked, View::Liked), card_info("Downloads", &downloaded, View::Downloads)];
                    for (i, p) in self.lib.playlists.iter().enumerate() {
                        lists.push(card_info(&p.name, &p.tracks, View::Playlist(i)));
                    }
                    for chunk in lists.chunks(cols) {
                        let (row, _) = ui.allocate_exact_size(vec2(col_w, card_h + 24.0), Sense::hover());
                        if !ui.is_rect_visible(row) { continue; }
                        for (k, (name, count, thumb, v)) in chunk.iter().enumerate() {
                            let rect = Rect::from_min_size(pos2(row.left() + k as f32 * (cw + 16.0), row.top() + 16.0), vec2(cw, card_h));
                            let card = Card { play: feed::Play::Open(Kind::Playlist, String::new()), title: name.clone(), channel: "Playlist".into(), meta: songs(*count), thumb: thumb.clone(), secs: None, from: feed::From::Again };
                            if self.card_ui(ui, rect, th, &card).clicked {
                                go = Some(v.clone());
                            }
                        }
                    }
                    ui.add_space(24.0);
                    // Settings
                    self.section_head(ui, col_w, "Settings", false);
                    let sw = col_w.min(520.0);
                    if switch_row(ui, sw, "Launch picture", &mut self.set.splash) {
                        self.dirty();
                    }
                    if switch_row(ui, sw, "Check for updates", &mut self.set.update_check) {
                        self.dirty();
                    }
                    self.update_row(ui, sw);
                    if pill(ui, Some(ic::SHARE), "Copy download link", Pill::Grey, true)
                        .on_hover_text(crate::update::SHARE_LINK).clicked() {
                        self.ctx.copy_text(crate::update::SHARE_LINK.into());
                        self.say("Siege Music link copied");
                    }
                    ui.add_space(32.0);
                });
            });
        });
        for a in acts {
            self.apply(a);
        }
        if let Some(v) = go {
            self.go(v);
        }
    }

    /// The version, what the updater is doing, and its one button; under it, what's new.
    fn update_row(&mut self, ui: &mut Ui, w: f32) {
        use crate::update::{self, State};
        let (st, _) = self.upd.state();
        let (rect, _) = ui.allocate_exact_size(vec2(w, 52.0), Sense::hover());
        let cy = rect.center().y;
        let name = format!("Version {}", update::VERSION);
        ui.painter().text(pos2(rect.left() + 12.0, cy), Align2::LEFT_CENTER, &name, font(14.0, W::Regular), TEXT);
        let (status, warn, button, accent, enabled) = match &st {
            State::Idle => (String::new(), false, "Check now".to_string(), false, true),
            State::Checking => ("Checking".into(), false, "Check now".into(), false, false),
            State::Current => ("Up to date".into(), false, "Check now".into(), false, true),
            State::Ready(f) => (String::new(), false, format!("Download {}", f.version), true, true),
            State::Failed(e) => (e.clone(), true, "Check now".into(), false, true),
        };
        let mut clicked = false;
        ui.scope_builder(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(8.0, 0.0))).layout(egui::Layout::right_to_left(egui::Align::Center)), |ui| {
            clicked = pill(ui, None, &button, if accent { Pill::Accent } else { Pill::Grey }, enabled).clicked();
            if !status.is_empty() {
                ui.add_space(12.0);
                ui.label(egui::RichText::new(&status).font(font(13.0, W::Regular)).color(if warn { WARN } else { DIM }));
            }
        });
        if clicked {
            match st {
                State::Ready(_) => self.download_update(),
                _ => self.upd.check(false),
            }
        }
        // what's new, under the row
        if let State::Ready(f) = &st {
            for n in &f.notes {
                let galley = ui.painter().layout(format!("•  {n}"), font(13.0, W::Regular), DIM, w - 24.0);
                let (r, _) = ui.allocate_exact_size(vec2(w, galley.size().y + 6.0), Sense::hover());
                ui.painter().galley(pos2(r.left() + 12.0, r.top() + 3.0), galley, DIM);
            }
        }
    }

    /// A section's title, with "View all" when `all`. Returns whether that was clicked.
    pub(super) fn section_head(&mut self, ui: &mut Ui, w: f32, title: &str, all: bool) -> bool {
        let (r, _) = ui.allocate_exact_size(vec2(w, 44.0), Sense::hover());
        ui.painter().text(pos2(r.left(), r.center().y), Align2::LEFT_CENTER, title, font(20.0, W::Bold), TEXT);
        if !all {
            return false;
        }
        let bw = text_width(ui, "View all", font(14.0, W::Medium)) + 32.0;
        let br = Rect::from_min_size(pos2(r.right() - bw, r.center().y - 18.0), vec2(bw, 36.0));
        ui.scope_builder(egui::UiBuilder::new().max_rect(br), |ui| {
            let resp = ui.allocate_rect(br, Sense::click());
            ui.painter().rect_filled(br, 18.0, if resp.hovered() { Color32::from_rgb(38, 56, 77) } else { BG });
            ui.painter().rect_stroke(br, 18.0, Stroke::new(1.0, LINE), egui::StrokeKind::Inside);
            ui.painter().text(br.center(), Align2::CENTER_CENTER, "View all", font(14.0, W::Medium), ACCENT);
            resp.clicked()
        })
        .inner
    }
}

pub(super) fn section_title(ui: &mut Ui, s: &str) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::hover());
    ui.painter().text(pos2(r.left(), r.center().y), Align2::LEFT_CENTER, s, font(20.0, W::Bold), TEXT);
}

pub(super) fn empty_note(ui: &mut Ui, s: &str) {
    ui.add_space(24.0);
    ui.label(egui::RichText::new(s).font(font(16.0, W::Regular)).color(DIM));
}

/// A rounded panel fading from `top` to `bottom` (YouTube's playlist panel).
pub(super) fn gradient(ui: &Ui, r: Rect, top: Color32, bottom: Color32) {
    // a rounded top band in the top colour, then a vertical gradient mesh
    let rr = 16.0;
    ui.painter().rect_filled(Rect::from_min_size(r.min, vec2(r.width(), rr * 2.0)), 16.0, top);
    ui.painter().rect_filled(Rect::from_min_max(pos2(r.left(), r.bottom() - rr * 2.0), r.max), 16.0, bottom);
    let mid = Rect::from_min_max(pos2(r.left(), r.top() + rr), pos2(r.right(), r.bottom() - rr));
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(mid.left_top(), top);
    mesh.colored_vertex(mid.right_top(), top);
    mesh.colored_vertex(mid.left_bottom(), bottom);
    mesh.colored_vertex(mid.right_bottom(), bottom);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 3, 2);
    ui.painter().add(egui::Shape::mesh(mesh));
}
