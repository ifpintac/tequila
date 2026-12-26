//! A kernel's first picture on a card Tequila has not been tried on
//! (`docs/07` R5.3): a small one, drawn on the processor too before any of
//! the card's is shown. Both take the same samples in the same order (D7),
//! so where the card's driver built the kernel rightly the two are one
//! picture but for rounding, and where it did not they are nothing alike:
//! Intel's built the whole kernel for its UHD Graphics so that it wrote over
//! the card's memory, and no error said so.
//!
//! Once for each kernel, card and driver: what came of it is kept beside
//! what the driver built ([`KernelCache`]).

use tequila_render_core::framebuffer::Framebuffer;

use crate::device::{GpuDevice, Rays};
use crate::transport::{FrameSettings, GpuRenderer};
use crate::variants::{KernelCache, KernelFeatures};

/// The small picture.
pub const WIDTH: usize = 64;
pub const HEIGHT: usize = 36;
pub const SAMPLES: u32 = 32;

/// The most of its pixels that may be apart ([`apart`]), and how much
/// brighter or darker the whole may be ([`brighter`]). A right kernel's
/// paths part from the processor's by rounding alone: over the parity set's
/// 55 scenes none of its pixels were apart on an RTX 4070 walking a tree, and
/// its light within 0.001%. Intel's UHD Graphics drew `floor_lamps` with 19%
/// apart and three times too bright (3.9% at 2 samples a pixel, which was
/// too few to tell), and two more lit floors with 6 and 2% apart; the rest
/// 0.13% at the most. (`tests/check.rs`.)
pub const MOST_APART: f64 = 0.005;
pub const MOST_BRIGHTER: f64 = 0.005;

/// How many times a kernel may be tried that never came back, the card lost
/// or the program gone with it: the second may have been closed by hand.
pub const TRIES: u32 = 2;

/// What is known of a kernel on a card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Known {
    /// Tried so many times, and it never came back.
    Untold(u32),
    /// Its picture is the processor's.
    Right,
    /// It is not.
    Wrong,
}

/// Whether Tequila's pictures have been compared with the processor's on
/// `gpu`'s kind of card, the whole parity set: NVIDIA's with ray tracing in
/// hardware, and Apple's own. Another's, or one that walks a tree
/// (`TEQUILA_CARD_RAYS=tree` with it), is checked as it goes.
pub fn tried(gpu: &GpuDevice) -> bool {
    const NVIDIA: u32 = 0x10DE;
    let apples = gpu.info.backend == wgpu::Backend::Metal && gpu.info.name.trim().starts_with("Apple");
    gpu.rays == Rays::Queries && (gpu.info.vendor == NVIDIA || apples)
}

/// The kernel a frame of `settings` renders with, where it is one to check:
/// none on a card of a kind already tried, nor once it was found right.
fn unchecked(renderer: &GpuRenderer, cache: &KernelCache, settings: &FrameSettings) -> Option<KernelFeatures> {
    if tried(&renderer.gpu) {
        return None;
    }
    let kernel = renderer.kernel_now() | renderer.frame_features(settings, WIDTH, HEIGHT);
    (!renderer.gpu.kept.found_right(kernel)).then_some(kernel).filter(|&kernel| {
        let right = cache.known(kernel) == Known::Right;
        if right {
            renderer.gpu.kept.keep_right(kernel);
        }
        !right
    })
}

/// Whether [`agrees`] would draw anything: cheap enough for every frame.
pub fn wanted(renderer: &GpuRenderer, cache: &KernelCache, settings: &FrameSettings) -> bool {
    unchecked(renderer, cache, settings).is_some()
}

/// Whether the kernel a frame of `settings` renders with draws the
/// processor's picture, or why the processor is to draw instead. `draw`
/// draws a frame of the same scene, camera, configuration and seed on the
/// processor, so many samples a pixel.
///
/// The card may be lost on the way, which panics as any render's does; the
/// next time knows it was tried.
pub fn agrees(renderer: &GpuRenderer, cache: &KernelCache, settings: &FrameSettings, draw: &dyn Fn(&mut Framebuffer, u32)) -> Result<(), String> {
    let Some(kernel) = unchecked(renderer, cache, settings) else { return Ok(()) };
    let card = renderer.gpu.info.name.trim();
    match cache.known(kernel) {
        Known::Right => return Ok(()),
        Known::Wrong => return Err(wrong(card)),
        Known::Untold(tries) if tries >= TRIES => return Err(format!("{card} failed on this scene before, and its driver is still the same")),
        Known::Untold(tries) => cache.keep_known(kernel, Known::Untold(tries + 1)),
    }
    let mut by_card = Framebuffer::new(WIDTH, HEIGHT);
    renderer.render_pass(&mut by_card, settings, SAMPLES);
    let mut by_processor = Framebuffer::new(WIDTH, HEIGHT);
    draw(&mut by_processor, SAMPLES);
    let (apart, brighter) = (apart(&by_card, &by_processor), brighter(&by_card, &by_processor));
    // No number is no answer either.
    if !(apart <= MOST_APART && brighter <= MOST_BRIGHTER) {
        eprintln!("Tequila: {card} drew {:.1}% of a small picture otherwise than the processor, its light {:.1}% apart, by the kernel {}", 100.0 * apart, 100.0 * brighter, kernel.names());
        cache.keep_known(kernel, Known::Wrong);
        return Err(wrong(card));
    }
    cache.keep_known(kernel, Known::Right);
    renderer.gpu.kept.keep_right(kernel);
    Ok(())
}

fn wrong(card: &str) -> String {
    format!("{card} draws this scene wrongly: its driver doesn't build the renderer as it should")
}

/// How much more or less light `card`'s picture holds than `processor`'s, of
/// the latter's.
pub fn brighter(card: &Framebuffer, processor: &Framebuffer) -> f64 {
    let light = |f: &Framebuffer| f.pixels().iter().map(|p| p.mean()).map(|c| (c.r + c.g + c.b) as f64).sum::<f64>();
    let (card, processor) = (light(card), light(processor));
    ((card - processor) / processor.max(1e-9)).abs()
}

/// The share of `card`'s pixels that are not `processor`'s: a channel or the
/// coverage more than 0.02 and a twentieth apart, or no number.
pub fn apart(card: &Framebuffer, processor: &Framebuffer) -> f64 {
    let near = |a: f32, b: f32| (a - b).abs() <= 0.02 + 0.05 * b.abs();
    let far = card
        .pixels()
        .iter()
        .zip(processor.pixels())
        .filter(|(a, b)| {
            let (c, p) = (a.mean(), b.mean());
            !(near(c.r, p.r) && near(c.g, p.g) && near(c.b, p.b) && near(a.alpha(), b.alpha()))
        })
        .count();
    far as f64 / processor.pixels().len().max(1) as f64
}
