//! Per-axis warp math.
//!
//! Magnification at normalized distance t from the spotlight (t = 1 at the farther screen edge):
//!     m(t) = 1 + (M - 1) * t^curve
//! A physical pixel at distance x shows the virtual (desktop) position  V(x) = Dmax * integral_0^(x/Dmax) dt / m(t).
//! So the virtual desktop is smaller than the panel, and the shrink happens toward the edges.

const N: usize = 1 << 14;

/// Edge magnifications offered: every 0.25x, 1.0x-2.5x wide and 1.0x-2.0x tall. The driver stops working with
/// much longer resolution lists (35 tested fine, 80 did not), so this ladder is deliberately small.
pub const LADDER_H: [f64; 7] = [1.0, 1.25, 1.5, 1.75, 2.0, 2.25, 2.5];
pub const LADDER_V: [f64; 5] = [1.0, 1.25, 1.5, 1.75, 2.0];

/// Desktop sizes the virtual display offers, so the edge magnification can change without reloading the driver
/// (straight-line curve, centered spotlight).
pub fn ladder(tv_w: u32, tv_h: u32) -> (Vec<u32>, Vec<u32>) {
    let ws: Vec<u32> = LADDER_H.iter().map(|&m| axis(tv_w, 50.0, m, 1.0, None).virt_len).collect();
    let hs: Vec<u32> = LADDER_V.iter().map(|&m| axis(tv_h, 50.0, m, 1.0, None).virt_len).collect();
    (ws, hs)
}

/// Desktop size for an edge-magnification setting: the nearest ladder step decides the size; the curve and the
/// 1x spot then only reshape the warp inside that size (so a steep curve never rounds the warp away).
pub fn ladder_size(tv_w: u32, tv_h: u32, mag_h: f64, mag_v: f64) -> (u32, u32) {
    let near = |list: &[f64], m: f64| *list.iter().min_by(|a, b| (*a - m).abs().total_cmp(&(*b - m).abs())).unwrap();
    let w = axis(tv_w, 50.0, near(&LADDER_H, mag_h), 1.0, None).virt_len;
    let h = axis(tv_h, 50.0, near(&LADDER_V, mag_v), 1.0, None).virt_len;
    (w, h)
}

/// Nearest value in a list.
pub fn snap(list: &[u32], v: u32) -> u32 {
    *list.iter().min_by_key(|&&x| (x as i64 - v as i64).abs()).unwrap_or(&v)
}

fn cumulative(m: f64, gamma: f64) -> Vec<f64> {
    let mut a = vec![0.0f64; N + 1];
    let h = 1.0 / N as f64;
    let f = |t: f64| 1.0 / (1.0 + (m - 1.0) * t.powf(gamma));
    for i in 1..=N {
        let t0 = (i - 1) as f64 * h;
        let t1 = i as f64 * h;
        a[i] = a[i - 1] + h * (f(t0) + 4.0 * f((t0 + t1) * 0.5) + f(t1)) / 6.0;
    }
    a
}

fn gn(tab: &[f64], t: f64) -> f64 {
    let n = (tab.len() - 1) as f64;
    let x = t.clamp(0.0, 1.0) * n;
    let i = x.floor() as usize;
    let j = (i + 1).min(tab.len() - 1);
    tab[i] + (tab[j] - tab[i]) * (x - i as f64)
}

pub struct Axis {
    /// For every physical pixel (center), the virtual coordinate to sample (pixel units, 0 = left/top edge).
    pub lut: Vec<f32>,
    /// Size of the virtual desktop along this axis.
    pub virt_len: u32,
    /// Effective edge magnification after fitting to virt_len.
    pub mag: f64,
    /// Physical pixel of the spotlight.
    pub center: f64,
}

/// Build the lookup table for one axis. If `target` is None the virtual length is the natural one for `mag`,
/// rounded to a multiple of 8; otherwise the magnification is solved so the axis maps exactly onto `target`.
pub fn axis(phys_len: u32, center_pct: f64, mag: f64, gamma: f64, target: Option<u32>) -> Axis {
    let w = phys_len as f64;
    let c = (w * center_pct / 100.0).round().clamp(1.0, w - 1.0);
    let dmax = c.max(w - c);
    let len_for = |m: f64| {
        let t = cumulative(m, gamma);
        dmax * (gn(&t, c / dmax) + gn(&t, (w - c) / dmax))
    };
    let target = target.unwrap_or_else(|| {
        let natural = len_for(mag.max(1.0));
        (((natural / 8.0).round() * 8.0) as u32).clamp(8, phys_len)
    });
    // len_for is decreasing in m; find m with len_for(m) == target.
    let m = if target as f64 >= w - 0.5 {
        1.0
    } else {
        let (mut lo, mut hi) = (1.0f64, 32.0f64);
        for _ in 0..48 {
            let mid = 0.5 * (lo + hi);
            if len_for(mid) > target as f64 { lo = mid } else { hi = mid }
        }
        0.5 * (lo + hi)
    };
    let tab = cumulative(m, gamma);
    let left = dmax * gn(&tab, c / dmax);
    let right = dmax * gn(&tab, (w - c) / dmax);
    // Keep the spotlight pixel-aligned so the center is an exact 1:1 copy (no resampling blur there).
    let vc = (left + (target as f64 - (left + right)) * 0.5).round();
    let mut lut = Vec::with_capacity(phys_len as usize);
    for i in 0..phys_len {
        let d = i as f64 + 0.5 - c;
        let v = vc + d.signum() * dmax * gn(&tab, d.abs() / dmax);
        lut.push(v.clamp(0.0, target as f64) as f32);
    }
    Axis { lut, virt_len: target, mag: m, center: c }
}

impl Axis {
    /// Local magnification (physical px per virtual px) at physical pixel i.
    pub fn mag_at(&self, i: usize) -> f64 {
        let i = i.clamp(0, self.lut.len() - 2);
        1.0 / ((self.lut[i + 1] - self.lut[i]) as f64).max(1e-6)
    }

    /// Magnification sampled at n evenly spaced points across the axis (for the control page's chart).
    pub fn profile(&self, n: usize) -> Vec<f64> {
        (0..n).map(|k| self.mag_at(k * (self.lut.len() - 1) / (n - 1).max(1))).collect()
    }
}
