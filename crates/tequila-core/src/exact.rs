//! Single-precision functions that round correctly, the same on every
//! system.
//!
//! Rust's `f32::atan2`, `powf`, `exp`, `ln`, `sin` and `cos` are the
//! system's maths library's. Windows' and Linux's round them correctly all
//! but a few times in a million; Apple's do not: about one power in two
//! hundred, and the arctangent of a point just short of the half turn, come
//! out an ulp from the nearest float (measured on an M3 Max, `docs/07`
//! §2.6). The graphics card's kernel works these out itself, correctly
//! rounded, so on a Mac the processor and the card parted where a picture
//! amplifies an ulp: a texture's cylindrical seam, and a walk under a
//! surface, which turns on `v - (v + 1) e^x` for a diffusion length `v` in
//! the hundreds.
//!
//! Each function here works in double precision and rounds once, which is
//! the correctly rounded float whenever the double is within half a float
//! ulp less one double ulp of the true value - every time but about one in
//! a few hundred million. The processor calls these where the card's kernel
//! has the same function correctly rounded (`tequila-render-gpu`'s
//! `textures.wgsl` and `media.wgsl`), so the two agree on every system.

/// `y.atan2(x)`, correctly rounded.
#[inline]
pub fn atan2(y: f32, x: f32) -> f32 {
    (y as f64).atan2(x as f64) as f32
}

/// `x.powf(y)`, correctly rounded.
#[inline]
pub fn powf(x: f32, y: f32) -> f32 {
    (x as f64).powf(y as f64) as f32
}

/// `x.exp()`, correctly rounded.
#[inline]
pub fn exp(x: f32) -> f32 {
    (x as f64).exp() as f32
}

/// `x.ln()`, correctly rounded.
#[inline]
pub fn ln(x: f32) -> f32 {
    (x as f64).ln() as f32
}

/// `x.sin_cos()`, each correctly rounded.
#[inline]
pub fn sin_cos(x: f32) -> (f32, f32) {
    let (s, c) = (x as f64).sin_cos();
    (s as f32, c as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Against exact arithmetic where it is easy: a float's square has at
    /// most 48 significant bits, so the double holds it exactly and rounding
    /// that once is the correctly rounded square.
    #[test]
    fn squares_are_correctly_rounded() {
        // 0.6289499^2 is one where Apple's powf is an ulp out.
        let mut rng = crate::rng::Pcg32::new(3, 5);
        let mut xs: Vec<f32> = (0..100_000).map(|_| rng.next_f32()).collect();
        xs.extend([0.6289499f32, 0.5805074, 0.5872629]);
        for x in xs {
            let want = ((x as f64) * (x as f64)) as f32;
            assert_eq!(powf(x, 2.0).to_bits(), want.to_bits(), "{x}^2");
        }
    }

    /// The special cases are the f32 functions'.
    #[test]
    fn edges_are_the_floats_own() {
        assert_eq!(exp(100.0), f32::INFINITY);
        assert_eq!(exp(-200.0), 0.0);
        assert_eq!(ln(0.0), f32::NEG_INFINITY);
        assert!(ln(-1.0).is_nan());
        assert_eq!(powf(0.0, 2.0), 0.0);
        assert_eq!(powf(2.0, 0.0), 1.0);
        assert_eq!(atan2(0.0, -1.0), std::f32::consts::PI);
        assert_eq!(atan2(-0.0, -1.0), -std::f32::consts::PI);
        assert_eq!(atan2(0.0, 0.0), 0.0);
        assert_eq!(sin_cos(0.0), (0.0, 1.0));
    }
}
