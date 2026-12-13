//! The look: Siege Music's own dark theme (laid out like YouTube, but its own colours,
//! type and cards: the orange accent marks what's chosen and what plays) and the small
//! pieces every page is built from: text cut to one or two lines, round icon buttons,
//! pills, chips, avatars, the badges on pictures.
use std::sync::Arc;

use egui::epaint::text::LayoutJob;
use egui::load::SizedTexture;
use egui::{Align2, Color32, CornerRadius, FontFamily, FontId, Galley, Painter, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, TextWrapMode, Ui, Vec2, pos2, vec2};

use super::App;
use crate::art::{self, Size};
use crate::fonts;

// ---------- colours ----------

/// The page.
pub const BG: Color32 = Color32::from_rgb(18, 18, 18);
/// The guide on the left (a shade darker than the page).
pub const SIDE: Color32 = Color32::from_rgb(12, 12, 12);
/// The player bar, menus, the mix panel's header.
pub const RAISED: Color32 = Color32::from_rgb(28, 28, 28);
/// A hovered card's photo-card panel, chips, grey buttons.
pub const CHIP: Color32 = Color32::from_rgb(34, 34, 34);
pub const CHIP_HOVER: Color32 = Color32::from_rgb(48, 48, 48);
/// (the equalizer's name for a grey control)
pub const HOVER: Color32 = Color32::from_rgb(40, 40, 40);
/// Lines between sections, borders.
pub const LINE: Color32 = Color32::from_rgb(44, 44, 44);
pub const TEXT: Color32 = Color32::from_rgb(235, 235, 235);
pub const DIM: Color32 = Color32::from_rgb(160, 160, 160);
pub const FAINT: Color32 = Color32::from_rgb(100, 100, 100);
/// Siege Music's colour: what's chosen, what plays, the progress bar, the play button.
pub const ACCENT: Color32 = Color32::from_rgb(250, 140, 90);
/// The accent, pressed / hovered.
pub const ACCENT_HOT: Color32 = Color32::from_rgb(255, 165, 120);
/// Text on the accent.
pub const ON_ACCENT: Color32 = Color32::from_rgb(20, 12, 8);
pub const WARN: Color32 = Color32::from_rgb(240, 180, 90);
pub const SEARCH_BG: Color32 = Color32::from_rgb(24, 24, 24);
pub const SEARCH_LINE: Color32 = Color32::from_rgb(44, 44, 44);
/// Something waiting for its picture.
pub const PLACEHOLDER: Color32 = Color32::from_rgb(32, 32, 32);
/// The picture of a card that's playing: a dark veil.
pub const VEIL: Color32 = Color32::from_rgba_premultiplied(0, 0, 0, 150);

/// Corners: pictures on cards and pages, pictures in rows, chips and buttons.
pub const R_PIC: u8 = 6;
pub const R_ROW: u8 = 4;
pub const R_PILL: f32 = 16.0;

/// Icon font code points (Segoe Fluent Icons / MDL2 Assets) with a text fallback.
pub mod ic {
    pub const PLAY: (char, &str) = ('\u{E768}', ">");
    pub const PAUSE: (char, &str) = ('\u{E769}', "||");
    pub const PREV: (char, &str) = ('\u{E892}', "|<");
    pub const NEXT: (char, &str) = ('\u{E893}', ">|");
    pub const SHUFFLE: (char, &str) = ('\u{E8B1}', "Shuf");
    pub const REPEAT: (char, &str) = ('\u{E8EE}', "Rep");
    pub const REPEAT1: (char, &str) = ('\u{E8ED}', "Rep1");
    pub const VOLUME: (char, &str) = ('\u{E767}', "Vol");
    pub const MUTE: (char, &str) = ('\u{E74F}', "Mute");
    pub const LIKE: (char, &str) = ('\u{E8E1}', "Like");
    pub const DOWNLOAD: (char, &str) = ('\u{E896}', "DL");
    pub const SEARCH: (char, &str) = ('\u{E721}', "Search");
    pub const HOME: (char, &str) = ('\u{E80F}', "Home");
    pub const MENU: (char, &str) = ('\u{E700}', "=");
    pub const MORE: (char, &str) = ('\u{E712}', "...");
    pub const ADD: (char, &str) = ('\u{E710}', "+");
    pub const BACK: (char, &str) = ('\u{E72B}', "<");
    pub const CLOSE: (char, &str) = ('\u{E711}', "x");
    pub const MINI: (char, &str) = ('\u{E73F}', "Mini");
    pub const FULL: (char, &str) = ('\u{E740}', "Full");
    pub const PIN: (char, &str) = ('\u{E718}', "Pin");
    pub const NOTE: (char, &str) = ('\u{EC4F}', "~");
    pub const PLAYLIST: (char, &str) = ('\u{E90B}', "=");
    pub const EQ: (char, &str) = ('\u{E9E9}', "EQ");
    pub const EXPLORE: (char, &str) = ('\u{E909}', "Explore");
    pub const PEOPLE: (char, &str) = ('\u{E716}', "Together");
    pub const VIDEO: (char, &str) = ('\u{E714}', "Video");
    pub const LIBRARY: (char, &str) = ('\u{E8F1}', "You");
    pub const HISTORY: (char, &str) = ('\u{E81C}', "History");
    pub const TIMER: (char, &str) = ('\u{E916}', "Sleep");
    pub const SHARE: (char, &str) = ('\u{E72D}', "Share");
    pub const SAVE: (char, &str) = ('\u{ECC8}', "Save");
    pub const MIX: (char, &str) = ('\u{E93E}', "Mix");
    pub const CHEV_DOWN: (char, &str) = ('\u{E70D}', "v");
    pub const CHEV_UP: (char, &str) = ('\u{E70E}', "^");
    pub const CHEV_RIGHT: (char, &str) = ('\u{E76C}', ">");
    pub const CHEV_LEFT: (char, &str) = ('\u{E76B}', "<");
    pub const UPDATE: (char, &str) = ('\u{E777}', "Upd");
}

pub type Ic = (char, &'static str);

pub fn icon(i: (char, &str), size: f32) -> RichText {
    if fonts::have_icons() {
        RichText::new(i.0.to_string()).family(fonts::icons()).size(size)
    } else {
        RichText::new(i.1).size(size * 0.8)
    }
}

/// Paint an icon centred on `c`.
pub fn icon_at(ui: &Ui, c: Pos2, i: (char, &str), size: f32, col: Color32) {
    let g = egui::WidgetText::from(icon(i, size).color(col)).into_galley(ui, Some(TextWrapMode::Extend), f32::INFINITY, egui::TextStyle::Body);
    ui.painter().galley(c - g.size() / 2.0, g, col);
}

// ---------- type ----------

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum W {
    Regular,
    Medium,
    Bold,
}

pub fn font(size: f32, w: W) -> FontId {
    let family = match w {
        W::Regular => FontFamily::Proportional,
        W::Medium => fonts::medium(),
        W::Bold => fonts::bold(),
    };
    FontId::new(size, family)
}

/// Text laid out in at most `rows` lines of `width`, the last one cut with an ellipsis.
pub fn galley(p: &Painter, s: &str, f: FontId, col: Color32, width: f32, rows: usize) -> Arc<Galley> {
    let mut job = LayoutJob::simple(s.to_owned(), f, col, width.max(10.0));
    job.wrap.max_rows = rows.max(1);
    job.wrap.break_anywhere = rows <= 1;
    job.wrap.overflow_character = Some('\u{2026}');
    p.layout_job(job)
}

/// Paint text (at most `rows` lines) with its top-left at `pos`; returns where it went.
pub fn text(ui: &Ui, pos: Pos2, s: &str, f: FontId, col: Color32, width: f32, rows: usize) -> Rect {
    if s.is_empty() {
        return Rect::from_min_size(pos, Vec2::ZERO);
    }
    let g = galley(ui.painter(), s, f, col, width, rows);
    let r = Rect::from_min_size(pos, g.size());
    ui.painter().galley(pos, g, col);
    r
}

/// The width a line of text takes.
pub fn text_width(ui: &Ui, s: &str, f: FontId) -> f32 {
    ui.painter().layout_no_wrap(s.to_owned(), f, TEXT).size().x
}

pub fn fmt_time(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

pub fn fmt_mb(bytes: u64) -> String {
    if bytes >= 1 << 30 { format!("{:.1} GB", bytes as f64 / (1u64 << 30) as f64) } else { format!("{:.0} MB", bytes as f64 / 1048576.0) }
}

pub fn songs(n: usize) -> String {
    if n == 1 { "1 song".into() } else { format!("{n} songs") }
}

// ---------- controls ----------

/// A round icon button (a 40 px circle, grey on hover). `on`: drawn in the accent
/// (shuffle / repeat on).
pub fn round_button(ui: &mut Ui, i: Ic, side: f32, size: f32, on: bool, tip: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(side, side), Sense::click());
    paint_round(ui, rect, &resp, i, size, on);
    if tip.is_empty() { resp } else { resp.on_hover_text(tip) }
}

/// The same button at a given place.
pub fn round_button_at(ui: &mut Ui, rect: Rect, id: egui::Id, i: Ic, size: f32, on: bool, tip: &str) -> egui::Response {
    let resp = ui.interact(rect, id, Sense::click());
    paint_round(ui, rect, &resp, i, size, on);
    if tip.is_empty() { resp } else { resp.on_hover_text(tip) }
}

fn paint_round(ui: &Ui, rect: Rect, resp: &egui::Response, i: Ic, size: f32, on: bool) {
    if resp.is_pointer_button_down_on() {
        ui.painter().circle_filled(rect.center(), rect.width() / 2.0, CHIP_HOVER);
    } else if resp.hovered() {
        ui.painter().circle_filled(rect.center(), rect.width() / 2.0, CHIP);
    }
    icon_at(ui, rect.center(), i, size, if on { ACCENT } else if resp.hovered() { TEXT } else { Color32::from_rgb(200, 200, 200) });
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Pill {
    /// The main action (Play all): the accent, dark text.
    Accent,
    /// Everything else: grey.
    Grey,
}

/// A rounded button with an optional icon, 36 px tall.
pub fn pill(ui: &mut Ui, i: Option<Ic>, label: &str, style: Pill, enabled: bool) -> egui::Response {
    let f = font(14.0, W::Medium);
    let tw = if label.is_empty() { 0.0 } else { text_width(ui, label, f.clone()) };
    let iw = if i.is_some() { if label.is_empty() { 20.0 } else { 26.0 } } else { 0.0 };
    let w = if label.is_empty() { 36.0 } else { tw + iw + 32.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 36.0), if enabled { Sense::click() } else { Sense::hover() });
    let hot = enabled && resp.hovered();
    let (bg, fg) = match style {
        Pill::Accent => (if hot { ACCENT_HOT } else { ACCENT }, ON_ACCENT),
        Pill::Grey => (if hot { CHIP_HOVER } else { CHIP }, TEXT),
    };
    let fg = if enabled { fg } else { fg.gamma_multiply(0.4) };
    ui.painter().rect_filled(rect, 18.0, bg);
    let mut x = rect.left() + if label.is_empty() { rect.width() / 2.0 } else { 16.0 };
    if let Some(i) = i {
        if label.is_empty() {
            icon_at(ui, rect.center(), i, 16.0, fg);
        } else {
            icon_at(ui, pos2(x + 9.0, rect.center().y), i, 16.0, fg);
            x += iw;
        }
    }
    if !label.is_empty() {
        ui.painter().text(pos2(x, rect.center().y), Align2::LEFT_CENTER, label, f, fg);
    }
    if enabled { resp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp }
}

/// A filter chip (32 px, round ends; the accent when chosen).
pub fn chip(ui: &mut Ui, label: &str, on: bool) -> egui::Response {
    let f = font(14.0, W::Medium);
    let w = text_width(ui, label, f.clone()) + 24.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 32.0), Sense::click());
    paint_chip(ui, rect, label, on, resp.hovered());
    resp
}

pub fn paint_chip(ui: &Ui, rect: Rect, label: &str, on: bool, hovered: bool) {
    let (bg, fg) = if on { (ACCENT, ON_ACCENT) } else { (if hovered { CHIP_HOVER } else { CHIP }, TEXT) };
    ui.painter().rect_filled(rect, R_PILL, bg);
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, label, font(14.0, W::Medium), fg);
}

pub fn chip_width(ui: &Ui, label: &str) -> f32 {
    text_width(ui, label, font(14.0, W::Medium)) + 24.0
}

/// A settings row: its label on the left, an on/off switch on the right (the whole row
/// flips it). Returns true when flipped.
pub fn switch_row(ui: &mut Ui, width: f32, label: &str, on: &mut bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 44.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.hovered() {
        ui.painter().rect_filled(rect, 6.0, CHIP);
    }
    ui.painter().text(pos2(rect.left() + 12.0, rect.center().y), Align2::LEFT_CENTER, label, font(14.0, W::Regular), TEXT);
    let sw = Rect::from_center_size(pos2(rect.right() - 34.0, rect.center().y), vec2(36.0, 14.0));
    ui.painter().rect_filled(sw, 7.0, if *on { ACCENT.gamma_multiply(0.45) } else { Color32::from_rgb(80, 80, 80) });
    let knob = if *on { pos2(sw.right() - 7.0, sw.center().y) } else { pos2(sw.left() + 7.0, sw.center().y) };
    ui.painter().circle_filled(knob, 9.0, if *on { ACCENT } else { Color32::from_rgb(200, 200, 200) });
    if resp.clicked() {
        *on = !*on;
        return true;
    }
    false
}

/// A thin bar you can click or drag (volume). Returns the new value while dragging.
pub fn slider_bar(ui: &mut Ui, width: f32, value: f32) -> Option<f32> {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 16.0), Sense::click_and_drag());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let y = rect.center().y;
    let track = Rect::from_min_max(pos2(rect.left(), y - 1.5), pos2(rect.right(), y + 1.5));
    let p = ui.painter();
    p.rect_filled(track, 1.5, Color32::from_rgb(90, 90, 90));
    let mut v = value.clamp(0.0, 1.0);
    let mut out = None;
    if let Some(pos) = resp.interact_pointer_pos().filter(|_| resp.dragged() || resp.clicked() || resp.drag_stopped()) {
        v = ((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0);
        out = Some(v);
    }
    let mut fill = track;
    fill.set_right(track.left() + track.width() * v);
    p.rect_filled(fill, 1.5, ACCENT);
    if resp.hovered() || resp.dragged() {
        p.circle_filled(pos2(fill.right(), y), 6.0, TEXT);
    }
    out
}

/// ⋮ ("more" on cards and rows).
pub fn more_vert(ui: &Ui, c: Pos2, col: Color32) {
    for dy in [-6.0, 0.0, 6.0] {
        ui.painter().circle_filled(c + vec2(0.0, dy), 2.0, col);
    }
}

/// A ⋮ button at `rect`; drawn when `show`.
pub fn more_button(ui: &mut Ui, rect: Rect, id: egui::Id, show: bool) -> egui::Response {
    let resp = ui.interact(rect, id, Sense::click());
    if show || resp.hovered() {
        if resp.hovered() {
            ui.painter().circle_filled(rect.center(), rect.width() / 2.0, CHIP);
        }
        more_vert(ui, rect.center(), TEXT);
    }
    resp
}

// ---------- marks on pictures ----------

/// A channel's default avatar: its initial on a colour picked from its name.
pub fn letter_avatar(ui: &Ui, c: Pos2, r: f32, name: &str) {
    const COLS: [Color32; 6] = [
        Color32::from_rgb(120, 72, 52),
        Color32::from_rgb(70, 82, 110),
        Color32::from_rgb(58, 96, 88),
        Color32::from_rgb(110, 62, 84),
        Color32::from_rgb(92, 98, 60),
        Color32::from_rgb(84, 70, 112),
    ];
    let h = name.bytes().fold(5381u32, |h, b| h.wrapping_mul(33) ^ b as u32);
    ui.painter().circle_filled(c, r, COLS[h as usize % COLS.len()]);
    let initial: String = name.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().collect()).unwrap_or_default();
    ui.painter().text(c, Align2::CENTER_CENTER, initial, font(r * 0.9, W::Medium), TEXT);
}

/// The length on a picture's corner.
pub fn duration_badge(ui: &Ui, thumb: Rect, s: &str, big: bool) {
    let f = font(if big { 12.0 } else { 11.0 }, W::Medium);
    let g = ui.painter().layout_no_wrap(s.to_owned(), f, Color32::WHITE);
    let pad = vec2(4.0, 1.0);
    let m = if big { 8.0 } else { 4.0 };
    let b = Rect::from_min_size(thumb.right_bottom() - g.size() - pad * 2.0 - vec2(m, m), g.size() + pad * 2.0);
    ui.painter().rect_filled(b, 3.0, Color32::from_black_alpha(200));
    ui.painter().galley(b.min + pad, g, Color32::WHITE);
}

/// A badge with an icon on a thumbnail's corner ("Mix", "12 songs").
pub fn icon_badge(ui: &Ui, thumb: Rect, i: Ic, s: &str) {
    let f = font(12.0, W::Medium);
    let g = ui.painter().layout_no_wrap(s.to_owned(), f, Color32::WHITE);
    let w = g.size().x + 30.0;
    let b = Rect::from_min_size(thumb.right_bottom() - vec2(w + 8.0, 28.0), vec2(w, 20.0));
    ui.painter().rect_filled(b, 4.0, Color32::from_black_alpha(190));
    icon_at(ui, pos2(b.left() + 12.0, b.center().y), i, 12.0, Color32::WHITE);
    ui.painter().galley(pos2(b.left() + 22.0, b.center().y - g.size().y / 2.0), g, Color32::WHITE);
}

/// The cards stacked behind a playlist's or mix's thumbnail.
pub fn stack(ui: &Ui, thumb: Rect, tint: Color32) {
    let back = |inset: f32, up: f32, k: f32| {
        let r = Rect::from_min_max(pos2(thumb.left() + inset, thumb.top() - up), pos2(thumb.right() - inset, thumb.top() + 6.0));
        let c = Color32::from_rgb((tint.r() as f32 * k) as u8, (tint.g() as f32 * k) as u8, (tint.b() as f32 * k) as u8);
        ui.painter().rect_filled(r, CornerRadius { nw: R_PIC, ne: R_PIC, sw: 0, se: 0 }, c);
        ui.painter().rect_stroke(r, CornerRadius { nw: R_PIC, ne: R_PIC, sw: 0, se: 0 }, Stroke::new(1.0, BG), StrokeKind::Inside);
    };
    back(16.0, 8.0, 0.45);
    back(8.0, 4.0, 0.7);
}

/// "You played this": the accent line along the bottom of a picture.
pub fn played_bar(ui: &Ui, thumb: Rect, r: u8) {
    let bar = Rect::from_min_max(pos2(thumb.left(), thumb.bottom() - 3.0), thumb.right_bottom());
    ui.painter().rect_filled(bar, CornerRadius { nw: 0, ne: 0, sw: r, se: r }, ACCENT);
}

/// The round accent play button on a hovered (or playing) card's picture.
pub fn play_badge(ui: &Ui, thumb: Rect, playing: bool) {
    let c = pos2(thumb.right() - 24.0, thumb.bottom() - 24.0);
    ui.painter().circle_filled(c, 17.0, ACCENT);
    icon_at(ui, c + vec2(if playing { 0.0 } else { 1.0 }, 0.0), if playing { ic::PAUSE } else { ic::PLAY }, 14.0, ON_ACCENT);
}

/// Grey shapes where cards will be (while the page loads).
pub fn skeleton_card(ui: &Ui, rect: Rect, thumb_h: f32) {
    let p = ui.painter();
    p.rect_filled(Rect::from_min_size(rect.min, vec2(rect.width(), thumb_h)), R_PIC as f32, PLACEHOLDER);
    let y = rect.top() + thumb_h + 12.0;
    p.rect_filled(Rect::from_min_size(pos2(rect.left() + 2.0, y), vec2((rect.width() - 40.0).max(20.0), 16.0)), 3.0, PLACEHOLDER);
    p.rect_filled(Rect::from_min_size(pos2(rect.left() + 2.0, y + 26.0), vec2((rect.width() * 0.5).max(20.0), 14.0)), 3.0, PLACEHOLDER);
}

impl App {
    /// The song's thumbnail (16:9), or a placeholder until it arrives.
    pub(super) fn thumb(&mut self, ui: &Ui, id: &str, rect: Rect, size: Size, r: u8) {
        let url = if size == Size::Big { art::video_thumb_big(id) } else { art::video_thumb(id) };
        self.picture(ui, &url, rect, size, r);
    }

    /// A picture covering `rect` (the long side cropped, like a card), rounded by `r`.
    pub(super) fn picture(&mut self, ui: &Ui, url: &str, rect: Rect, size: Size, r: u8) {
        if !ui.is_rect_visible(rect) {
            return;
        }
        match self.art.get(url, size) {
            Some(tex) => {
                let ts = tex.resolution_vec2();
                let (bw, bh) = (rect.width(), rect.height());
                let s = (bw / ts.x).max(bh / ts.y);
                let (uw, uh) = ((bw / s) / ts.x, (bh / s) / ts.y);
                let uv = Rect::from_min_size(pos2((1.0 - uw) / 2.0, (1.0 - uh) / 2.0), vec2(uw, uh));
                egui::Image::new(SizedTexture::new(tex.id(), rect.size())).uv(uv).corner_radius(r).paint_at(ui, rect);
            }
            None => {
                ui.painter().rect_filled(rect, r as f32, PLACEHOLDER);
            }
        }
    }

    /// A round picture (an artist's avatar).
    pub(super) fn round_picture(&mut self, ui: &Ui, url: &str, c: Pos2, radius: f32, size: Size) {
        let rect = Rect::from_center_size(c, Vec2::splat(radius * 2.0));
        self.picture(ui, url, rect, size, radius.min(255.0) as u8);
    }
}
