//! A small CPU renderer for egui's triangles: no GPU driver, so none of the tens of
//! megabytes a graphics driver maps into the process.
//!
//! The window is split into 32x32 tiles. Each frame, every tile gets a hash of the
//! triangles that touch it; only tiles whose hash changed are drawn again and handed
//! to Windows. While a song plays, a repaint usually redraws just the time label and
//! the seek bar: a few tiles, not the whole window.
use std::collections::HashMap;

use egui::epaint::textures::TexturesDelta;
use egui::epaint::{ClippedPrimitive, ImageData, Primitive, TextureId, Vertex};

const T: usize = 32;

/// Tiles drawn since start (for the selftest).
/// Bytes held by textures, and the text atlas size (w << 32 | h): for the selftest.
pub static TEX_BYTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static ATLAS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static TILES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Draw and hand over every tile next frame: a child window (the video) that moved or
/// hid uncovers pixels whose tiles didn't change, so the tile check alone keeps old ones.
pub static REDRAW_ALL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The last frame's triangle setup + tile hashing, and its pixel drawing (µs; for the selftest).
pub static PREP_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static DRAW_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
const CLEAR: u32 = 0x001b1b1b;

struct Tex {
    w: usize,
    h: usize,
    /// Premultiplied RGBA, one u32 per texel (r in the low byte).
    px: Vec<u32>,
    /// Bilinear sampling (pictures); text atlas texels map 1:1 to pixels, so nearest.
    smooth: bool,
}

#[derive(Clone, Copy)]
struct V {
    x: f32,
    y: f32,
    u: f32,
    v: f32,
    c: [f32; 4],
}

struct Tri {
    v: [V; 3],
    tex: TextureId,
    /// Pixel rectangle this triangle may touch: bbox ∩ clip, [x0, y0, x1, y1).
    r: [i32; 4],
    /// One colour and one texel everywhere (most rectangles): no per-pixel maths.
    flat: Option<u32>,
}

#[derive(Default)]
pub struct Raster {
    textures: HashMap<TextureId, Tex>,
    tris: Vec<Tri>,
    hashes: Vec<u64>,
    prev: Vec<u64>,
    dirty: Vec<bool>,
    w: usize,
    h: usize,
    pub frames: u64,
    pub tiles_drawn: u64,
}

fn mix(h: u64, x: u64) -> u64 {
    (h ^ x).wrapping_mul(0x100000001b3).rotate_left(23)
}

fn tex_key(t: TextureId) -> u64 {
    match t {
        TextureId::Managed(n) => n.wrapping_mul(2),
        TextureId::User(n) => n.wrapping_mul(2) | 1,
    }
}

impl Raster {
    fn set_textures(&mut self, d: &TexturesDelta) -> bool {
        let mut changed = false;
        for (&id, deltas) in &d.set {
            for delta in deltas {

                let ImageData::Color(img) = &delta.image;
                let [w, h] = img.resolution();
                let px: Vec<u32> = img.pixels().iter().map(|c| u32::from_le_bytes(c.to_array())).collect();
                let smooth = !matches!(id, TextureId::Managed(0));
                match delta.pos {
                    None => {
                        // a new picture only changes the tiles that draw it (their triangles
                        // name it, so their hashes change); replacing one in place changes
                        // every tile that used it: redraw everything then
                        if self.textures.insert(id, Tex { w, h, px, smooth }).is_some() {
                            changed = true;
                        }
                    }
                    Some([x0, y0]) => {
                        if let Some(t) = self.textures.get_mut(&id) {
                            for y in 0..h {
                                let dst = (y0 + y) * t.w + x0;
                                if y0 + y < t.h && x0 + w <= t.w {
                                    t.px[dst..dst + w].copy_from_slice(&px[y * w..y * w + w]);
                                }
                            }
                        }
                    }
                }
            }
        }
        for id in &d.free {
            self.textures.remove(id);
        }
        if !d.set.is_empty() || !d.free.is_empty() {
            let all: usize = self.textures.values().map(|t| t.px.len() * 4).sum();
            TEX_BYTES.store(all as u64, std::sync::atomic::Ordering::Relaxed);
            if let Some(a) = self.textures.get(&TextureId::Managed(0)) {
                ATLAS.store(((a.w as u64) << 32) | a.h as u64, std::sync::atomic::Ordering::Relaxed);
            }
        }
        changed
    }

    /// Draw a frame. `present` gets the pixel buffer (0RGB u32, `w`x`h`), whether its old
    /// content is still there, and must return the damaged rectangles it was given.
    pub fn paint(
        &mut self,
        w: usize,
        h: usize,
        ppp: f32,
        deltas: &TexturesDelta,
        prims: &[ClippedPrimitive],
        present: impl FnOnce(&mut dyn FnMut(&mut [u32], bool) -> Vec<[usize; 4]>),
    ) {
        let mut full = self.set_textures(deltas) | REDRAW_ALL.swap(false, std::sync::atomic::Ordering::Relaxed);
        if w != self.w || h != self.h {
            self.w = w;
            self.h = h;
            full = true;
        }
        if w == 0 || h == 0 {
            return;
        }
        let (tw, th) = (w.div_ceil(T), h.div_ceil(T));
        self.hashes.clear();
        self.hashes.resize(tw * th, 0x9e3779b97f4a7c15);
        if self.prev.len() != tw * th {
            self.prev = vec![0; tw * th];
            full = true;
        }
        let t_prep = std::time::Instant::now();
        self.build(w, h, ppp, prims);

        // hash: which tiles look different from last frame
        for t in &self.tris {
            // a picture can be named a frame before its pixels arrive (loaded on another
            // thread): its tiles must be drawn again when they do
            let mut hh = tex_key(t.tex) ^ if self.textures.contains_key(&t.tex) { 0 } else { 0x5bd1_e995_0000 };
            for v in &t.v {
                hh = mix(hh, ((v.x.to_bits() as u64) << 32) | v.y.to_bits() as u64);
                hh = mix(hh, ((v.u.to_bits() as u64) << 32) | v.v.to_bits() as u64);
                hh = mix(hh, (v.c[0] as u64) << 48 | (v.c[1] as u64) << 32 | (v.c[2] as u64) << 16 | v.c[3] as u64);
            }
            hh = mix(hh, (t.r[0] as u64) << 48 ^ (t.r[1] as u64) << 32 ^ (t.r[2] as u64) << 16 ^ t.r[3] as u64);
            for ty in t.r[1] as usize / T..=(t.r[3] as usize - 1) / T {
                for tx in t.r[0] as usize / T..=(t.r[2] as usize - 1) / T {
                    let k = &mut self.hashes[ty * tw + tx];
                    *k = mix(*k, hh);
                }
            }
        }
        self.dirty.clear();
        self.dirty.extend(self.hashes.iter().zip(&self.prev).map(|(a, b)| full || a != b));
        std::mem::swap(&mut self.hashes, &mut self.prev);
        if !self.dirty.iter().any(|d| *d) {
            return; // nothing changed on screen
        }
        self.frames += 1;
        let (tris, textures, dirty) = (&self.tris, &self.textures, &mut self.dirty);
        let mut drawn = 0u64;
        PREP_US.store(t_prep.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
        present(&mut |buf: &mut [u32], kept: bool| {
            let t_draw = std::time::Instant::now();
            if !kept {
                dirty.iter_mut().for_each(|d| *d = true);
            }
            drawn = dirty.iter().filter(|d| **d).count() as u64;
            // a big change (scrolling, a new page): bands of tile rows drawn side by side on
            // a few threads, only for this frame; a small one (the clock) on this thread
            let threads = if drawn > 96 { std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, 8) } else { 1 };
            // bands of two tile rows, taken by whichever thread is free (pictures make some
            // bands much slower than others)
            let rows = if threads == 1 { th.max(1) } else { 2 };
            let dirty: &[bool] = dirty;
            let band = |ty0: usize, part: &mut [u32]| {
                let ty1 = (ty0 + rows).min(th);
                let py0 = ty0 * T;
                for ty in ty0..ty1 {
                    for tx in 0..tw {
                        if dirty[ty * tw + tx] {
                            let (x0, y0) = (tx * T, ty * T);
                            let (x1, y1) = ((x0 + T).min(w), (y0 + T).min(h));
                            for y in y0..y1 {
                                part[(y - py0) * w + x0..(y - py0) * w + x1].fill(CLEAR);
                            }
                        }
                    }
                }
                for t in tris {
                    let (t0, t1) = (t.r[1] as usize / T, (t.r[3] as usize - 1) / T);
                    if t1 < ty0 || t0 >= ty1 {
                        continue;
                    }
                    let Some(tex) = textures.get(&t.tex) else { continue };
                    for ty in t0.max(ty0)..=t1.min(ty1 - 1) {
                        for tx in t.r[0] as usize / T..=(t.r[2] as usize - 1) / T {
                            if !dirty[ty * tw + tx] {
                                continue;
                            }
                            let r = [
                                t.r[0].max((tx * T) as i32),
                                t.r[1].max((ty * T) as i32),
                                t.r[2].min(((tx + 1) * T) as i32),
                                t.r[3].min(((ty + 1) * T) as i32),
                            ];
                            raster(part, py0, w, t, r, tex);
                        }
                    }
                }
            };
            if threads == 1 {
                band(0, &mut buf[..w * h]);
            } else {
                let parts: Vec<std::sync::Mutex<&mut [u32]>> = buf[..w * h].chunks_mut(rows * T * w).map(std::sync::Mutex::new).collect();
                let next = std::sync::atomic::AtomicUsize::new(0);
                let work = || {
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(part) = parts.get(i) else { break };
                        let mut part = part.lock().unwrap();
                        band(i * rows, &mut part);
                    }
                };
                std::thread::scope(|s| {
                    for _ in 1..threads {
                        s.spawn(&work);
                    }
                    work();
                });
            }
            // damaged rectangles: runs of dirty tiles per tile row
            DRAW_US.store(t_draw.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
            let mut rects = Vec::new();
            for ty in 0..th {
                let mut tx = 0;
                while tx < tw {
                    if dirty[ty * tw + tx] {
                        let s = tx;
                        while tx < tw && dirty[ty * tw + tx] {
                            tx += 1;
                        }
                        let (x0, y0) = (s * T, ty * T);
                        let r = [x0, y0, (tx * T).min(w) - x0, ((ty + 1) * T).min(h) - y0];
                        // the same run on the row above: one taller rectangle (fewer copies to Windows)
                        match rects.iter_mut().rev().find(|p: &&mut [usize; 4]| p[0] == r[0] && p[2] == r[2] && p[1] + p[3] == r[1]) {
                            Some(p) => p[3] += r[3],
                            None => rects.push(r),
                        }
                    } else {
                        tx += 1;
                    }
                }
            }
            rects
        });
        self.tiles_drawn += drawn;
        TILES.fetch_add(drawn, std::sync::atomic::Ordering::Relaxed);
        if drawn > 60 && !crate::selftest::scrolling() {
            crate::selftest::log(&format!("frame {}: {drawn} tiles (textures/resize full={full})", self.frames));
        }
    }

    fn build(&mut self, w: usize, h: usize, ppp: f32, prims: &[ClippedPrimitive]) {
        self.tris.clear();
        for p in prims {
            let Primitive::Mesh(mesh) = &p.primitive else { continue };
            let c = p.clip_rect;
            let clip = [
                ((c.min.x * ppp).round() as i32).clamp(0, w as i32),
                ((c.min.y * ppp).round() as i32).clamp(0, h as i32),
                ((c.max.x * ppp).round() as i32).clamp(0, w as i32),
                ((c.max.y * ppp).round() as i32).clamp(0, h as i32),
            ];
            if clip[0] >= clip[2] || clip[1] >= clip[3] {
                continue;
            }
            let cv = |v: &Vertex| V {
                x: v.pos.x * ppp,
                y: v.pos.y * ppp,
                u: v.uv.x,
                v: v.uv.y,
                c: { let a = v.color.to_array(); [a[0] as f32, a[1] as f32, a[2] as f32, a[3] as f32] },
            };
            for idx in mesh.indices.as_chunks::<3>().0 {
                let (a, b, cc) = (&mesh.vertices[idx[0] as usize], &mesh.vertices[idx[1] as usize], &mesh.vertices[idx[2] as usize]);
                if a.color.a() == 0 && b.color.a() == 0 && cc.color.a() == 0 {
                    continue; // fully transparent (feathering edges)
                }
                let v = [cv(a), cv(b), cv(cc)];
                let x0 = v.iter().map(|v| v.x).fold(f32::MAX, f32::min).floor() as i32;
                let y0 = v.iter().map(|v| v.y).fold(f32::MAX, f32::min).floor() as i32;
                let x1 = v.iter().map(|v| v.x).fold(f32::MIN, f32::max).ceil() as i32;
                let y1 = v.iter().map(|v| v.y).fold(f32::MIN, f32::max).ceil() as i32;
                let r = [x0.max(clip[0]), y0.max(clip[1]), x1.min(clip[2]), y1.min(clip[3])];
                if r[0] >= r[2] || r[1] >= r[3] {
                    continue;
                }
                let flat = (a.color == b.color && a.color == cc.color && a.uv == b.uv && a.uv == cc.uv).then(|| {
                    let texel = self.textures.get(&mesh.texture_id).map(|t| sample(t, a.uv.x, a.uv.y)).unwrap_or(0xffffffff);
                    modulate(a.color.to_array().map(|x| x as f32), texel)
                });
                self.tris.push(Tri { v, tex: mesh.texture_id, r, flat });
            }
        }
    }
}

#[inline]
fn sample(t: &Tex, u: f32, v: f32) -> u32 {
    if !t.smooth {
        let x = ((u * t.w as f32) as isize).clamp(0, t.w as isize - 1) as usize;
        let y = ((v * t.h as f32) as isize).clamp(0, t.h as isize - 1) as usize;
        return t.px[y * t.w + x];
    }
    let fx = (u * t.w as f32 - 0.5).clamp(0.0, (t.w - 1) as f32);
    let fy = (v * t.h as f32 - 0.5).clamp(0.0, (t.h - 1) as f32);
    let (x0, y0) = (fx as usize, fy as usize);
    let (x1, y1) = ((x0 + 1).min(t.w - 1), (y0 + 1).min(t.h - 1));
    let (ax, ay) = (fx - x0 as f32, fy - y0 as f32);
    let p = |x: usize, y: usize| t.px[y * t.w + x].to_le_bytes();
    let (a, b, c, d) = (p(x0, y0), p(x1, y0), p(x0, y1), p(x1, y1));
    let mut o = [0u8; 4];
    for i in 0..4 {
        let top = a[i] as f32 + (b[i] as f32 - a[i] as f32) * ax;
        let bot = c[i] as f32 + (d[i] as f32 - c[i] as f32) * ax;
        o[i] = (top + (bot - top) * ay + 0.5) as u8;
    }
    u32::from_le_bytes(o)
}

/// Vertex colour (premultiplied, 0..255) times texel -> premultiplied RGBA u32.
#[inline]
fn modulate(c: [f32; 4], texel: u32) -> u32 {
    let t = texel.to_le_bytes();
    let m = |i: usize| ((c[i] * t[i] as f32) / 255.0 + 0.5).min(255.0) as u32;
    m(0) | m(1) << 8 | m(2) << 16 | m(3) << 24
}

/// Premultiplied source over a 0RGB destination pixel.
#[inline]
fn blend(dst: &mut u32, src: u32) {
    let a = src >> 24;
    if a == 255 {
        *dst = (src & 0xff) << 16 | (src & 0xff00) | (src >> 16 & 0xff);
        return;
    }
    if src == 0 {
        return;
    }
    let inv = 255 - a;
    let d = *dst;
    let ch = |s: u32, d: u32| (s + (d * inv + 127) / 255).min(255);
    let r = ch(src & 0xff, d >> 16 & 0xff);
    let g = ch(src >> 8 & 0xff, d >> 8 & 0xff);
    let b = ch(src >> 16 & 0xff, d & 0xff);
    *dst = r << 16 | g << 8 | b;
}

fn edge(a: &V, b: &V, x: f32, y: f32) -> f32 {
    (b.x - a.x) * (y - a.y) - (b.y - a.y) * (x - a.x)
}

/// Is the edge a->b a top or left edge (for a triangle with positive area)?
fn top_left(a: &V, b: &V) -> bool {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    (dy == 0.0 && dx < 0.0) || dy > 0.0
}

/// Linear interpolation of two premultiplied RGBA pixels, `t` in 0..=256 (two channels
/// at a time).
#[inline]
fn lerp_px(a: u32, b: u32, t: u32) -> u32 {
    const M: u32 = 0x00ff_00ff;
    let s = 256 - t;
    let lo = (((a & M) * s + (b & M) * t) >> 8) & M;
    let hi = ((((a >> 8) & M) * s + ((b >> 8) & M) * t) >> 8) & M;
    lo | (hi << 8)
}

/// Bilinear sample in 8-bit fixed point: `fx`, `fy` are texel coordinates * 256.
#[inline]
fn sample_fixed(t: &Tex, fx: i32, fy: i32) -> u32 {
    let maxx = ((t.w as i32 - 1) << 8).max(0);
    let maxy = ((t.h as i32 - 1) << 8).max(0);
    let (fx, fy) = (fx.clamp(0, maxx), fy.clamp(0, maxy));
    let (x0, y0) = ((fx >> 8) as usize, (fy >> 8) as usize);
    let (x1, y1) = ((x0 + 1).min(t.w - 1), (y0 + 1).min(t.h - 1));
    let (ax, ay) = ((fx & 255) as u32, (fy & 255) as u32);
    let row0 = y0 * t.w;
    let row1 = y1 * t.w;
    let top = lerp_px(t.px[row0 + x0], t.px[row0 + x1], ax);
    let bot = lerp_px(t.px[row1 + x0], t.px[row1 + x1], ax);
    lerp_px(top, bot, ay)
}

/// Texel times an integer colour (0..=255 per channel, premultiplied).
#[inline]
fn modulate_i(c: [u32; 4], texel: u32) -> u32 {
    let m = |i: u32, k: u32| (((texel >> (i * 8)) & 255) * k + 127) / 255;
    m(0, c[0]) | m(1, c[1]) << 8 | m(2, c[2]) << 16 | m(3, c[3]) << 24
}

/// Draw triangle `t` clipped to the pixel rectangle `r` (window coordinates) into `buf`,
/// which holds window rows from `y0` on, `stride` pixels each.
///
/// Speed: each row's covered span is found from the edge equations (no per-pixel inside
/// tests), a one-colour triangle fills its span, and a textured one steps its texture
/// coordinates along the span and samples in fixed point.
fn raster(buf: &mut [u32], y0: usize, stride: usize, t: &Tri, r: [i32; 4], tex: &Tex) {
    if r[0] >= r[2] || r[1] >= r[3] {
        return;
    }
    let [mut a, mut b, c] = t.v;
    let mut area = edge(&a, &b, c.x, c.y);
    if area == 0.0 {
        return;
    }
    if area < 0.0 {
        std::mem::swap(&mut a, &mut b);
        area = -area;
    }
    // the triangle misses this tile entirely (a long thin one from a rounded picture's fan
    // only crosses a few of the tiles its box covers): all four corners outside one edge
    {
        let (x0, y0, x1, y1) = (r[0] as f32, r[1] as f32, r[2] as f32, r[3] as f32);
        for (p, q) in [(&b, &c), (&c, &a), (&a, &b)] {
            if edge(p, q, x0, y0) < 0.0 && edge(p, q, x1, y0) < 0.0 && edge(p, q, x0, y1) < 0.0 && edge(p, q, x1, y1) < 0.0 {
                return;
            }
        }
    }
    let tl = [top_left(&b, &c), top_left(&c, &a), top_left(&a, &b)];
    let inside = |w: f32, tl: bool| w > 0.0 || (w == 0.0 && tl);
    // d(edge)/dx for the three edges
    let ex = [-(c.y - b.y), -(a.y - c.y), -(b.y - a.y)];
    let inv = 1.0 / area;
    // texture / colour along x: d/dx of each attribute
    let attr = |f: &dyn Fn(&V) -> f32| (f(&a), f(&b), f(&c));
    let (ua, ub, uc) = attr(&|v| v.u);
    let (va, vb, vc) = attr(&|v| v.v);
    let du = (ex[0] * ua + ex[1] * ub + ex[2] * uc) * inv;
    let dv = (ex[0] * va + ex[1] * vb + ex[2] * vc) * inv;
    let one_colour = a.c == b.c && a.c == c.c;
    let ci = a.c.map(|x| x.round().clamp(0.0, 255.0) as u32);
    let white = one_colour && ci == [255, 255, 255, 255];
    let dc: [f32; 4] = std::array::from_fn(|i| (ex[0] * a.c[i] + ex[1] * b.c[i] + ex[2] * c.c[i]) * inv);
    let (tw, th) = (tex.w as f32 * 256.0, tex.h as f32 * 256.0);
    let flat_opaque = t.flat.filter(|s| s >> 24 == 255).map(|s| (s & 0xff) << 16 | (s & 0xff00) | (s >> 16 & 0xff));
    for y in r[1]..r[3] {
        let py = y as f32 + 0.5;
        let px0 = r[0] as f32 + 0.5;
        let w = [edge(&b, &c, px0, py), edge(&c, &a, px0, py), edge(&a, &b, px0, py)];
        // the covered span [lo, hi) of this row
        let (mut lo, mut hi) = (r[0], r[2]);
        for k in 0..3 {
            if ex[k] == 0.0 {
                if !inside(w[k], tl[k]) {
                    hi = lo;
                }
            } else {
                // pixels from r[0] where this edge is crossed, kept within the span (a
                // nearly level edge crosses billions of pixels away: no i32 overflow)
                let span = (r[2] - r[0] + 1) as f32;
                let cross = (-w[k] / ex[k]).clamp(-2.0, span + 1.0);
                if ex[k] > 0.0 {
                    lo = lo.max(r[0] + (cross.floor() as i32).max(-1));
                } else {
                    hi = hi.min(r[0] + (cross.ceil() as i32 + 1).min(r[2] - r[0] + 1));
                }
            }
        }
        let at = |x: i32| {
            let k = (x - r[0]) as f32;
            inside(w[0] + ex[0] * k, tl[0]) && inside(w[1] + ex[1] * k, tl[1]) && inside(w[2] + ex[2] * k, tl[2])
        };
        while lo < hi && !at(lo) {
            lo += 1;
        }
        while hi > lo && !at(hi - 1) {
            hi -= 1;
        }
        if lo >= hi {
            continue;
        }
        let base = (y as usize - y0) * stride;
        let row = &mut buf[base + lo as usize..base + hi as usize];
        if let Some(p) = flat_opaque {
            row.fill(p);
            continue;
        }
        if let Some(s) = t.flat {
            for px in row.iter_mut() {
                blend(px, s);
            }
            continue;
        }
        // attributes at the span's first pixel
        let k = (lo - r[0]) as f32;
        let l = [(w[0] + ex[0] * k) * inv, (w[1] + ex[1] * k) * inv, (w[2] + ex[2] * k) * inv];
        let mut u = l[0] * ua + l[1] * ub + l[2] * uc;
        let mut v = l[0] * va + l[1] * vb + l[2] * vc;
        let mut col: [f32; 4] = std::array::from_fn(|i| l[0] * a.c[i] + l[1] * b.c[i] + l[2] * c.c[i]);
        if tex.smooth && dv.abs() < 1e-9 && one_colour {
            // an upright picture (nearly all of them): one texture row pair for the whole
            // span, and each column's vertical mix computed once
            let fy = ((v * th - 128.0) as i32).clamp(0, ((tex.h as i32 - 1) << 8).max(0));
            let y0t = (fy >> 8) as usize;
            let y1t = (y0t + 1).min(tex.h - 1);
            let ay = (fy & 255) as u32;
            let (r0, r1) = (&tex.px[y0t * tex.w..y0t * tex.w + tex.w], &tex.px[y1t * tex.w..y1t * tex.w + tex.w]);
            let col_at = |x: usize| lerp_px(r0[x], r1[x], ay);
            let maxx = ((tex.w as i32 - 1) << 8).max(0);
            let mut cx = usize::MAX;
            let (mut c0, mut c1) = (0u32, 0u32);
            for px in row.iter_mut() {
                let fx = ((u * tw - 128.0) as i32).clamp(0, maxx);
                let x0 = (fx >> 8) as usize;
                if x0 != cx {
                    if cx != usize::MAX && x0 == cx + 1 {
                        c0 = c1;
                    } else {
                        c0 = col_at(x0);
                    }
                    c1 = col_at((x0 + 1).min(tex.w - 1));
                    cx = x0;
                }
                let texel = lerp_px(c0, c1, (fx & 255) as u32);
                blend(px, if white { texel } else { modulate_i(ci, texel) });
                u += du;
            }
        } else if tex.smooth {
            for px in row.iter_mut() {
                let texel = sample_fixed(tex, (u * tw - 128.0) as i32, (v * th - 128.0) as i32);
                let s = if white {
                    texel
                } else if one_colour {
                    modulate_i(ci, texel)
                } else {
                    modulate(col, texel)
                };
                blend(px, s);
                u += du;
                v += dv;
                if !one_colour {
                    for i in 0..4 {
                        col[i] += dc[i];
                    }
                }
            }
        } else {
            // the text atlas: one texel per pixel
            let (wf, hf) = (tex.w as f32, tex.h as f32);
            for px in row.iter_mut() {
                let x = ((u * wf) as isize).clamp(0, tex.w as isize - 1) as usize;
                let yy = ((v * hf) as isize).clamp(0, tex.h as isize - 1) as usize;
                let texel = tex.px[yy * tex.w + x];
                if texel != 0 {
                    let s = if one_colour { modulate_i(ci, texel) } else { modulate(col, texel) };
                    blend(px, s);
                }
                u += du;
                v += dv;
                if !one_colour {
                    for i in 0..4 {
                        col[i] += dc[i];
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Drawn tile by tile (as the painter does), a triangle covers exactly the pixels
    /// whose centres are inside it: long thin ones from rounded pictures included.
    #[test]
    fn tiles_cover_the_triangle_exactly() {
        let (w, h) = (256usize, 192usize);
        let tex = Tex { w: 1, h: 1, px: vec![0xffff_ffff], smooth: false };
        let mut seed = 12345u32;
        let mut rnd = |m: f32| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed % 100_000) as f32 / 100_000.0 * m
        };
        let mut cases: Vec<[(f32, f32); 3]> = vec![
            // a rounded picture's fan: from near its top-left corner to the bottom corners
            [(10.3, 2.0), (2.0, 180.0), (250.0, 186.0)],
            [(10.3, 2.0), (250.0, 186.0), (2.0, 180.0)],
            [(2.0, 10.0), (2.4, 170.0), (3.0, 180.0)],
            [(6.299999, 16.7), (18.3, 4.700001), (238.2, 4.700001)],
        ];
        for _ in 0..300 {
            cases.push([(rnd(w as f32), rnd(h as f32)), (rnd(w as f32), rnd(h as f32)), (rnd(w as f32), rnd(h as f32))]);
        }
        for p in cases {
            let v = |(x, y): (f32, f32)| V { x, y, u: 0.0, v: 0.0, c: [255.0; 4] };
            let t = Tri { v: [v(p[0]), v(p[1]), v(p[2])], tex: TextureId::Managed(0), r: [0, 0, w as i32, h as i32], flat: Some(0xff00_00ff) };
            let mut buf = vec![0u32; w * h];
            for ty in 0..h / T {
                for tx in 0..w / T {
                    raster(&mut buf, 0, w, &t, [(tx * T) as i32, (ty * T) as i32, ((tx + 1) * T) as i32, ((ty + 1) * T) as i32], &tex);
                }
            }
            let [mut a, mut b, c] = t.v;
            if edge(&a, &b, c.x, c.y) < 0.0 {
                std::mem::swap(&mut a, &mut b);
            }
            let mut wrong = 0;
            for y in 0..h {
                for x in 0..w {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    let e = [edge(&b, &c, px, py), edge(&c, &a, px, py), edge(&a, &b, px, py)];
                    // pixels exactly on an edge may go either way
                    if e.iter().any(|e| e.abs() < 1e-3) {
                        continue;
                    }
                    let inside = e.iter().all(|e| *e > 0.0);
                    if inside != (buf[y * w + x] != 0) {
                        wrong += 1;
                    }
                }
            }
            assert_eq!(wrong, 0, "triangle {p:?}");
        }
    }

    /// A card picture's half (seen missing in its top tiles on Home): every tile of it drawn.
    #[test]
    fn a_big_picture_triangle_fills_its_top_tiles() {
        let (w, h) = (640usize, 352usize);
        let tex = Tex { w: 320, h: 180, px: vec![0xff40_2080; 320 * 180], smooth: true };
        let v = |x: f32, y: f32, u: f32, vv: f32| V { x, y, u, v: vv, c: [255.0; 4] };
        let t = Tri {
            v: [v(43.5, 326.1755, 0.00087260036, 0.9602956), v(615.5, 326.1754, 0.9991274, 0.9602954), v(43.5, 28.82457, 0.00087260036, 0.03970458)],
            tex: TextureId::Managed(2),
            r: [43, 28, 616, 327],
            flat: None,
        };
        let mut buf = vec![0u32; w * h];
        for ty in 0..h / T {
            for tx in 0..w / T {
                let r = [t.r[0].max((tx * T) as i32), t.r[1].max((ty * T) as i32), t.r[2].min(((tx + 1) * T) as i32), t.r[3].min(((ty + 1) * T) as i32)];
                raster(&mut buf, 0, w, &t, r, &tex);
            }
        }
        let holes: Vec<(usize, usize)> = (40..320).flat_map(|y| (46..60).map(move |x| (x, y))).filter(|(x, y)| buf[y * w + x] == 0).take(10).collect();
        assert!(holes.is_empty(), "holes {holes:?}");
        // the same where it was on screen (big coordinates)
        let (w, h) = (2400usize, 576usize);
        let t = Tri {
            v: [v(1739.5, 550.1755, 0.00087260036, 0.9602956), v(2311.5, 550.1754, 0.9991274, 0.9602954), v(1739.5, 252.82457, 0.00087260036, 0.03970458)],
            tex: TextureId::Managed(2),
            r: [1739, 252, 2312, 551],
            flat: None,
        };
        let mut buf = vec![0u32; w * h];
        for ty in 0..h / T {
            for tx in 0..w / T {
                let r = [t.r[0].max((tx * T) as i32), t.r[1].max((ty * T) as i32), t.r[2].min(((tx + 1) * T) as i32), t.r[3].min(((ty + 1) * T) as i32)];
                raster(&mut buf, 0, w, &t, r, &tex);
            }
        }
        let holes: Vec<(usize, usize)> = (270..540).flat_map(|y| (1742..1760).map(move |x| (x, y))).filter(|(x, y)| buf[y * w + x] == 0).take(10).collect();
        assert!(holes.is_empty(), "holes on screen {holes:?}");
    }

    /// A picture drawn tile by tile looks the same as drawn in one go.
    #[test]
    fn pictures_drawn_by_tiles_match() {
        let (w, h) = (256usize, 192usize);
        let px: Vec<u32> = (0..64u32).map(|i| 0xff00_0000 | (i * 4) << 16 | (255 - i * 4) << 8 | (i * 37 % 256)).collect();
        let tex = Tex { w: 8, h: 8, px, smooth: true };
        // an upright picture as egui's rounded rectangle fan: corner points around the
        // rectangle, triangles (0, i, i + 1)
        let (x0, y0, x1, y1) = (6.3f32, 4.7f32, 250.2f32, 188.4f32);
        let mut ring = Vec::new();
        for k in 0..=8 {
            let a = std::f32::consts::FRAC_PI_2 * k as f32 / 8.0;
            ring.push((x0 + 12.0 - 12.0 * a.cos(), y0 + 12.0 - 12.0 * a.sin()));
        }
        for k in 0..=8 {
            let a = std::f32::consts::FRAC_PI_2 * k as f32 / 8.0;
            ring.push((x1 - 12.0 + 12.0 * a.sin(), y0 + 12.0 - 12.0 * a.cos()));
        }
        for k in 0..=8 {
            let a = std::f32::consts::FRAC_PI_2 * k as f32 / 8.0;
            ring.push((x1 - 12.0 + 12.0 * a.cos(), y1 - 12.0 + 12.0 * a.sin()));
        }
        for k in 0..=8 {
            let a = std::f32::consts::FRAC_PI_2 * k as f32 / 8.0;
            ring.push((x0 + 12.0 - 12.0 * a.sin(), y1 - 12.0 + 12.0 * a.cos()));
        }
        let v = |(x, y): (f32, f32)| V { x, y, u: (x - x0) / (x1 - x0), v: (y - y0) / (y1 - y0), c: [255.0; 4] };
        let tris: Vec<Tri> = (1..ring.len() - 1)
            .map(|i| Tri { v: [v(ring[0]), v(ring[i]), v(ring[i + 1])], tex: TextureId::Managed(1), r: [0, 0, w as i32, h as i32], flat: None })
            .collect();
        let (mut tiled, mut whole) = (vec![0u32; w * h], vec![0u32; w * h]);
        for t in &tris {
            raster(&mut whole, 0, w, t, t.r, &tex);
            for ty in 0..h / T {
                for tx in 0..w / T {
                    raster(&mut tiled, 0, w, t, [(tx * T) as i32, (ty * T) as i32, ((tx + 1) * T) as i32, ((ty + 1) * T) as i32], &tex);
                }
            }
        }
        let diff = |a: u32, b: u32| (0..4).map(|s| ((a >> (s * 8)) as u8).abs_diff((b >> (s * 8)) as u8)).max().unwrap();
        let bad = tiled.iter().zip(&whole).filter(|(a, b)| diff(**a, **b) > 2).count();
        let empty = (6..188).flat_map(|y| (20..236).map(move |x| (x, y))).chain((18..176).flat_map(|y| (7..250).map(move |x| (x, y)))).filter(|(x, y)| tiled[y * w + x] == 0).count();
        let holes: Vec<(usize, usize)> = (6..188).flat_map(|y| (20..236).map(move |x| (x, y))).chain((18..176).flat_map(|y| (7..250).map(move |x| (x, y)))).filter(|(x, y)| tiled[y * w + x] == 0).take(12).collect();
        assert_eq!((bad, empty), (0, 0), "holes {holes:?}");
    }
}
