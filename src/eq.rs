//! A 10-band equalizer, run where the sound card pulls samples (so a change is heard
//! within ~25 ms). Each band is one peaking biquad per channel; flat bands are skipped
//! and a flat EQ isn't run at all. Cost when on: ~40 multiply-adds per stereo frame,
//! well under 0.1% of one core.
//!
//! Headroom: the level comes down by half the biggest boost (not all of it: taking
//! the whole boost off everything made "Bass boost" sound like "quieter"), and a peak
//! limiter after the bands catches what would still clip.

/// Band centres in Hz (ISO octaves).
pub const BANDS: [f32; 10] = [31.0, 62.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0];
/// Slider range, dB.
pub const MAX_DB: f32 = 12.0;

/// Named settings (dB per band).
pub const PRESETS: [(&str, [f32; 10]); 9] = [
    ("Flat", [0.0; 10]),
    ("Bass boost", [6.0, 5.0, 4.0, 2.0, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0]),
    ("Bass reducer", [-6.0, -5.0, -4.0, -2.0, -0.5, 0.0, 0.0, 0.0, 0.0, 0.0]),
    ("Treble boost", [0.0, 0.0, 0.0, 0.0, 0.0, 0.5, 2.0, 3.5, 5.0, 6.0]),
    ("Vocal", [-2.0, -2.0, -1.0, 0.5, 2.5, 3.5, 3.0, 1.5, 0.0, -1.0]),
    ("Loudness", [5.0, 4.0, 2.0, 0.0, -1.0, 0.0, 0.0, 1.0, 3.0, 4.0]),
    ("Electronic", [4.5, 4.0, 1.5, 0.0, -2.0, 1.5, 1.0, 1.5, 4.0, 5.0]),
    ("Rock", [4.5, 3.5, 2.5, 1.0, -0.5, -1.0, 0.5, 2.5, 3.5, 4.5]),
    ("Headphones", [3.0, 2.0, 0.5, -1.0, -0.5, 0.5, 1.5, 3.0, 2.0, 1.0]),
];

/// Which preset these gains are, if any.
pub fn preset_name(g: &[f32; 10]) -> Option<&'static str> {
    PRESETS.iter().find(|(_, p)| p.iter().zip(g).all(|(a, b)| (a - b).abs() < 0.05)).map(|(n, _)| *n)
}

#[derive(Clone, Copy)]
struct Coef {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
}

/// RBJ cookbook peaking filter.
fn peaking(rate: f32, f: f32, db: f32, q: f32) -> Coef {
    let a = 10f32.powf(db / 40.0);
    let w = 2.0 * std::f32::consts::PI * (f / rate);
    let (sn, cs) = w.sin_cos();
    let alpha = sn / (2.0 * q);
    let a0 = 1.0 + alpha / a;
    Coef {
        b0: (1.0 + alpha * a) / a0,
        b1: (-2.0 * cs) / a0,
        b2: (1.0 - alpha * a) / a0,
        a1: (-2.0 * cs) / a0,
        a2: (1.0 - alpha / a) / a0,
    }
}

pub struct Eq {
    /// active bands: coefficients + (z1, z2) per channel
    bands: Vec<(Coef, [[f32; 2]; 2])>,
    /// lowers the level by half the biggest boost
    pre: f32,
    /// the limiter's gain now (1 = not limiting)
    lim: f32,
    /// how fast the limiter lets go, per frame
    release: f32,
}

/// The limiter holds peaks under this (just below full scale).
const CEILING: f32 = 0.97;

impl Eq {
    /// None when every band is flat (nothing to run).
    pub fn new(rate: u32, gains: &[f32; 10]) -> Option<Eq> {
        let bands: Vec<_> = BANDS
            .iter()
            .zip(gains)
            .filter(|(f, g)| g.abs() >= 0.05 && **f < rate as f32 * 0.45)
            .map(|(f, g)| (peaking(rate as f32, *f, g.clamp(-MAX_DB, MAX_DB), 1.1), [[0.0; 2]; 2]))
            .collect();
        if bands.is_empty() {
            return None;
        }
        let boost = gains.iter().fold(0f32, |m, g| m.max(*g)).min(MAX_DB);
        // lets go over ~150 ms: no pumping on single peaks
        let release = 1.0 - (-1.0 / (0.15 * rate as f32)).exp();
        Some(Eq { bands, pre: 10f32.powf(-boost / 2.0 / 20.0), lim: 1.0, release })
    }

    /// Filter interleaved stereo samples in place.
    pub fn process(&mut self, buf: &mut [f32]) {
        for fr in buf.as_chunks_mut::<2>().0 {
            for (ch, x) in fr.iter_mut().enumerate() {
                let mut v = *x * self.pre;
                for (c, z) in self.bands.iter_mut() {
                    let z = &mut z[ch];
                    // transposed direct form II
                    let y = c.b0 * v + z[0];
                    z[0] = c.b1 * v - c.a1 * y + z[1];
                    z[1] = c.b2 * v - c.a2 * y;
                    v = y;
                }
                *x = v;
            }
            // limiter, both channels together (the stereo image stays put): clamps at once
            // on a peak, then eases back
            let peak = fr[0].abs().max(fr[1].abs());
            self.lim += (1.0 - self.lim) * self.release;
            if peak * self.lim > CEILING {
                self.lim = CEILING / peak;
            }
            fr[0] *= self.lim;
            fr[1] *= self.lim;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Peak out/in of a sine at `f` Hz of amplitude `amp` after the EQ (once settled).
    fn gain_at(eq: &mut Eq, f: f32, amp: f32) -> f32 {
        let n = 44_100 / 2;
        let mut buf: Vec<f32> = (0..n).flat_map(|i| {
            let s = (2.0 * std::f32::consts::PI * f * i as f32 / 44_100.0).sin() * amp;
            [s, s]
        }).collect();
        eq.process(&mut buf);
        buf[buf.len() / 2..].iter().fold(0f32, |m, x| m.max(x.abs())) / amp
    }

    fn db(x: f32) -> f32 {
        20.0 * x.log10()
    }

    #[test]
    fn flat_is_off_and_a_band_boosts_its_own_frequency() {
        assert!(Eq::new(44_100, &[0.0; 10]).is_none());
        let mut g = [0.0; 10];
        g[5] = 6.0; // +6 dB at 1 kHz
        // half the boost comes off everything: 1 kHz ends up +3 dB, the rest -3 dB
        let at_1k = db(gain_at(&mut Eq::new(44_100, &g).unwrap(), 1000.0, 0.3));
        let at_60 = db(gain_at(&mut Eq::new(44_100, &g).unwrap(), 60.0, 0.3));
        assert!((at_1k - 3.0).abs() < 0.3, "1 kHz {at_1k}");
        assert!((at_60 + 3.0).abs() < 0.3, "60 Hz {at_60}");
    }

    #[test]
    fn bass_boost_makes_bass_louder() {
        let bass = PRESETS[1].1;
        let low = db(gain_at(&mut Eq::new(44_100, &bass).unwrap(), 50.0, 0.2));
        let mid = db(gain_at(&mut Eq::new(44_100, &bass).unwrap(), 2000.0, 0.2));
        assert!(low > 3.0, "bass {low} dB");
        assert!(low - mid > 6.0, "bass over mids {} dB", low - mid);
    }

    #[test]
    fn never_clips() {
        let mut g = [0.0; 10];
        g[1] = MAX_DB; // +12 dB at 62 Hz on a full-scale 62 Hz sine
        let mut eq = Eq::new(44_100, &g).unwrap();
        let mut buf: Vec<f32> = (0..44_100).flat_map(|i| {
            let s = (2.0 * std::f32::consts::PI * 62.0 * i as f32 / 44_100.0).sin();
            [s, s]
        }).collect();
        eq.process(&mut buf);
        let peak = buf.iter().fold(0f32, |m, x| m.max(x.abs()));
        assert!(peak <= CEILING + 1e-4, "peak {peak}");
    }

    #[test]
    fn presets_are_named() {
        assert_eq!(preset_name(&PRESETS[1].1), Some("Bass boost"));
        assert_eq!(preset_name(&[1.0; 10]), None);
    }
}
