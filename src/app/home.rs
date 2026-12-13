//! Home, like youtube.com's: the chips along the top, then a grid of video cards
//! (thumbnail with its length, the channel's avatar, a two-line title, the channel,
//! a line of numbers), with shelves of playlists and albums between the rows; more
//! comes as you scroll. Explore and the mood / genre pages use the same cards.
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use egui::{Align2, Color32, Rect, Sense, Ui, pos2, vec2};

use super::look::*;
use super::{Act, App, View};
use crate::art::Size;
use crate::engine::{Cmd, ShelfReq};
use crate::feed::{self, Card, Chip, From, Play};
use crate::yt::{Genre, Item, Kind, Shelf, Track};

/// YouTube Music's home pages: "" for Home, a mood's params for its chip.
#[derive(Default)]
pub(super) struct Pages {
    pub sections: Vec<feed::Section>,
    pub moods: Vec<feed::Mood>,
    pub next: Option<(String, String)>,
    pub waiting: bool,
    /// The request on its way is for the next page (else the first).
    pub asked_more: bool,
    /// When the last answer came (or failed): pages are kept 30 minutes.
    pub at: Option<Instant>,
}

#[derive(Default)]
pub(super) struct HomeState {
    pub chip: Option<Chip>,
    pub pages: HashMap<String, Pages>,
    /// The grid and the shelves, built from what's here (rebuilt when that changes).
    pub cards: Vec<Card>,
    pub shelves: Vec<(String, Vec<Item>)>,
    pub stamp: u64,
    /// How many of your recent songs get "more like this" (grows as you scroll).
    pub seeds_wanted: usize,
    /// The chips row scrolled sideways (points).
    pub chip_scroll: f32,
    /// When Home first showed (the charts and "more like this" wait a little after).
    pub opened: Option<Instant>,
    /// What the grid was last built from (cheap to check each frame).
    pub pre: u64,
}

/// Home's first screen comes from YouTube Music's home page alone; the charts and the
/// "more like this" rows follow this much later (or as soon as you scroll for more), so
/// the first seconds after launch stay quiet.
const HOME_LATER: Duration = Duration::from_secs(10);

/// Columns, card width and thumbnail height for a grid `w` wide (YouTube's: cards
/// at least ~250 wide, 16 apart, at most 6 a row).
pub(super) fn grid_metrics(w: f32) -> (usize, f32, f32) {
    let cols = (((w + 16.0) / 266.0).floor() as usize).clamp(1, 6);
    let cw = (w - (cols as f32 - 1.0) * 16.0) / cols as f32;
    (cols, cw, cw * 9.0 / 16.0)
}

/// What a card's click asked for.
#[derive(Default)]
pub(super) struct CardOut {
    pub clicked: bool,
    pub act: Option<Act>,
}

/// One block of the home page: a row of the grid (its first card), or a shelf.
#[derive(Clone, Copy)]
enum Block {
    Row(usize),
    Shelf(usize),
    Loading,
}

impl App {
    fn page_key(&self) -> String {
        match &self.home.chip {
            Some(Chip::Mood(m)) => m.params.clone(),
            _ => String::new(),
        }
    }

    /// Ask for YouTube Music's home page `key` (or its next page).
    fn want_home(&mut self, key: &str, more: bool) {
        if self.test.is_some() && std::env::var_os("SIEGE_MUSIC_NO_SHELVES").is_some() {
            return;
        }
        let p = self.home.pages.entry(key.to_string()).or_default();
        if p.waiting {
            return;
        }
        // kept 30 minutes; a failed ask is tried again after 5
        let keep = Duration::from_secs(if p.sections.is_empty() { 5 * 60 } else { 30 * 60 });
        let stale = p.at.is_none_or(|t| t.elapsed() > keep);
        let next = if more { p.next.clone() } else { None };
        if (more && next.is_none()) || (!more && !stale) {
            return;
        }
        p.waiting = true;
        p.asked_more = more;
        let params = (!key.is_empty()).then(|| key.to_string());
        let _ = self.cmd.send(Cmd::Home { key: key.to_string(), params, next });
    }

    /// A home page arrived.
    pub(super) fn took_home(&mut self, key: String, home: Result<feed::Home, String>) {
        let p = self.home.pages.entry(key).or_default();
        p.waiting = false;
        p.at = Some(Instant::now());
        match home {
            Ok(h) => {
                if !h.moods.is_empty() {
                    p.moods = h.moods;
                }
                if p.asked_more {
                    p.sections.extend(h.sections);
                } else {
                    p.sections = h.sections;
                }
                p.next = h.next;
            }
            Err(_) => p.next = None,
        }
    }

    /// The charts' songs and their other rows (artists, playlists).
    fn charts(&self) -> (Vec<Track>, Vec<(String, Vec<Item>)>) {
        let mut songs = Vec::new();
        let mut rows = Vec::new();
        if let Some((_, shelves)) = self.shelves.get("charts") {
            for s in shelves {
                songs.extend(s.tracks.iter().cloned());
                if !s.items.is_empty() {
                    rows.push((s.title.clone(), s.items.clone()));
                }
            }
        }
        // (before the charts come: YouTube Music's picks, so the first row has mixes too)
        if songs.is_empty()
            && let Some(p) = self.home.pages.get("")
        {
            songs.extend(p.sections.iter().flat_map(|s| s.songs.iter().map(|x| x.track.clone())).take(12));
        }
        (songs, rows)
    }

    /// A cheap fingerprint of what the grid is made of: rows arrived, songs played or
    /// liked, the chip, how far it has grown.
    fn feed_stamp(&self, key: &str) -> u64 {
        let mut h: u64 = 1469598103934665603;
        let mut mix = |x: u64| h = (h ^ x).wrapping_mul(1099511628211);
        mix(self.shelves.len() as u64);
        mix(self.shelves.values().map(|(_, v)| v.len() as u64).sum());
        mix(self.home.pages.get(key).map(|p| p.sections.len() as u64).unwrap_or(0));
        mix(self.set.history.len() as u64);
        mix(self.set.history.first().map(|t| t.id.bytes().fold(0u64, |a, b| a.wrapping_mul(31) + b as u64)).unwrap_or(0));
        mix(self.lib.liked.len() as u64);
        mix(self.home.seeds_wanted as u64);
        mix(key.bytes().fold(7u64, |a, b| a.wrapping_mul(31) + b as u64));
        h
    }

    /// Rebuild the grid when what it's made of changed.
    fn refresh_feed(&mut self) {
        let key = self.page_key();
        let (chart_songs, chart_rows) = self.charts();
        let seeds = feed::seeds(&self.set.history, &chart_songs, 8);
        let related: Vec<&[Track]> = seeds
            .iter()
            .map(|s| self.shelves.get(&format!("rel:{}", s.id)).and_then(|(_, v)| v.iter().find(|x| !x.tracks.is_empty())).map(|x| x.tracks.as_slice()).unwrap_or(&[]))
            .collect();
        let pages = self.home.pages.get(&key);
        // what the grid depends on, cheaply
        let mut stamp: u64 = 1469598103934665603;
        let mut mix = |x: u64| stamp = (stamp ^ x).wrapping_mul(1099511628211);
        mix(self.set.history.len() as u64);
        mix(self.set.history.first().map(|t| t.id.bytes().fold(0u64, |a, b| a * 31 + b as u64)).unwrap_or(0));
        mix(self.lib.liked.len() as u64);
        mix(chart_songs.len() as u64);
        for r in &related {
            mix(r.len() as u64);
        }
        mix(pages.map(|p| p.sections.len() as u64).unwrap_or(0));
        mix(key.len() as u64 + key.bytes().map(|b| b as u64).sum::<u64>());
        if stamp == self.home.stamp && !self.home.cards.is_empty() {
            return;
        }
        self.home.stamp = stamp;
        let sections: &[feed::Section] = pages.map(|p| p.sections.as_slice()).unwrap_or(&[]);
        let mood = !key.is_empty();
        let inp = if mood {
            feed::Inputs { home: sections, ..Default::default() }
        } else {
            feed::Inputs { history: &self.set.history, liked: &self.lib.liked, related, home: sections, charts: &chart_songs }
        };
        let cards = feed::compose(&inp, if mood { &[] } else { &seeds });
        let mut shelves: Vec<(String, Vec<Item>)> = sections.iter().filter(|s| !s.items.is_empty()).map(|s| (s.title.clone(), s.items.clone())).collect();
        if !mood {
            // the charts' artists and playlists after YouTube Music's first two rows
            let at = shelves.len().min(2);
            for (k, r) in chart_rows.into_iter().enumerate() {
                shelves.insert((at + k * 2).min(shelves.len()), r);
            }
        }
        for (_, items) in &shelves {
            for it in items {
                if it.kind == Kind::Artist && !it.thumb.is_empty() {
                    self.avatars.entry(it.id.clone()).or_insert_with(|| it.thumb.clone());
                }
            }
        }
        self.home.cards = cards;
        self.home.shelves = shelves;
    }

    pub(super) fn home_view(&mut self, ui: &mut Ui) {
        let key = self.page_key();
        self.want_home(&key, false);
        let since = self.home.opened.get_or_insert_with(Instant::now).elapsed();
        if since >= HOME_LATER {
            if self.home.seeds_wanted == 0 {
                self.home.seeds_wanted = 3;
            }
        } else if self.home.seeds_wanted == 0 {
            self.ctx.request_repaint_after(HOME_LATER - since);
        }
        if self.home.seeds_wanted > 0 {
            self.want_shelves("charts", || ShelfReq::Charts);
        }
        // the grid is rebuilt only when what it's made of changed
        let pre = self.feed_stamp(&key);
        if pre != self.home.pre {
            self.home.pre = pre;
            if self.home.seeds_wanted > 0 {
                let (chart_songs, _) = self.charts();
                for s in feed::seeds(&self.set.history, &chart_songs, self.home.seeds_wanted) {
                    let id = s.id.clone();
                    self.want_shelves(&format!("rel:{}", s.id), || ShelfReq::Related(id));
                }
            }
            self.refresh_feed();
        }

        let full = ui.available_rect_before_wrap();
        // the chips: fixed above the grid
        let chips_r = Rect::from_min_max(pos2(full.left() + 24.0, full.top()), pos2(full.right() - 24.0, full.top() + 56.0));
        self.chips_bar(ui, chips_r);
        let grid_r = Rect::from_min_max(pos2(full.left(), chips_r.bottom()), full.max);
        let chip = self.home.chip.clone().unwrap_or(Chip::All);
        let heard: HashSet<String> = if matches!(chip, Chip::Again | Chip::New) { self.set.history.iter().chain(self.lib.liked.iter()).map(|t| t.id.clone()).collect() } else { HashSet::new() };
        let shown: Vec<usize> = (0..self.home.cards.len()).filter(|&i| feed::keep(&self.home.cards[i], &chip, &heard)).collect();
        let with_shelves = matches!(chip, Chip::All | Chip::Mood(_));
        let waiting = self.home.pages.get(&key).is_some_and(|p| p.waiting) || self.shelf_wait.iter().any(|k| k == "charts" || k.starts_with("rel:"));
        let more = self.home.pages.get(&key).is_some_and(|p| p.next.is_some());

        let w = grid_r.width() - 48.0;
        let (cols, cw, th) = grid_metrics(w);
        let card_h = th + 104.0;
        let row_h = card_h + 24.0;
        let shelf_h = 52.0 + card_h + 24.0;
        // the blocks: rows of the grid, a shelf after every third row
        let mut blocks: Vec<(Block, f32)> = Vec::new();
        let mut shelf_i = 0;
        let rows = shown.len().div_ceil(cols);
        for r in 0..rows {
            blocks.push((Block::Row(r * cols), row_h));
            if with_shelves && r % 3 == 2 && shelf_i < self.home.shelves.len() {
                blocks.push((Block::Shelf(shelf_i), shelf_h));
                shelf_i += 1;
            }
        }
        if with_shelves && !more && !waiting {
            while shelf_i < self.home.shelves.len() {
                blocks.push((Block::Shelf(shelf_i), shelf_h));
                shelf_i += 1;
            }
        }
        if waiting || (shown.is_empty() && blocks.is_empty()) {
            let n = if shown.is_empty() { 3 } else { 1 };
            for _ in 0..n {
                blocks.push((Block::Loading, row_h));
            }
        }
        if shown.is_empty() && !waiting && !blocks.iter().any(|b| matches!(b.0, Block::Shelf(_))) {
            blocks.clear();
        }
        let total: f32 = blocks.iter().map(|b| b.1).sum::<f32>() + 24.0;

        let mut acts: Vec<Act> = Vec::new();
        let mut open = None;
        let mut near_end = false;
        let cards = std::mem::take(&mut self.home.cards);
        let shelves = std::mem::take(&mut self.home.shelves);
        ui.scope_builder(egui::UiBuilder::new().max_rect(grid_r), |ui| {
            self.page_scroll(("home", key.as_str(), chip.label().to_string())).show_viewport(ui, |ui, vp| {
                ui.set_height(total);
                let origin = ui.max_rect().min + vec2(24.0, 0.0);
                let mut y = 0.0;
                for (b, h) in &blocks {
                    let top = y;
                    y += h;
                    if top > vp.bottom() || y < vp.top() {
                        continue;
                    }
                    match *b {
                        Block::Row(first) => {
                            for k in 0..cols {
                                let Some(&ci) = shown.get(first + k) else { break };
                                let rect = Rect::from_min_size(origin + vec2(k as f32 * (cw + 16.0), top + 8.0), vec2(cw, card_h));
                                let out = self.card_ui(ui, rect, th, &cards[ci]);
                                if out.clicked {
                                    match &cards[ci].play {
                                        Play::Song(t) => acts.push(Act::Click(t.clone(), Box::new(Act::StartMix(t.clone())))),
                                        Play::Mix(t) => acts.push(Act::Click(t.clone(), Box::new(Act::StartMix(t.clone())))),
                                        Play::Open(k, id) => open = Some((*k, id.clone())),
                                    }
                                }
                                if let Some(a) = out.act {
                                    acts.push(a);
                                }
                            }
                        }
                        Block::Shelf(si) => {
                            let (title, items) = &shelves[si];
                            let head = Rect::from_min_size(origin + vec2(0.0, top + 8.0), vec2(w, 44.0));
                            ui.painter().text(pos2(head.left(), head.center().y), Align2::LEFT_CENTER, title, font(20.0, W::Bold), TEXT);
                            for (k, it) in items.iter().take(cols).enumerate() {
                                let rect = Rect::from_min_size(origin + vec2(k as f32 * (cw + 16.0), top + 60.0), vec2(cw, card_h));
                                if self.card_ui(ui, rect, th, &Card::item(it, From::Home)).clicked {
                                    open = Some((it.kind, it.id.clone()));
                                }
                            }
                        }
                        Block::Loading => {
                            for k in 0..cols {
                                let rect = Rect::from_min_size(origin + vec2(k as f32 * (cw + 16.0), top + 8.0), vec2(cw, card_h));
                                skeleton_card(ui, rect, th);
                            }
                        }
                    }
                }
                near_end = vp.bottom() > total - vp.height() * 1.5;
            });
        });
        self.home.cards = cards;
        self.home.shelves = shelves;
        if near_end {
            // more: YouTube Music's next page, and songs like more of yours
            self.want_home(&key, true);
            if key.is_empty() && self.home.seeds_wanted < 8 && !self.shelf_wait.iter().any(|k| k.starts_with("rel:")) {
                self.home.seeds_wanted += 2;
            }
        }
        for a in acts {
            self.apply(a);
        }
        if let Some((k, id)) = open {
            self.go(View::Page(k, id));
        }
    }

    /// The chips along the top; arrows when they don't fit (like YouTube's).
    fn chips_bar(&mut self, ui: &mut Ui, r: Rect) {
        let moods = self.home.pages.get("").map(|p| p.moods.clone()).unwrap_or_default();
        let chips = feed::chips(&self.set.history, &moods);
        let current = self.home.chip.clone().unwrap_or(Chip::All);
        let widths: Vec<f32> = chips.iter().map(|c| chip_width(ui, c.label())).collect();
        let total: f32 = widths.iter().sum::<f32>() + 12.0 * (chips.len().saturating_sub(1)) as f32;
        let max_scroll = (total - r.width()).max(0.0);
        self.home.chip_scroll = self.home.chip_scroll.clamp(0.0, max_scroll);
        let clip = ui.painter().with_clip_rect(r.intersect(ui.clip_rect()));
        let cy = r.center().y;
        let mut x = r.left() - self.home.chip_scroll;
        let mut pick = None;
        for (c, w) in chips.iter().zip(&widths) {
            let cr = Rect::from_min_size(pos2(x, cy - 16.0), vec2(*w, 32.0));
            x += w + 12.0;
            if cr.right() < r.left() || cr.left() > r.right() {
                continue;
            }
            let vis = cr.intersect(r);
            let resp = ui.interact(vis, ui.scope_id().with(("chip", c.label())), Sense::click());
            let on = *c == current;
            let (bg, fg) = if on { (ACCENT, ON_ACCENT) } else { (if resp.hovered() { CHIP_HOVER } else { CHIP }, TEXT) };
            clip.rect_filled(cr, R_PILL, bg);
            clip.text(cr.center(), Align2::CENTER_CENTER, c.label(), font(14.0, W::Medium), fg);
            if resp.clicked() && !on {
                pick = Some(c.clone());
            }
        }
        // arrows over a fade, at the ends that have more
        let fade = |ui: &Ui, rr: Rect, left: bool| {
            let mut mesh = egui::Mesh::default();
            let (a, b) = if left { (BG, Color32::TRANSPARENT) } else { (Color32::TRANSPARENT, BG) };
            mesh.colored_vertex(rr.left_top(), a);
            mesh.colored_vertex(rr.right_top(), b);
            mesh.colored_vertex(rr.left_bottom(), a);
            mesh.colored_vertex(rr.right_bottom(), b);
            mesh.add_triangle(0, 1, 2);
            mesh.add_triangle(1, 3, 2);
            ui.painter().add(egui::Shape::mesh(mesh));
        };
        if self.home.chip_scroll > 0.0 {
            let solid = Rect::from_min_size(pos2(r.left() - 24.0, r.top()), vec2(64.0, r.height()));
            ui.painter().rect_filled(solid, 0.0, BG);
            fade(ui, Rect::from_min_size(pos2(solid.right(), r.top()), vec2(40.0, r.height())), true);
            let b = Rect::from_center_size(pos2(r.left() + 8.0, cy), vec2(40.0, 40.0));
            if round_button_at(ui, b, ui.scope_id().with("chips-left"), ic::CHEV_LEFT, 13.0, false, "").clicked() {
                self.home.chip_scroll = (self.home.chip_scroll - r.width() * 0.6).max(0.0);
            }
        }
        if self.home.chip_scroll < max_scroll {
            let solid = Rect::from_min_size(pos2(r.right() - 40.0, r.top()), vec2(64.0, r.height()));
            fade(ui, Rect::from_min_size(pos2(solid.left() - 40.0, r.top()), vec2(40.0, r.height())), false);
            ui.painter().rect_filled(solid, 0.0, BG);
            let b = Rect::from_center_size(pos2(r.right() - 8.0, cy), vec2(40.0, 40.0));
            if round_button_at(ui, b, ui.scope_id().with("chips-right"), ic::CHEV_RIGHT, 13.0, false, "").clicked() {
                self.home.chip_scroll = (self.home.chip_scroll + r.width() * 0.6).min(max_scroll);
            }
        }
        if let Some(c) = pick {
            self.home.chip = if c == Chip::All { None } else { Some(c) };
        }
    }

    /// One card: the picture (with its length, or the stacked look and a badge for
    /// mixes and playlists), a two-line title, the artist and the album. Hovered, it
    /// lifts onto a photo-card panel with the accent play button; ⋮ for its menu.
    pub(super) fn card_ui(&mut self, ui: &mut Ui, rect: Rect, th: f32, c: &Card) -> CardOut {
        let mut out = CardOut::default();
        if !ui.is_rect_visible(rect.expand(12.0)) {
            return out;
        }
        let id = ui.scope_id().with(("card", rect.min.x as i32, rect.min.y as i32));
        let resp = ui.interact(rect, id, Sense::click());
        let hovered = resp.hovered();
        if hovered {
            ui.painter().rect_filled(rect.expand2(vec2(8.0, 8.0)), 10.0, CHIP);
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let img = Rect::from_min_size(rect.min, vec2(rect.width(), th));
        let song = match &c.play {
            Play::Song(t) | Play::Mix(t) => Some(t),
            Play::Open(..) => None,
        };
        match &c.play {
            Play::Song(t) => {
                self.picture(ui, &c.thumb, img, Size::Card, R_PIC);
                let playing = self.now.as_ref().is_some_and(|n| n.id == t.id);
                let loading = self.loading.as_ref().is_some_and(|l| l.track.id == t.id);
                if c.from == From::Again {
                    played_bar(ui, img, R_PIC);
                }
                if loading {
                    self.thumb_state(ui, img, &t.id, hovered, R_PIC as f32);
                } else if hovered || playing {
                    play_badge(ui, img, playing && !self.paused);
                } else if let Some(s) = c.secs {
                    duration_badge(ui, img, &fmt_time(s as f64), true);
                }
            }
            Play::Mix(_) => {
                let tint = self.art.tint(&c.thumb, Size::Card).unwrap_or(Color32::from_rgb(90, 90, 90));
                stack(ui, img, tint);
                self.picture(ui, &c.thumb, img, Size::Card, R_PIC);
                if hovered {
                    play_badge(ui, img, false);
                } else {
                    icon_badge(ui, img, ic::MIX, "Mix");
                }
            }
            Play::Open(kind, pid) => {
                let tint = self.art.tint(&c.thumb, Size::Card).unwrap_or(Color32::from_rgb(90, 90, 90));
                if *kind == Kind::Artist {
                    ui.painter().rect_filled(img, R_PIC as f32, Color32::from_rgb(tint.r() / 3, tint.g() / 3, tint.b() / 3));
                    self.round_picture(ui, &c.thumb, img.center(), th * 0.42, Size::Card);
                } else {
                    stack(ui, img, tint);
                    if c.thumb.contains("i.ytimg.com/") || c.thumb.is_empty() {
                        if c.thumb.is_empty() {
                            ui.painter().rect_filled(img, R_PIC as f32, PLACEHOLDER);
                            icon_at(ui, img.center(), ic::PLAYLIST, 30.0, DIM);
                        } else {
                            self.picture(ui, &c.thumb, img, Size::Card, R_PIC);
                        }
                    } else {
                        self.cover_box(ui, &c.thumb, img, tint);
                    }
                    let label = if *kind == Kind::Album {
                        "Album".to_string()
                    } else if crate::yt::is_mix(pid) {
                        "Mix".to_string()
                    } else if !c.meta.is_empty() {
                        c.meta.clone()
                    } else {
                        "Playlist".to_string()
                    };
                    icon_badge(ui, img, if label == "Mix" { ic::MIX } else { ic::PLAYLIST }, &label);
                }
            }
        }
        // title, artist, album
        let ty = img.bottom() + 10.0;
        let x = rect.left() + 2.0;
        let tw = rect.right() - x - 26.0;
        let playing = song.is_some_and(|t| matches!(c.play, Play::Song(_)) && self.now.as_ref().is_some_and(|n| n.id == t.id));
        let tr = text(ui, pos2(x, ty), &c.title, font(15.0, W::Medium), if playing { ACCENT } else { TEXT }, tw, 2);
        let mut y = tr.bottom() + 3.0;
        if !c.channel.is_empty() {
            let r = text(ui, pos2(x, y), &c.channel, font(13.0, W::Regular), DIM, tw, 1);
            y = r.bottom() + 1.0;
        }
        let meta = if matches!(c.play, Play::Open(Kind::Playlist, _)) && !c.meta.is_empty() { String::new() } else { c.meta.clone() };
        if !meta.is_empty() && meta != c.title {
            text(ui, pos2(x, y), &meta, font(13.0, W::Regular), FAINT, tw, 1);
        }
        // ⋮ (songs and mixes)
        if let Some(t) = song {
            let mr = Rect::from_center_size(pos2(rect.right() - 8.0, ty + 10.0), vec2(30.0, 30.0));
            let more = more_button(ui, mr, id.with("more"), hovered);
            let t = t.clone();
            egui::Popup::menu(&more).show(|ui| {
                ui.set_min_width(220.0);
                out.act = self.track_menu(ui, &t, None, 0);
            });
            resp.context_menu(|ui| {
                ui.set_min_width(220.0);
                out.act = self.track_menu(ui, &t, None, 0);
            });
            if matches!(c.play, Play::Song(_)) {
                self.prefetch_on_hover(&resp, &t.id);
            }
            out.clicked = resp.clicked() && !more.clicked();
        } else {
            out.clicked = resp.clicked();
        }
        out
    }

    // ---------- Explore (YouTube Music's: moods & genres, new releases, charts) ----------

    pub(super) fn explore_view(&mut self, ui: &mut Ui) {
        if !self.genres_asked {
            self.genres_asked = true;
            let _ = self.cmd.send(Cmd::Genres);
        }
        self.want_shelves("new", || ShelfReq::NewAlbums);
        self.want_shelves("charts", || ShelfReq::Charts);
        let full = ui.available_rect_before_wrap();
        let mut go = None;
        let mut acts = Vec::new();
        egui::ScrollArea::vertical().id_salt("explore").auto_shrink([false, false]).show(ui, |ui| {
            let w = full.width() - 48.0;
            ui.horizontal(|ui| {
                ui.add_space(24.0);
                ui.vertical(|ui| {
                    ui.set_width(w);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.add_space(16.0);
                    let (hr, _) = ui.allocate_exact_size(vec2(w, 48.0), Sense::hover());
                    ui.painter().text(pos2(hr.left(), hr.center().y), Align2::LEFT_CENTER, "Explore", font(36.0, W::Bold), TEXT);
                    for (mood, title) in [(true, "Moods & moments"), (false, "Genres")] {
                        let list: Vec<Genre> = self.genres.iter().filter(|g| g.mood == mood).cloned().collect();
                        if list.is_empty() {
                            continue;
                        }
                        ui.add_space(16.0);
                        super::lists::section_title(ui, title);
                        let bw = ((w + 12.0) / ((w + 12.0) / 200.0).floor().max(1.0)) - 12.0;
                        let per = ((w + 12.0) / (bw + 12.0)).floor().max(1.0) as usize;
                        for chunk in list.chunks(per) {
                            let (row, _) = ui.allocate_exact_size(vec2(w, 60.0), Sense::hover());
                            for (k, g) in chunk.iter().enumerate() {
                                let r = Rect::from_min_size(pos2(row.left() + k as f32 * (bw + 12.0), row.top() + 6.0), vec2(bw, 48.0));
                                let resp = ui.interact(r, ui.scope_id().with(("genre", &g.id)), Sense::click());
                                let c = Color32::from_rgb((g.color >> 16) as u8, (g.color >> 8) as u8, g.color as u8);
                                ui.painter().rect_filled(r, 8.0, if resp.hovered() { CHIP_HOVER } else { CHIP });
                                ui.painter().rect_filled(Rect::from_min_size(r.min, vec2(6.0, r.height())), egui::CornerRadius { nw: 8, sw: 8, ne: 0, se: 0 }, c);
                                text(ui, pos2(r.left() + 18.0, r.center().y - 10.0), &g.name, font(14.0, W::Medium), TEXT, r.width() - 26.0, 1);
                                if resp.clicked() {
                                    go = Some(View::Genre(g.id.clone(), g.name.clone()));
                                }
                            }
                        }
                    }
                    if self.genres.is_empty() {
                        ui.add_space(16.0);
                        if self.genres_failed {
                            if pill(ui, None, "Retry genres", Pill::Grey, true).clicked() {
                                self.genres_failed = false;
                                self.genres_asked = false;
                                ui.ctx().request_repaint();
                            }
                        } else {
                            ui.add(egui::Spinner::new().size(20.0).color(DIM));
                        }
                    }
                    let mut rows: Vec<(String, String, usize)> = vec![("New releases".into(), "new".into(), 0)];
                    let n = self.shelves.get("charts").map(|(_, v)| v.len()).unwrap_or(0);
                    for i in 0..n {
                        let t = self.shelf("charts", i).map(|s| s.title.clone()).unwrap_or_default();
                        rows.push((t, "charts".into(), i));
                    }
                    for (title, key, i) in rows {
                        if let Some(s) = self.shelf(&key, i).cloned() {
                            ui.add_space(24.0);
                            if let Some(a) = self.shelf_cards(ui, w, &title, &s, &key, i) {
                                acts.push(a);
                            }
                        }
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

    /// A shelf (a title and one row of cards) from `shelves[key][i]`.
    fn shelf_cards(&mut self, ui: &mut Ui, w: f32, title: &str, s: &Shelf, key: &str, i: usize) -> Option<Act> {
        if s.is_empty() {
            return None;
        }
        let (cols, cw, th) = grid_metrics(w);
        let card_h = th + 104.0;
        let rows = if s.tracks.is_empty() { 1 } else { 2 };
        super::lists::section_title(ui, title);
        let mut act = None;
        let cards: Vec<Card> = if s.tracks.is_empty() {
            s.items.iter().take(cols * rows).map(|it| Card::item(it, From::Home)).collect()
        } else {
            s.tracks.iter().take(cols * rows).map(|t| Card::song(t, &t.album, From::Charts)).collect()
        };
        for (r, chunk) in cards.chunks(cols).enumerate() {
            let (row, _) = ui.allocate_exact_size(vec2(w, card_h + 24.0), Sense::hover());
            for (k, c) in chunk.iter().enumerate() {
                let rect = Rect::from_min_size(pos2(row.left() + k as f32 * (cw + 16.0), row.top() + 12.0), vec2(cw, card_h));
                let out = self.card_ui(ui, rect, th, c);
                if out.clicked {
                    act = Some(match &c.play {
                        Play::Song(t) => Act::Click(t.clone(), Box::new(Act::Play(super::Src::Shelf(key.to_string(), i), r * cols + k))),
                        Play::Mix(t) => Act::StartMix(t.clone()),
                        Play::Open(k, id) => Act::Open(*k, id.clone()),
                    });
                }
                if out.act.is_some() {
                    act = out.act;
                }
            }
        }
        act
    }

    pub(super) fn genre_view(&mut self, ui: &mut Ui, id: &str, name: &str) {
        let key = format!("genre:{id}");
        let gid = id.to_string();
        self.want_shelves(&key, || ShelfReq::Genre(gid));
        let full = ui.available_rect_before_wrap();
        let mut acts = Vec::new();
        egui::ScrollArea::vertical().id_salt(("genre", id)).auto_shrink([false, false]).show(ui, |ui| {
            let w = full.width() - 48.0;
            ui.horizontal(|ui| {
                ui.add_space(24.0);
                ui.vertical(|ui| {
                    ui.set_width(w);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.add_space(16.0);
                    let (hr, _) = ui.allocate_exact_size(vec2(w, 48.0), Sense::hover());
                    ui.painter().text(pos2(hr.left(), hr.center().y), Align2::LEFT_CENTER, name, font(36.0, W::Bold), TEXT);
                    let n = self.shelves.get(&key).map(|(_, v)| v.len()).unwrap_or(0);
                    if n == 0 && self.shelf_wait.contains(&key) {
                        ui.add_space(16.0);
                        ui.add(egui::Spinner::new().size(20.0).color(DIM));
                    }
                    for i in 0..n {
                        if let Some(s) = self.shelf(&key, i).cloned() {
                            ui.add_space(16.0);
                            let title = s.title.clone();
                            if let Some(a) = self.shelf_cards(ui, w, &title, &s, &key, i) {
                                acts.push(a);
                            }
                        }
                    }
                    ui.add_space(32.0);
                });
            });
        });
        for a in acts {
            self.apply(a);
        }
    }
}
