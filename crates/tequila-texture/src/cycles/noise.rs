//! Cycles' Perlin noise and its fractals (`kernel/svm/noise.h`,
//! `fractal_noise.h`, `noisetex.h`), in one to four dimensions: the Noise
//! Texture node, value for value. The scalar (GPU) formulation is the one
//! ported; Cycles' SIMD processor kernels round differently in the last bit.
//!
//! A cell's corners are worked out in one loop with nothing in it to branch
//! on, which the compiler does several at a time: 17 ns a point in three
//! dimensions where a corner after another took 74, and the same number to
//! the bit (`docs/07` §2.6 item 33).

use super::hash::*;

#[inline]
fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + t * (b - a)
}

#[inline]
fn fade(t: f32) -> f32 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

/// `value`, negated where bit `bit` of `hash` is set: Cycles' `negate_if`,
/// by the sign alone.
#[inline]
fn negate_by(value: f32, hash: u32, bit: u32) -> f32 {
    f32::from_bits(value.to_bits() ^ ((hash >> bit & 1) << 31))
}

/// `a` where `chosen`, else `b`, with no branch.
#[inline]
fn pick(chosen: bool, a: f32, b: f32) -> f32 {
    let mask = (chosen as u32).wrapping_neg();
    f32::from_bits((a.to_bits() & mask) | (b.to_bits() & !mask))
}

/// `floorf`, its integer, and what is left.
#[inline]
pub(crate) fn floorfrac(x: f32) -> (f32, i32) {
    // Below 2^23 the whole part is an integer's, found without the C
    // library's floorf, a call on a processor promised no more than SSE2.
    // `+ 0.0`: what is left of -0.0 is +0.0.
    if x.abs() < 8_388_608.0 {
        let x = x + 0.0;
        let toward_zero = x as i32;
        let whole = toward_zero - (toward_zero as f32 > x) as i32;
        return (x - whole as f32, whole);
    }
    let f = x.floor();
    (x - f, f as i32)
}

#[inline]
fn grad1(hash: u32, x: f32) -> f32 {
    negate_by(1.0 + (hash & 7) as f32, hash, 3) * x
}

#[inline]
fn grad2(hash: u32, x: f32, y: f32) -> f32 {
    let near = hash & 4 == 0;
    negate_by(pick(near, x, y), hash, 0) + negate_by(2.0 * pick(near, y, x), hash, 1)
}

#[inline]
fn grad3(hash: u32, x: f32, y: f32, z: f32) -> f32 {
    let u = pick(hash & 8 == 0, x, y);
    // 12 and 14 of the sixteen.
    let vt = pick(hash & 13 == 12, x, z);
    let v = pick(hash & 12 == 0, y, vt);
    negate_by(u, hash, 0) + negate_by(v, hash, 1)
}

#[inline]
fn grad4(hash: u32, x: f32, y: f32, z: f32, w: f32) -> f32 {
    let u = pick(hash & 24 != 24, x, y);
    let v = pick(hash & 16 == 0, y, z);
    let s = pick(hash & 24 == 0, z, w);
    negate_by(u, hash, 0) + negate_by(v, hash, 1) + negate_by(s, hash, 2)
}

#[inline]
fn bi_mix(v0: f32, v1: f32, v2: f32, v3: f32, x: f32, y: f32) -> f32 {
    let x1 = 1.0 - x;
    (1.0 - y) * (v0 * x1 + v1 * x) + y * (v2 * x1 + v3 * x)
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn tri_mix(v: [f32; 8], x: f32, y: f32, z: f32) -> f32 {
    let (x1, y1, z1) = (1.0 - x, 1.0 - y, 1.0 - z);
    z1 * (y1 * (v[0] * x1 + v[1] * x) + y * (v[2] * x1 + v[3] * x))
        + z * (y1 * (v[4] * x1 + v[5] * x) + y * (v[6] * x1 + v[7] * x))
}

pub fn perlin_1d(x: f32) -> f32 {
    let (fx, xi) = floorfrac(x);
    let u = fade(fx);
    mix(grad1(hash_uint(xi as u32), fx), grad1(hash_uint(xi.wrapping_add(1) as u32), fx - 1.0), u)
}

pub fn perlin_2d(x: f32, y: f32) -> f32 {
    let (fx, xi) = floorfrac(x);
    let (fy, yi) = floorfrac(y);
    let mut corners = [0.0f32; 4];
    for (i, corner) in (0u32..).zip(&mut corners) {
        let (dx, dy) = (i & 1, i >> 1);
        *corner = grad2(hash_uint2((xi as u32).wrapping_add(dx), (yi as u32).wrapping_add(dy)), fx - dx as f32, fy - dy as f32);
    }
    bi_mix(corners[0], corners[1], corners[2], corners[3], fade(fx), fade(fy))
}

pub fn perlin_3d(x: f32, y: f32, z: f32) -> f32 {
    let (fx, xi) = floorfrac(x);
    let (fy, yi) = floorfrac(y);
    let (fz, zi) = floorfrac(z);
    let mut corners = [0.0f32; 8];
    for (i, corner) in (0u32..).zip(&mut corners) {
        let (dx, dy, dz) = (i & 1, i >> 1 & 1, i >> 2);
        *corner = grad3(
            hash_uint3((xi as u32).wrapping_add(dx), (yi as u32).wrapping_add(dy), (zi as u32).wrapping_add(dz)),
            fx - dx as f32,
            fy - dy as f32,
            fz - dz as f32,
        );
    }
    tri_mix(corners, fade(fx), fade(fy), fade(fz))
}

pub fn perlin_4d(x: f32, y: f32, z: f32, w: f32) -> f32 {
    let (fx, xi) = floorfrac(x);
    let (fy, yi) = floorfrac(y);
    let (fz, zi) = floorfrac(z);
    let (fw, wi) = floorfrac(w);
    let mut corners = [[0.0f32; 8]; 2];
    for (dw, corners) in (0u32..).zip(&mut corners) {
        for (i, corner) in (0u32..).zip(corners) {
            let (dx, dy, dz) = (i & 1, i >> 1 & 1, i >> 2);
            *corner = grad4(
                hash_uint4((xi as u32).wrapping_add(dx), (yi as u32).wrapping_add(dy), (zi as u32).wrapping_add(dz), (wi as u32).wrapping_add(dw)),
                fx - dx as f32,
                fy - dy as f32,
                fz - dz as f32,
                fw - dw as f32,
            );
        }
    }
    let (u, v, t) = (fade(fx), fade(fy), fade(fz));
    mix(tri_mix(corners[0], u, v, t), tri_mix(corners[1], u, v, t), fade(fw))
}

/// Repeat every 100000 on each axis, half a cell over from a million out,
/// as Cycles keeps far coordinates precise.
#[inline]
fn wrap(p: f32) -> f32 {
    // Nearer than one repeat, the remainder is `p` itself: the same number
    // without the library call, which was a sixteenth of a textured render
    // (`docs/07` R1). `+ 0.0` as below, so -0.0 comes out as +0.0 as it did.
    if p.abs() < 100_000.0 {
        return p + 0.0;
    }
    let correction = if p.abs() >= 1_000_000.0 { 0.5 } else { 0.0 };
    p % 100_000.0 + correction
}

/// Signed noise in about [-1, 1], with the per-dimension scales the OSL
/// developers measured.
pub fn snoise_1d(p: f32) -> f32 {
    0.2500 * perlin_1d(wrap(p))
}

pub fn snoise_2d(p: [f32; 2]) -> f32 {
    0.6616 * perlin_2d(wrap(p[0]), wrap(p[1]))
}

pub fn snoise_3d(p: [f32; 3]) -> f32 {
    0.9820 * perlin_3d(wrap(p[0]), wrap(p[1]), wrap(p[2]))
}

pub fn snoise_4d(p: [f32; 4]) -> f32 {
    0.8344 * perlin_4d(wrap(p[0]), wrap(p[1]), wrap(p[2]), wrap(p[3]))
}

/// A point noise is read at, in one to four dimensions.
pub trait NoisePoint: Copy {
    fn snoise(self) -> f32;
    fn scale(self, s: f32) -> Self;
    fn add(self, other: Self) -> Self;
    /// Cycles' seed offset (`random_floatN_offset`): each component in
    /// [100, 200].
    fn seed_offset(seed: f32) -> Self;
    /// Each component moved by its own signed noise times `amount`, from
    /// offsets 0, 1, 2... - the Noise Texture's distortion.
    fn distort(self, amount: f32) -> Self;
    /// The two offsets the colour output's green and blue read at.
    const COLOR_SEEDS: [f32; 2];
}

#[inline]
fn offset1(seed: f32) -> f32 {
    100.0 + hash_float_to_float(seed) * 100.0
}

#[inline]
fn offset_n(seed: f32, i: f32) -> f32 {
    100.0 + hash_float2_to_float([seed, i]) * 100.0
}

impl NoisePoint for f32 {
    fn snoise(self) -> f32 {
        snoise_1d(self)
    }
    fn scale(self, s: f32) -> Self {
        s * self
    }
    fn add(self, o: Self) -> Self {
        self + o
    }
    fn seed_offset(seed: f32) -> Self {
        offset1(seed)
    }
    fn distort(self, amount: f32) -> Self {
        self + snoise_1d(self + offset1(0.0)) * amount
    }
    const COLOR_SEEDS: [f32; 2] = [1.0, 2.0];
}

impl NoisePoint for [f32; 2] {
    fn snoise(self) -> f32 {
        snoise_2d(self)
    }
    fn scale(self, s: f32) -> Self {
        [s * self[0], s * self[1]]
    }
    fn add(self, o: Self) -> Self {
        [self[0] + o[0], self[1] + o[1]]
    }
    fn seed_offset(seed: f32) -> Self {
        [offset_n(seed, 0.0), offset_n(seed, 1.0)]
    }
    fn distort(self, amount: f32) -> Self {
        let d = [
            snoise_2d(self.add(Self::seed_offset(0.0))) * amount,
            snoise_2d(self.add(Self::seed_offset(1.0))) * amount,
        ];
        self.add(d)
    }
    const COLOR_SEEDS: [f32; 2] = [2.0, 3.0];
}

impl NoisePoint for [f32; 3] {
    fn snoise(self) -> f32 {
        snoise_3d(self)
    }
    fn scale(self, s: f32) -> Self {
        [s * self[0], s * self[1], s * self[2]]
    }
    fn add(self, o: Self) -> Self {
        [self[0] + o[0], self[1] + o[1], self[2] + o[2]]
    }
    fn seed_offset(seed: f32) -> Self {
        [offset_n(seed, 0.0), offset_n(seed, 1.0), offset_n(seed, 2.0)]
    }
    fn distort(self, amount: f32) -> Self {
        let d = [
            snoise_3d(self.add(Self::seed_offset(0.0))) * amount,
            snoise_3d(self.add(Self::seed_offset(1.0))) * amount,
            snoise_3d(self.add(Self::seed_offset(2.0))) * amount,
        ];
        self.add(d)
    }
    const COLOR_SEEDS: [f32; 2] = [3.0, 4.0];
}

impl NoisePoint for [f32; 4] {
    fn snoise(self) -> f32 {
        snoise_4d(self)
    }
    fn scale(self, s: f32) -> Self {
        [s * self[0], s * self[1], s * self[2], s * self[3]]
    }
    fn add(self, o: Self) -> Self {
        [self[0] + o[0], self[1] + o[1], self[2] + o[2], self[3] + o[3]]
    }
    fn seed_offset(seed: f32) -> Self {
        [offset_n(seed, 0.0), offset_n(seed, 1.0), offset_n(seed, 2.0), offset_n(seed, 3.0)]
    }
    fn distort(self, amount: f32) -> Self {
        let d = [
            snoise_4d(self.add(Self::seed_offset(0.0))) * amount,
            snoise_4d(self.add(Self::seed_offset(1.0))) * amount,
            snoise_4d(self.add(Self::seed_offset(2.0))) * amount,
            snoise_4d(self.add(Self::seed_offset(3.0))) * amount,
        ];
        self.add(d)
    }
    const COLOR_SEEDS: [f32; 2] = [4.0, 5.0];
}

/// How the octaves of a Noise Texture combine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FractalKind {
    Multifractal,
    #[default]
    Fbm,
    HybridMultifractal,
    RidgedMultifractal,
    HeteroTerrain,
}

impl FractalKind {
    pub const ALL: [FractalKind; 5] = [
        FractalKind::Fbm,
        FractalKind::Multifractal,
        FractalKind::HybridMultifractal,
        FractalKind::RidgedMultifractal,
        FractalKind::HeteroTerrain,
    ];

    /// Cycles' name for it (the noise node's `type`).
    pub fn cycles(self) -> &'static str {
        match self {
            FractalKind::Multifractal => "multifractal",
            FractalKind::Fbm => "fBM",
            FractalKind::HybridMultifractal => "hybrid_multifractal",
            FractalKind::RidgedMultifractal => "ridged_multifractal",
            FractalKind::HeteroTerrain => "hetero_terrain",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            FractalKind::Multifractal => "Multifractal",
            FractalKind::Fbm => "fBM",
            FractalKind::HybridMultifractal => "Hybrid multifractal",
            FractalKind::RidgedMultifractal => "Ridged multifractal",
            FractalKind::HeteroTerrain => "Hetero terrain",
        }
    }
}

#[inline]
fn whole(detail: f32) -> i32 {
    detail as i32
}

pub fn fbm<P: NoisePoint>(p: P, detail: f32, roughness: f32, lacunarity: f32, normalize: bool) -> f32 {
    let (mut fscale, mut amp, mut maxamp, mut sum) = (1.0f32, 1.0f32, 0.0f32, 0.0f32);
    for _ in 0..=whole(detail) {
        let t = p.scale(fscale).snoise();
        sum += t * amp;
        maxamp += amp;
        amp *= roughness;
        fscale *= lacunarity;
    }
    let rmd = detail - detail.floor();
    if rmd != 0.0 {
        let t = p.scale(fscale).snoise();
        let sum2 = sum + t * amp;
        return if normalize {
            mix(0.5 * sum / maxamp + 0.5, 0.5 * sum2 / (maxamp + amp) + 0.5, rmd)
        } else {
            mix(sum, sum2, rmd)
        };
    }
    if normalize { 0.5 * sum / maxamp + 0.5 } else { sum }
}

pub fn multi_fractal<P: NoisePoint>(mut p: P, detail: f32, roughness: f32, lacunarity: f32) -> f32 {
    let (mut value, mut pwr) = (1.0f32, 1.0f32);
    for _ in 0..=whole(detail) {
        value *= pwr * p.snoise() + 1.0;
        pwr *= roughness;
        p = p.scale(lacunarity);
    }
    let rmd = detail - detail.floor();
    if rmd != 0.0 {
        value *= rmd * pwr * p.snoise() + 1.0;
    }
    value
}

pub fn hetero_terrain<P: NoisePoint>(mut p: P, detail: f32, roughness: f32, lacunarity: f32, offset: f32) -> f32 {
    let mut pwr = roughness;
    let mut value = offset + p.snoise();
    p = p.scale(lacunarity);
    for _ in 1..=whole(detail) {
        let increment = (p.snoise() + offset) * pwr * value;
        value += increment;
        pwr *= roughness;
        p = p.scale(lacunarity);
    }
    let rmd = detail - detail.floor();
    if rmd != 0.0 {
        let increment = (p.snoise() + offset) * pwr * value;
        value += rmd * increment;
    }
    value
}

pub fn hybrid_multi_fractal<P: NoisePoint>(mut p: P, detail: f32, roughness: f32, lacunarity: f32, offset: f32, gain: f32) -> f32 {
    let (mut pwr, mut value, mut weight) = (1.0f32, 0.0f32, 1.0f32);
    let mut i = 0;
    while weight > 0.001 && i <= whole(detail) {
        weight = weight.min(1.0);
        let signal = (p.snoise() + offset) * pwr;
        pwr *= roughness;
        value += weight * signal;
        weight *= gain * signal;
        p = p.scale(lacunarity);
        i += 1;
    }
    let rmd = detail - detail.floor();
    if rmd != 0.0 && weight > 0.001 {
        weight = weight.min(1.0);
        let signal = (p.snoise() + offset) * pwr;
        value += rmd * weight * signal;
    }
    value
}

pub fn ridged_multi_fractal<P: NoisePoint>(mut p: P, detail: f32, roughness: f32, lacunarity: f32, offset: f32, gain: f32) -> f32 {
    let mut pwr = roughness;
    let mut signal = offset - p.snoise().abs();
    signal *= signal;
    let mut value = signal;
    for _ in 1..=whole(detail) {
        p = p.scale(lacunarity);
        let weight = (signal * gain).clamp(0.0, 1.0);
        signal = offset - p.snoise().abs();
        signal *= signal;
        signal *= weight;
        value += signal * pwr;
        pwr *= roughness;
    }
    value
}

/// The Noise Texture node's settings, as Cycles clamps them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NoiseSettings {
    pub kind: FractalKind,
    pub detail: f32,
    pub roughness: f32,
    pub lacunarity: f32,
    pub offset: f32,
    pub gain: f32,
    pub distortion: f32,
    pub normalize: bool,
}

impl Default for NoiseSettings {
    /// Blender's defaults for a new Noise Texture.
    fn default() -> Self {
        NoiseSettings { kind: FractalKind::Fbm, detail: 2.0, roughness: 0.5, lacunarity: 2.0, offset: 0.0, gain: 1.0, distortion: 0.0, normalize: true }
    }
}

impl NoiseSettings {
    fn select<P: NoisePoint>(&self, p: P) -> f32 {
        let (d, r, l) = (self.detail.clamp(0.0, 15.0), self.roughness.max(0.0), self.lacunarity);
        match self.kind {
            FractalKind::Multifractal => multi_fractal(p, d, r, l),
            FractalKind::Fbm => fbm(p, d, r, l, self.normalize),
            FractalKind::HybridMultifractal => hybrid_multi_fractal(p, d, r, l, self.offset, self.gain),
            FractalKind::RidgedMultifractal => ridged_multi_fractal(p, d, r, l, self.offset, self.gain),
            FractalKind::HeteroTerrain => hetero_terrain(p, d, r, l, self.offset),
        }
    }

    /// The node's Fac and Color at `p`, already multiplied by its Scale.
    pub fn texture<P: NoisePoint>(&self, p: P) -> (f32, [f32; 3]) {
        let p = if self.distortion != 0.0 { p.distort(self.distortion) } else { p };
        let value = self.select(p);
        let [g, b] = P::COLOR_SEEDS;
        (value, [value, self.select(p.add(P::seed_offset(g))), self.select(p.add(P::seed_offset(b)))])
    }

    /// Just the Fac, which is all most uses read.
    pub fn value<P: NoisePoint>(&self, p: P) -> f32 {
        let p = if self.distortion != 0.0 { p.distort(self.distortion) } else { p };
        self.select(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Perlin noise is zero at every lattice point, in every dimension.
    #[test]
    fn noise_vanishes_on_the_lattice() {
        for i in -3..3 {
            let x = i as f32;
            assert!(perlin_1d(x).abs() < 1e-6);
            assert!(perlin_2d(x, 2.0).abs() < 1e-6);
            assert!(perlin_3d(x, 2.0, -1.0).abs() < 1e-6);
            assert!(perlin_4d(x, 2.0, -1.0, 5.0).abs() < 1e-6);
        }
    }

    /// Cycles' own way, a corner at a time and with its branches
    /// (`kernel/svm/noise.h`): what the loops above are to equal.
    mod as_cycles_has_it {
        use super::super::super::hash::*;
        use super::super::{bi_mix, fade, mix, tri_mix};

        fn floorfrac(x: f32) -> (f32, i32) {
            (x - x.floor(), x.floor() as i32)
        }

        fn negate_if(value: f32, condition: u32) -> f32 {
            if condition != 0 { -value } else { value }
        }

        fn grad1(hash: u32, x: f32) -> f32 {
            let h = hash & 15;
            negate_if(1.0 + (h & 7) as f32, h & 8) * x
        }

        fn grad2(hash: u32, x: f32, y: f32) -> f32 {
            let h = hash & 7;
            let u = if h < 4 { x } else { y };
            let v = 2.0 * if h < 4 { y } else { x };
            negate_if(u, h & 1) + negate_if(v, h & 2)
        }

        fn grad3(hash: u32, x: f32, y: f32, z: f32) -> f32 {
            let h = hash & 15;
            let u = if h < 8 { x } else { y };
            let vt = if h == 12 || h == 14 { x } else { z };
            let v = if h < 4 { y } else { vt };
            negate_if(u, h & 1) + negate_if(v, h & 2)
        }

        fn grad4(hash: u32, x: f32, y: f32, z: f32, w: f32) -> f32 {
            let h = hash & 31;
            let u = if h < 24 { x } else { y };
            let v = if h < 16 { y } else { z };
            let s = if h < 8 { z } else { w };
            negate_if(u, h & 1) + negate_if(v, h & 2) + negate_if(s, h & 4)
        }

        pub fn perlin([x, y, z, w]: [f32; 4], dims: usize) -> f32 {
            let ((fx, xi), (fy, yi), (fz, zi), (fw, wi)) = (floorfrac(x), floorfrac(y), floorfrac(z), floorfrac(w));
            let (u, v, t) = (fade(fx), fade(fy), fade(fz));
            let at = |i: i32, d: i32| i.wrapping_add(d) as u32;
            let g = |dx: i32, dy: i32, dz: i32, dw: i32| {
                let (px, py, pz, pw) = (fx - dx as f32, fy - dy as f32, fz - dz as f32, fw - dw as f32);
                match dims {
                    1 => grad1(hash_uint(at(xi, dx)), px),
                    2 => grad2(hash_uint2(at(xi, dx), at(yi, dy)), px, py),
                    3 => grad3(hash_uint3(at(xi, dx), at(yi, dy), at(zi, dz)), px, py, pz),
                    _ => grad4(hash_uint4(at(xi, dx), at(yi, dy), at(zi, dz), at(wi, dw)), px, py, pz, pw),
                }
            };
            let cell = |dw| {
                let corners = [g(0, 0, 0, dw), g(1, 0, 0, dw), g(0, 1, 0, dw), g(1, 1, 0, dw), g(0, 0, 1, dw), g(1, 0, 1, dw), g(0, 1, 1, dw), g(1, 1, 1, dw)];
                tri_mix(corners, u, v, t)
            };
            match dims {
                1 => mix(g(0, 0, 0, 0), g(1, 0, 0, 0), u),
                2 => bi_mix(g(0, 0, 0, 0), g(1, 0, 0, 0), g(0, 1, 0, 0), g(1, 1, 0, 0), u, v),
                3 => cell(0),
                _ => mix(cell(0), cell(1), fade(fw)),
            }
        }
    }

    /// Worked out several corners at a time, the noise is Cycles' to the
    /// bit: near and far, on the lattice, a hair either side of it and at
    /// -0.0.
    #[test]
    fn the_corners_together_are_the_corners_one_by_one() {
        let mut state = 0x9e37_79b9u32;
        let mut random = || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state
        };
        let odd = [0.0f32, -0.0, 1.0, -1.0, 1e-10, -1e-10, 0.99999994, -0.99999994, 8_388_607.5, -8_388_607.5, 8_388_608.0, -8_388_609.0, 3e9, -3e9];
        for k in 0..200_000usize {
            let reach = [0.01f32, 1.0, 50.0, 90_000.0, 1e7][k % 5];
            let p = [(); 4].map(|_| {
                let r = random();
                if r % 16 == 0 { odd[(r >> 8) as usize % odd.len()] } else { (random() as f32 / u32::MAX as f32 - 0.5) * reach }
            });
            let [x, y, z, w] = p;
            for (dims, here) in [(1, perlin_1d(x)), (2, perlin_2d(x, y)), (3, perlin_3d(x, y, z)), (4, perlin_4d(x, y, z, w))] {
                let there = as_cycles_has_it::perlin(p, dims);
                assert_eq!(here.to_bits(), there.to_bits(), "{dims} dimensions at {p:?}: {here} and {there}");
            }
        }
    }

    /// Normalized fBM sits around a half, within [0, 1].
    #[test]
    fn normalized_fbm_is_a_unit_value() {
        let s = NoiseSettings::default();
        let mut sum = 0.0;
        for i in 0..2000 {
            let p = [i as f32 * 0.137, i as f32 * 0.071, i as f32 * 0.029];
            let v = s.value(p);
            assert!((-0.01..=1.01).contains(&v), "{v}");
            sum += v;
        }
        assert!((sum / 2000.0 - 0.5).abs() < 0.05);
    }
}
