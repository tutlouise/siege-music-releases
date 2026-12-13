//! The launch picture: the owner's painting, shown whole, then collapsing in a spiral
//! (shrinking and turning as it falls into the logo's corner) to show the app, which
//! loaded behind it. A click or key ends it sooner. Its texture is freed when it ends.
//! The setting `splash` turns it off.
use std::f32::consts::TAU;
use std::time::Instant;

use egui::{Color32, Context, Id, LayerId, Mesh, Order, Pos2, Rect, Sense, TextureHandle, Vec2, pos2, vec2};

const FADE_IN: f32 = 0.18;
const HOLD: f32 = 0.9;
const SPIRAL: f32 = 0.85;
/// Turns made while collapsing.
const TURNS: f32 = 2.25;
/// Where it collapses to: the logo's spot (top left), in points from the corner.
const TARGET: Vec2 = vec2(87.0, 28.0);

pub struct Splash {
    tex: Option<TextureHandle>,
    size: Vec2,
    start: Option<Instant>,
    /// a click or key: the spiral starts now (or ends, if already going)
    skipped_at: Option<f32>,
}

impl Splash {
    pub fn new() -> Splash {
        Splash { tex: None, size: Vec2::ZERO, start: None, skipped_at: None }
    }

    /// Draw it over the app. False once it's over (drop it then).
    pub fn paint(&mut self, ctx: &Context) -> bool {
        if self.tex.is_none() {
            let Some(img) = crate::art::decode(include_bytes!("../assets/splash.jpg"), 1200) else { return false };
            self.size = vec2(img.width() as f32, img.height() as f32);
            self.tex = Some(ctx.load_texture("splash", img, egui::TextureOptions::LINEAR));
        }
        let start = *self.start.get_or_insert_with(Instant::now);
        let mut t = start.elapsed().as_secs_f32();
        let screen = ctx.content_rect();

        // swallow input while it shows: a click or key ends it, and never reaches the app
        let hit = egui::Area::new(Id::unique("splash-hit"))
            .order(Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| ui.allocate_rect(screen, Sense::click()))
            .inner;
        let key = ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Key { pressed: true, .. })));
        if (hit.clicked() || key) && self.skipped_at.is_none() {
            self.skipped_at = Some(t);
        }
        // a skip during the hold jumps to the spiral; during the spiral, it hurries it
        let spiral_from = match self.skipped_at {
            Some(s) if s < FADE_IN + HOLD => s,
            _ => FADE_IN + HOLD,
        };
        let speed = if self.skipped_at.is_some_and(|s| s >= FADE_IN + HOLD) { 2.5 } else { 1.0 };
        if t > spiral_from {
            t = spiral_from + (t - spiral_from) * speed;
        }
        let p = ((t - spiral_from) / SPIRAL).clamp(0.0, 1.0);
        if p >= 1.0 {
            self.tex = None; // the picture's memory goes back
            return false;
        }

        let painter = ctx.layer_painter(LayerId::new(Order::Foreground, Id::unique("splash")));
        let fade_in = (t / FADE_IN).clamp(0.0, 1.0);
        // the dark behind it lifts as it collapses
        let veil = (1.0 - smooth(p)) * fade_in;
        painter.rect_filled(screen, 0.0, Color32::from_black_alpha((veil * 255.0) as u8));

        // whole picture, fitted to 86% of the window
        let fit = (screen.width() * 0.86 / self.size.x).min(screen.height() * 0.86 / self.size.y);
        let e = p * p; // eases in: slow start, then falls away
        let scale = fit * (1.0 - e).max(0.0);
        let angle = TAU * TURNS * e;
        // the centre swirls from the middle to the logo's corner
        let c0 = screen.center();
        let c1 = screen.min + TARGET;
        let swirl = vec2((angle * 0.5).cos(), (angle * 0.5).sin()) * 60.0 * (e * (1.0 - e)) * 4.0;
        let c = c0 + (c1 - c0) * e + swirl;
        let alpha = fade_in * (1.0 - smooth(((p - 0.8) / 0.2).clamp(0.0, 1.0)));
        if let Some(tex) = &self.tex {
            painter.add(quad(tex.id(), c, self.size * scale, angle, Color32::from_white_alpha((alpha * 255.0) as u8)));
        }
        ctx.request_repaint();
        true
    }
}

fn smooth(x: f32) -> f32 {
    x * x * (3.0 - 2.0 * x)
}

/// A picture of `size` centred on `c`, turned by `angle`.
fn quad(tex: egui::TextureId, c: Pos2, size: Vec2, angle: f32, tint: Color32) -> Mesh {
    let (s, co) = angle.sin_cos();
    let h = size / 2.0;
    let corner = |x: f32, y: f32| pos2(c.x + x * co - y * s, c.y + x * s + y * co);
    let mut m = Mesh::with_texture(tex);
    let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    let pts = [corner(-h.x, -h.y), corner(h.x, -h.y), corner(h.x, h.y), corner(-h.x, h.y)];
    let uvs = [uv.left_top(), uv.right_top(), uv.right_bottom(), uv.left_bottom()];
    for (p, u) in pts.iter().zip(uvs) {
        m.vertices.push(egui::epaint::Vertex { pos: *p, uv: u, color: tint });
    }
    m.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
    m
}
