//! The video's controls, drawn over the picture like YouTube's player: a fade at the
//! bottom, the scrub bar across it, and under that previous, back 10 s, play / pause,
//! forward 10 s, next, the time, and full screen. A video with chapters (YouTube's
//! timestamps) has its bar split at each one, the chapter's name over the time under
//! the pointer, and the playing chapter's name after the time. They show while the pointer moves
//! over the picture (and stay while it's paused or rests on them), and go 2.5 s after
//! it stops.
//!
//! Part of the video program (src/bin/siege-music-video.rs): Direct2D draws on the
//! swap chain's back buffer after the picture, before it's shown, on the same GPU
//! device. Nothing is made until the controls first show.
use std::mem::ManuallyDrop;
use std::sync::Arc;

use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGISurface, IDXGISwapChain1};
use windows::core::*;
use windows_numerics::Vector2;

/// What's under the pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Hit {
    Bar,
    Prev,
    Back,
    Play,
    Fwd,
    Next,
    Full,
}

/// Where everything is, for a client area `w` x `h` (pixels) at `s` pixels per point.
#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    pub w: f32,
    pub h: f32,
    pub s: f32,
    /// the scrub bar: from x0 to x1, at y
    pub x0: f32,
    pub x1: f32,
    pub bar_y: f32,
    /// the buttons' row: its centre line
    pub row_y: f32,
    /// each button: what, and its centre x
    pub buttons: Vec<(Hit, f32)>,
    /// where the time starts
    pub time_x: f32,
}

/// A button's size (points).
const BTN: f32 = 40.0;

pub fn layout(w: f32, h: f32, s: f32) -> Layout {
    let pad = 12.0 * s;
    let row_y = h - 26.0 * s;
    let bar_y = row_y - 30.0 * s;
    let b = BTN * s;
    // small: no previous / next (the player's bar has them)
    let left: &[Hit] = if w < 420.0 * s { &[Hit::Back, Hit::Play, Hit::Fwd] } else { &[Hit::Prev, Hit::Back, Hit::Play, Hit::Fwd, Hit::Next] };
    let mut buttons: Vec<(Hit, f32)> = left.iter().enumerate().map(|(i, &k)| (k, pad - 4.0 * s + b / 2.0 + i as f32 * b)).collect();
    let time_x = pad + left.len() as f32 * b + 4.0 * s;
    buttons.push((Hit::Full, w - pad + 4.0 * s - b / 2.0));
    Layout { w, h, s, x0: pad, x1: w - pad, bar_y, row_y, buttons, time_x }
}

impl Layout {
    /// The controls' strip: from a little above the bar to the bottom.
    pub fn in_strip(&self, y: f32) -> bool {
        y >= self.bar_y - 10.0 * self.s
    }

    pub fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        let s = self.s;
        if (y - self.bar_y).abs() <= 9.0 * s && x >= self.x0 - 6.0 * s && x <= self.x1 + 6.0 * s {
            return Some(Hit::Bar);
        }
        if (y - self.row_y).abs() <= BTN * s / 2.0 {
            return self.buttons.iter().find(|(_, cx)| (x - cx).abs() <= BTN * s / 2.0).map(|b| b.0);
        }
        None
    }

    /// Where on the song a point over the bar is (0..1).
    pub fn frac(&self, x: f32) -> f64 {
        (((x - self.x0) / (self.x1 - self.x0).max(1.0)) as f64).clamp(0.0, 1.0)
    }
}

/// "1:05", "12:40", "1:02:03".
pub fn clock_text(secs: f64) -> String {
    let t = secs.max(0.0) as u64;
    let (h, m, s) = (t / 3600, t / 60 % 60, t % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// A video's chapters: (start secs, title), in order, the first at 0.
pub type Chapters = Arc<[(f64, String)]>;

/// The chapter playing at `t`.
pub fn chapter_at(ch: &[(f64, String)], t: f64) -> Option<usize> {
    ch.iter().rposition(|c| c.0 <= t)
}

/// The bar's pieces, one per chapter: (from x, to x), a small gap between them.
pub fn segments(l: &Layout, ch: &[(f64, String)], dur: f64) -> Vec<(f32, f32)> {
    let x = |t: f64| l.x0 + (l.x1 - l.x0) * (t / dur).clamp(0.0, 1.0) as f32;
    let inner: Vec<f64> = ch.iter().map(|c| c.0).filter(|&t| t > 0.0 && t < dur).collect();
    if dur <= 0.0 || inner.is_empty() {
        return vec![(l.x0, l.x1)];
    }
    let gap = 2.0 * l.s;
    let mut out = Vec::new();
    let mut from = l.x0;
    for t in inner {
        let to = x(t);
        if to - from > gap * 2.0 {
            out.push((from, to - gap));
            from = to;
        }
    }
    out.push((from, l.x1));
    out
}

/// What to draw this time.
#[derive(Clone, Debug, PartialEq)]
pub struct Draw {
    pub pos: f64,
    pub dur: f64,
    pub playing: bool,
    pub full: bool,
    pub hot: Option<Hit>,
    /// the pointer over the bar: (x, the time there)
    pub over_bar: Option<(f32, f64)>,
    pub dragging: bool,
    /// the playing video's chapters (empty: none)
    pub chapters: Chapters,
}

impl Draw {
    /// What changes the picture (a redraw while paused only when this changes): the time
    /// to the second, the bar to the pixel.
    pub fn key(&self, l: &Layout) -> (u64, u64, bool, bool, Option<Hit>, Option<i32>, bool) {
        let px = if self.dur > 0.0 { ((self.pos / self.dur).clamp(0.0, 1.0) * (l.x1 - l.x0) as f64) as u64 } else { 0 };
        (self.pos as u64, px, self.playing, self.full, self.hot, self.over_bar.map(|o| o.0 as i32), self.dragging)
    }
}

const ACCENT: D2D1_COLOR_F = rgb(250, 140, 90, 1.0);

const fn rgb(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: r as f32 / 255.0, g: g as f32 / 255.0, b: b as f32 / 255.0, a }
}

fn white(a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a }
}

fn pt(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

fn rect(l: f32, t: f32, r: f32, b: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: l, top: t, right: r, bottom: b }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// The text formats, for one scale.
struct Fonts {
    s: f32,
    icon: IDWriteTextFormat,
    time: IDWriteTextFormat,
    ten: IDWriteTextFormat,
    /// a chapter's name: cut short with "..." where it doesn't fit
    chap: IDWriteTextFormat,
}

pub struct Painter {
    factory: ID2D1Factory1,
    dc: ID2D1DeviceContext,
    dw: IDWriteFactory,
    icon_font: &'static str,
    target: Option<ID2D1Bitmap1>,
    brush: ID2D1SolidColorBrush,
    fade: ID2D1LinearGradientBrush,
    fonts: Option<Fonts>,
}

impl Painter {
    pub unsafe fn new(dev: &ID3D11Device) -> Result<Painter> {
        unsafe {
            let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let d2dev = factory.CreateDevice(&dev.cast::<IDXGIDevice>()?)?;
            let dc = d2dev.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            // Windows 11's icons, else Windows 10's (the same code points for these)
            let mut icon_font = "Segoe MDL2 Assets";
            let mut fc = None;
            if dw.GetSystemFontCollection(&mut fc, false).is_ok()
                && let Some(fc) = fc
            {
                let (mut i, mut found) = (0u32, BOOL(0));
                if fc.FindFamilyName(w!("Segoe Fluent Icons"), &mut i, &mut found).is_ok() && found.as_bool() {
                    icon_font = "Segoe Fluent Icons";
                }
            }
            let brush = dc.CreateSolidColorBrush(&white(1.0), None)?;
            let stops = [D2D1_GRADIENT_STOP { position: 0.0, color: rgb(0, 0, 0, 0.0) }, D2D1_GRADIENT_STOP { position: 1.0, color: rgb(0, 0, 0, 0.72) }];
            let coll = dc.CreateGradientStopCollection(&stops, D2D1_COLOR_SPACE_SRGB, D2D1_COLOR_SPACE_SRGB, D2D1_BUFFER_PRECISION_8BPC_UNORM, D2D1_EXTEND_MODE_CLAMP, D2D1_COLOR_INTERPOLATION_MODE_STRAIGHT)?;
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: pt(0.0, 0.0), endPoint: pt(0.0, 1.0) };
            let fade = dc.CreateLinearGradientBrush(&props, None, &coll)?;
            Ok(Painter { factory, dc, dw, icon_font, target: None, brush, fade, fonts: None })
        }
    }

    /// Let go of the back buffer (before the swap chain is resized).
    pub fn drop_target(&mut self) {
        if self.target.take().is_some() {
            unsafe { self.dc.SetTarget(None::<&ID2D1Image>) };
        }
    }

    unsafe fn format(&self, family: &str, weight: DWRITE_FONT_WEIGHT, size: f32, center: bool) -> Result<IDWriteTextFormat> {
        unsafe {
            let fam: Vec<u16> = family.encode_utf16().chain(std::iter::once(0)).collect();
            let f = self.dw.CreateTextFormat(PCWSTR(fam.as_ptr()), None::<&IDWriteFontCollection>, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("en-us"))?;
            f.SetTextAlignment(if center { DWRITE_TEXT_ALIGNMENT_CENTER } else { DWRITE_TEXT_ALIGNMENT_LEADING })?;
            f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            Ok(f)
        }
    }

    unsafe fn fonts(&mut self, s: f32) -> Result<()> {
        unsafe {
            if self.fonts.as_ref().is_some_and(|f| f.s == s) {
                return Ok(());
            }
            let fonts = Fonts {
                s,
                icon: self.format(self.icon_font, DWRITE_FONT_WEIGHT_NORMAL, 18.0 * s, true)?,
                time: self.format("Segoe UI Variable Text", DWRITE_FONT_WEIGHT_NORMAL, 13.0 * s, false)?,
                ten: self.format("Segoe UI Variable Text", DWRITE_FONT_WEIGHT_SEMI_BOLD, 7.5 * s, true)?,
                chap: {
                    let f = self.format("Segoe UI Variable Text", DWRITE_FONT_WEIGHT_SEMI_BOLD, 13.0 * s, false)?;
                    let sign = self.dw.CreateEllipsisTrimmingSign(&f)?;
                    f.SetTrimming(&DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 }, &sign)?;
                    f
                },
            };
            self.fonts = Some(fonts);
            Ok(())
        }
    }

    fn color(&self, c: D2D1_COLOR_F) -> &ID2D1SolidColorBrush {
        unsafe { self.brush.SetColor(&c) };
        &self.brush
    }

    unsafe fn text(&self, s: &str, f: &IDWriteTextFormat, r: D2D_RECT_F, c: D2D1_COLOR_F) {
        unsafe { self.dc.DrawText(&wide(s), f, &r, self.color(c), D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL) };
    }

    /// How wide a line of text is.
    unsafe fn measure(&self, s: &str, f: &IDWriteTextFormat) -> f32 {
        unsafe {
            let mut m = DWRITE_TEXT_METRICS::default();
            match self.dw.CreateTextLayout(&wide(s), f, 10000.0, 1000.0) {
                Ok(tl) if tl.GetMetrics(&mut m).is_ok() => m.widthIncludingTrailingWhitespace,
                _ => s.chars().count() as f32 * f.GetFontSize() * 0.55,
            }
        }
    }

    /// A round arrow with "10" in it: back (anticlockwise) or forward.
    unsafe fn ten(&self, cx: f32, cy: f32, s: f32, fwd: bool) -> Result<()> {
        unsafe {
            let r = 8.5 * s;
            let dir = if fwd { 1.0 } else { -1.0 };
            // from 30 degrees past the top, round to the top: the arrowhead points on
            let a = 30f32.to_radians();
            let start = pt(cx + dir * r * a.sin(), cy - r * a.cos());
            let top = pt(cx, cy - r);
            let g = self.factory.CreatePathGeometry()?;
            let sink = g.Open()?;
            sink.BeginFigure(start, D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddArc(&D2D1_ARC_SEGMENT { point: top, size: D2D_SIZE_F { width: r, height: r }, rotationAngle: 0.0, sweepDirection: if fwd { D2D1_SWEEP_DIRECTION_CLOCKWISE } else { D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE }, arcSize: D2D1_ARC_SIZE_LARGE });
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            // the head
            let h = 3.6 * s;
            sink.BeginFigure(pt(cx + dir * h, cy - r), D2D1_FIGURE_BEGIN_FILLED);
            sink.AddLine(pt(cx - dir * 0.5 * s, cy - r - h));
            sink.AddLine(pt(cx - dir * 0.5 * s, cy - r + h));
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
            self.dc.DrawGeometry(&g, self.color(white(1.0)), 1.7 * s, None::<&ID2D1StrokeStyle>);
            self.dc.FillGeometry(&g, &self.brush, None::<&ID2D1Brush>);
            if let Some(f) = &self.fonts {
                self.text("10", &f.ten, rect(cx - 10.0 * s, cy - 6.0 * s, cx + 10.0 * s, cy + 7.0 * s), white(1.0));
            }
            Ok(())
        }
    }

    /// Draw the controls over the picture already on the back buffer.
    pub unsafe fn draw(&mut self, swap: &IDXGISwapChain1, l: &Layout, d: &Draw) -> Result<()> {
        unsafe {
            if self.target.is_none() {
                let surface: IDXGISurface = swap.GetBuffer(0)?;
                let props = D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                    dpiX: 96.0,
                    dpiY: 96.0,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                    colorContext: ManuallyDrop::new(None),
                };
                let t = self.dc.CreateBitmapFromDxgiSurface(&surface, Some(&props))?;
                self.dc.SetTarget(&t);
                self.target = Some(t);
            }
            let s = l.s;
            self.fonts(s)?;
            self.dc.BeginDraw();
            {
                let top = l.bar_y - 70.0 * s;
                self.fade.SetStartPoint(pt(0.0, top));
                self.fade.SetEndPoint(pt(0.0, l.h));
                self.dc.FillRectangle(&rect(0.0, top, l.w, l.h), &self.fade);
                // the bar: thicker, with its knob, while the pointer is on it
                let big = d.over_bar.is_some() || d.dragging;
                let th = if big { 2.5 * s } else { 1.5 * s };
                let f = if d.dur > 0.0 { (d.pos / d.dur).clamp(0.0, 1.0) as f32 } else { 0.0 };
                let px = l.x0 + (l.x1 - l.x0) * f;
                let hover_x = d.over_bar.filter(|_| !d.dragging).map(|o| o.0.clamp(l.x0, l.x1));
                let segs = segments(l, &d.chapters, d.dur);
                for &(a, b) in &segs {
                    // the chapter under the pointer stands out, like YouTube's
                    let under = segs.len() > 1 && hover_x.is_some_and(|x| x >= a - 1.0 * s && x <= b + 2.0 * s);
                    let th = if under { th + 1.5 * s } else { th };
                    self.dc.FillRectangle(&rect(a, l.bar_y - th, b, l.bar_y + th), self.color(white(0.3)));
                    if let Some(x) = hover_x.filter(|&x| x > a) {
                        self.dc.FillRectangle(&rect(a, l.bar_y - th, x.min(b), l.bar_y + th), self.color(white(0.45)));
                    }
                    if px > a {
                        self.dc.FillRectangle(&rect(a, l.bar_y - th, px.min(b), l.bar_y + th), self.color(ACCENT));
                    }
                }
                if big {
                    let r = 6.5 * s;
                    self.dc.FillEllipse(&D2D1_ELLIPSE { point: pt(px, l.bar_y), radiusX: r, radiusY: r }, self.color(ACCENT));
                }
                // the time under the pointer, above the bar
                if let Some((x, t)) = d.over_bar.filter(|_| !d.dragging).or(d.dragging.then_some((px, d.pos)))
                    && let Some(fo) = &self.fonts
                {
                    let txt = clock_text(t);
                    let name = chapter_at(&d.chapters, t).map(|i| d.chapters[i].1.as_str()).filter(|n| !n.is_empty());
                    let mut bw = self.measure(&txt, &fo.time) + 14.0 * s;
                    if let Some(n) = name {
                        bw = bw.max(self.measure(n, &fo.chap) + 16.0 * s).min((300.0 * s).min(l.x1 - l.x0));
                    }
                    let bx = (x - bw / 2.0).clamp(l.x0, (l.x1 - bw).max(l.x0));
                    let top = l.bar_y - if name.is_some() { 54.0 } else { 36.0 } * s;
                    let r = rect(bx, top, bx + bw, l.bar_y - 12.0 * s);
                    self.dc.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 4.0 * s, radiusY: 4.0 * s }, self.color(rgb(28, 28, 28, 0.92)));
                    let time_r = rect(bx, r.bottom - 24.0 * s, bx + bw, r.bottom);
                    if let Some(n) = name {
                        fo.chap.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                        self.text(n, &fo.chap, rect(bx + 8.0 * s, top + 3.0 * s, bx + bw - 8.0 * s, top + 23.0 * s), white(1.0));
                        fo.chap.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
                    }
                    fo.time.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                    self.text(&txt, &fo.time, time_r, white(if name.is_some() { 0.8 } else { 1.0 }));
                    fo.time.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
                }
                // the buttons
                let half = BTN * s / 2.0;
                for &(k, cx) in &l.buttons {
                    if d.hot == Some(k) {
                        self.dc.FillEllipse(&D2D1_ELLIPSE { point: pt(cx, l.row_y), radiusX: half - 2.0 * s, radiusY: half - 2.0 * s }, self.color(white(0.14)));
                    }
                    let glyph = match k {
                        Hit::Prev => "\u{E892}",
                        Hit::Next => "\u{E893}",
                        Hit::Play if d.playing => "\u{E769}",
                        Hit::Play => "\u{E768}",
                        Hit::Full if d.full => "\u{E73F}",
                        Hit::Full => "\u{E740}",
                        Hit::Back | Hit::Fwd => {
                            self.ten(cx, l.row_y + 1.0 * s, s, k == Hit::Fwd)?;
                            continue;
                        }
                        Hit::Bar => continue,
                    };
                    if let Some(f) = &self.fonts {
                        self.text(glyph, &f.icon, rect(cx - half, l.row_y - half, cx + half, l.row_y + half), white(1.0));
                    }
                }
                if d.dur > 0.0
                    && let Some(f) = &self.fonts
                {
                    let txt = format!("{} / {}", clock_text(d.pos), clock_text(d.dur));
                    let right = l.buttons.iter().find(|b| b.0 == Hit::Full).map_or(l.w, |b| b.1 - half);
                    if right - l.time_x > 90.0 * s {
                        self.text(&txt, &f.time, rect(l.time_x, l.row_y - half, right, l.row_y + half), white(0.92));
                        // the chapter playing: " • Its name", cut short to fit
                        if let Some(n) = chapter_at(&d.chapters, d.pos).map(|i| d.chapters[i].1.as_str()).filter(|n| !n.is_empty()) {
                            let x = l.time_x + self.measure(&txt, &f.time) + 6.0 * s;
                            let end = right - 8.0 * s;
                            if end - x > 50.0 * s {
                                self.text(&format!("•  {n}"), &f.chap, rect(x, l.row_y - half, end, l.row_y + half), white(0.92));
                            }
                        }
                    }
                }
            }
            self.dc.EndDraw(None, None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hits_the_bar_and_the_buttons() {
        let l = layout(1280.0, 720.0, 1.0);
        assert_eq!(l.hit(640.0, l.bar_y), Some(Hit::Bar));
        assert_eq!(l.hit(640.0, l.bar_y + 7.0), Some(Hit::Bar));
        let play = l.buttons.iter().find(|b| b.0 == Hit::Play).unwrap().1;
        assert_eq!(l.hit(play, l.row_y), Some(Hit::Play));
        assert_eq!(l.hit(1270.0 - 20.0, l.row_y), Some(Hit::Full));
        assert_eq!(l.hit(640.0, 300.0), None);
        assert!(!l.in_strip(300.0) && l.in_strip(l.row_y));
        assert_eq!(l.frac(l.x0 - 50.0), 0.0);
        assert_eq!(l.frac(l.x1 + 50.0), 1.0);
        assert!((l.frac((l.x0 + l.x1) / 2.0) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn small_players_drop_previous_and_next_and_scale_with_the_screen() {
        let small = layout(400.0, 225.0, 1.0);
        assert!(!small.buttons.iter().any(|b| b.0 == Hit::Prev || b.0 == Hit::Next));
        let hi = layout(2560.0, 1440.0, 2.0);
        assert_eq!(hi.row_y, 1440.0 - 52.0);
        assert!(hi.buttons.iter().any(|b| b.0 == Hit::Next));
    }

    #[test]
    fn chapters_split_the_bar() {
        let l = layout(1000.0 + 24.0, 720.0, 1.0); // the bar: 12..1012, 1000 px
        let ch: Chapters = vec![(0.0, "A".to_string()), (25.0, "B".to_string()), (75.0, "C".to_string())].into();
        assert_eq!(segments(&l, &ch, 100.0), vec![(12.0, 260.0), (262.0, 760.0), (762.0, 1012.0)]);
        assert_eq!(segments(&l, &[], 100.0), vec![(12.0, 1012.0)]);
        assert_eq!(segments(&l, &ch, 0.0), vec![(12.0, 1012.0)]);
        // a chapter past the song's end is left off
        assert_eq!(segments(&l, &ch, 50.0).len(), 2);
        assert_eq!(chapter_at(&ch, 0.0), Some(0));
        assert_eq!(chapter_at(&ch, 24.9), Some(0));
        assert_eq!(chapter_at(&ch, 25.0), Some(1));
        assert_eq!(chapter_at(&ch, 500.0), Some(2));
        assert_eq!(chapter_at(&[], 5.0), None);
    }

    #[test]
    fn times_read_like_youtubes() {
        assert_eq!(clock_text(65.4), "1:05");
        assert_eq!(clock_text(760.0), "12:40");
        assert_eq!(clock_text(3723.0), "1:02:03");
        assert_eq!(clock_text(-3.0), "0:00");
    }
}
