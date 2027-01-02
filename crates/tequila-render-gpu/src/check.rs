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

use tequila_core::spectrum::Spectrum;
use tequila_render_core::framebuffer::{AovBuffers, Framebuffer};

use crate::device::{GpuDevice, Rays};
use crate::passes::Asked;
use crate::transport::{FrameSettings, GpuRenderer, KeptPixels};
use crate::variants::{KernelCache, KernelFeatures};

/// The small picture.
pub const WIDTH: usize = 64;
pub const HEIGHT: usize = 36;
pub const SAMPLES: u32 = 32;

/// The most of its pixels that may be apart ([`apart`]), and how much
/// brighter or darker the whole may be ([`brighter`]). A right kernel's
/// paths part from the processor's by rounding alone: over the parity set's
/// scenes one of its pixels was apart at the most on Intel's UHD Graphics,
/// none on an RTX 4070 walking a tree, and its light within 0.02%. Before
/// the kernel was made over for it (`shader::made_over`) the Intel chip drew
/// `floor_lamps` with 19% apart and three times too bright (3.9% at 2
/// samples a pixel, which was too few to tell), and two more lit floors with
/// 6 and 2% apart. (`tests/check.rs`.)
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
/// `gpu`'s kind of card, the whole parity set, by the kernels as they are:
/// NVIDIA's with ray tracing in hardware. Another's, or one that walks a
/// tree (`TEQUILA_CARD_RAYS=tree` with it), is checked as it goes.
///
/// Apple's were compared in December 2026, on an M3 Max, and were left out
/// until the kernels had changed a good deal with no Mac to compare them on;
/// and the virtual card of GitHub's Macs, which walks a tree, drew a picture
/// with caustics without them (`docs/07` §2.6 item 22). They go back in
/// once the parity set and `tests/caustics.rs` have passed on a real one.
pub fn tried(gpu: &GpuDevice) -> bool {
    gpu.rays == Rays::Queries && gpu.info.vendor == crate::device::NVIDIA
}

/// The kernel a frame of `settings` renders with, one that keeps `passes` or
/// one that does not, where it is one to check: none on a card of a kind
/// already tried, nor once it was found right.
fn unchecked(renderer: &GpuRenderer, cache: &KernelCache, settings: &FrameSettings, passes: bool) -> Option<(KernelFeatures, u32)> {
    if tried(&renderer.gpu) {
        return None;
    }
    let (kernel, stage) = renderer.kernel_of(settings, WIDTH, HEIGHT, passes);
    (!renderer.gpu.kept.found_right(kernel, stage)).then_some((kernel, stage)).filter(|&(kernel, stage)| {
        let right = cache.known_of(kernel, stage) == Known::Right;
        if right {
            renderer.gpu.kept.keep_right(kernel, stage);
        }
        !right
    })
}

/// Whether [`agrees`] would draw anything: cheap enough for every frame.
pub fn wanted(renderer: &GpuRenderer, cache: &KernelCache, settings: &FrameSettings) -> bool {
    unchecked(renderer, cache, settings, false).is_some()
}

/// [`wanted`] of a render that keeps passes, whose kernel is another.
pub fn wanted_with_passes(renderer: &GpuRenderer, cache: &KernelCache, settings: &FrameSettings) -> bool {
    unchecked(renderer, cache, settings, true).is_some()
}

/// Whether the kernel a frame of `settings` renders with draws the
/// processor's picture, or why the processor is to draw instead. `draw`
/// draws a frame of the same scene, camera, configuration and seed on the
/// processor, so many samples a pixel: every pixel, settled or not
/// (`adaptive_sampling_threshold` at nought), as the card does here.
///
/// The card may be lost on the way, which panics as any render's does; the
/// next time knows it was tried.
pub fn agrees(renderer: &GpuRenderer, cache: &KernelCache, settings: &FrameSettings, draw: &dyn Fn(&mut Framebuffer, u32)) -> Result<(), String> {
    settled(renderer, cache, settings, false, &|| {
        let mut by_card = Framebuffer::new(WIDTH, HEIGHT);
        renderer.render_pass(&mut by_card, settings, SAMPLES);
        let mut by_processor = Framebuffer::new(WIDTH, HEIGHT);
        draw(&mut by_processor, SAMPLES);
        (apart(&by_card, &by_processor), brighter(&by_card, &by_processor))
    })
}

/// [`agrees`] of a render that keeps `asked`'s passes: the small picture
/// with them, each a picture held to the processor's as the picture itself
/// is. `empty` makes the buffers they go into, and `draw` draws both on the
/// processor.
pub fn agrees_with_passes(
    renderer: &GpuRenderer,
    cache: &KernelCache,
    settings: &FrameSettings,
    asked: &Asked,
    empty: &dyn Fn(usize, usize) -> AovBuffers,
    draw: &dyn Fn(&mut Framebuffer, &mut AovBuffers, u32),
) -> Result<(), String> {
    settled(renderer, cache, settings, true, &|| {
        let (mut by_card, mut cards) = (Framebuffer::new(WIDTH, HEIGHT), empty(WIDTH, HEIGHT));
        let mut kept = KeptPixels::new().with_passes(asked.clone());
        renderer.render_pass_kept(&mut kept, &mut by_card, settings, SAMPLES, true, false);
        renderer.bring_passes(&kept, &mut by_card, &mut cards);
        let (mut by_processor, mut processors) = (Framebuffer::new(WIDTH, HEIGHT), empty(WIDTH, HEIGHT));
        draw(&mut by_processor, &mut processors, SAMPLES);
        let whole = light(by_processor.pixels().iter().map(|p| p.mean()));
        let (mut far, mut off) = (apart(&by_card, &by_processor), brighter(&by_card, &by_processor));
        for (card, processor) in passes_of(&cards, asked).iter().zip(passes_of(&processors, asked)) {
            far = far.max(pictures_apart(card, &processor));
            // Of the whole picture's light: a pass may hold next to none.
            off = off.max((light(card.iter().copied()) - light(processor.iter().copied())).abs() / whole.max(1e-9));
        }
        (far, off)
    })
}

/// Each pass of `asked` that is a picture: the light's, the direct light with
/// nothing in its way and as it came, and the occlusion. The processor adds
/// the last three up whoever asks, and the card only where they are asked
/// for: a render kept for relighting asks for its light groups alone.
fn passes_of(passes: &AovBuffers, asked: &Asked) -> Vec<Vec<Spectrum>> {
    let each = |of: &dyn Fn(usize, usize) -> Spectrum| (0..passes.height).flat_map(|y| (0..passes.width).map(move |x| (x, y))).map(|(x, y)| of(x, y)).collect::<Vec<_>>();
    let over = |sums: &[Spectrum], x: usize, y: usize| sums[y * passes.width + x] * (1.0 / passes.samples[y * passes.width + x].max(1) as f32);
    let mut out: Vec<_> = (0..passes.passes.passes()).map(|i| each(&|x, y| passes.mean(i, x, y))).collect();
    if asked.keeps_data() {
        out.push(each(&|x, y| over(&passes.direct_unshadowed, x, y)));
        out.push(each(&|x, y| over(&passes.direct_visible, x, y)));
    }
    if asked.keeps_occlusion() {
        out.push(each(&|x, y| Spectrum::splat(passes.mean_occlusion(x, y))));
    }
    out
}

/// What came of the kernel a frame of `settings` renders with, as `look`
/// finds it (how much is apart, how much brighter) where it is not known.
fn settled(renderer: &GpuRenderer, cache: &KernelCache, settings: &FrameSettings, passes: bool, look: &dyn Fn() -> (f64, f64)) -> Result<(), String> {
    let Some((kernel, stage)) = unchecked(renderer, cache, settings, passes) else { return Ok(()) };
    let card = renderer.gpu.info.name.trim();
    match cache.known_of(kernel, stage) {
        Known::Right => return Ok(()),
        Known::Wrong => return Err(wrong(card)),
        Known::Untold(tries) if tries >= TRIES => return Err(format!("{card} failed on this scene before, and its driver is still the same")),
        Known::Untold(tries) => cache.keep_known_of(kernel, stage, Known::Untold(tries + 1)),
    }
    let (apart, brighter) = look();
    // No number is no answer either.
    if !(apart <= MOST_APART && brighter <= MOST_BRIGHTER) {
        eprintln!(
            "Tequila: {card} drew {:.1}% of a small picture{} otherwise than the processor, its light {:.1}% apart, by the kernel {}",
            100.0 * apart,
            if passes { " or its passes" } else { "" },
            100.0 * brighter,
            kernel.names()
        );
        cache.keep_known_of(kernel, stage, Known::Wrong);
        return Err(wrong(card));
    }
    cache.keep_known_of(kernel, stage, Known::Right);
    renderer.gpu.kept.keep_right(kernel, stage);
    Ok(())
}

fn wrong(card: &str) -> String {
    format!("{card} draws this scene wrongly: its driver doesn't build the renderer as it should")
}

/// How much more or less light `card`'s picture holds than `processor`'s, of
/// the latter's.
pub fn brighter(card: &Framebuffer, processor: &Framebuffer) -> f64 {
    let (card, processor) = (light(card.pixels().iter().map(|p| p.mean())), light(processor.pixels().iter().map(|p| p.mean())));
    ((card - processor) / processor.max(1e-9)).abs()
}

fn light(picture: impl Iterator<Item = Spectrum>) -> f64 {
    picture.map(|c| (c.r + c.g + c.b) as f64).sum()
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() <= 0.02 + 0.05 * b.abs()
}

/// [`apart`] of two pictures of a pass.
fn pictures_apart(card: &[Spectrum], processor: &[Spectrum]) -> f64 {
    let far = card.iter().zip(processor).filter(|(c, p)| !(near(c.r, p.r) && near(c.g, p.g) && near(c.b, p.b))).count();
    far as f64 / processor.len().max(1) as f64
}

/// The share of `card`'s pixels that are not `processor`'s: a channel or the
/// coverage more than 0.02 and a twentieth apart, or no number.
pub fn apart(card: &Framebuffer, processor: &Framebuffer) -> f64 {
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
