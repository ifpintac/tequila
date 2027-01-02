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

use tequila_core::math::{Mat4, Vec3};
use tequila_core::spectrum::Spectrum;
use tequila_render_core::camera::Camera;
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

/// Light that goes through cut glass or a bottle's facets comes out far
/// aside for a start a hair aside: there rounding alone parts a right
/// kernel's paths from the processor's, past [`MOST_APART`], and where the
/// glass throws light patterns past [`MOST_BRIGHTER`] too. So where the two
/// pictures are not one, the processor draws its own again from [`A_HAIR`]
/// to each side, and the card's may be this many times as far from the
/// processor's as the furthest of those is. Of a scene that stays as it is
/// when the camera moves by so little, that is nothing, and nothing is let
/// by.
pub const MOST_OF_ITS_OWN: f64 = 2.0;

/// How much brighter or darker the whole may be whatever the scene's own
/// comes to: a kernel found right on one scene draws every other.
pub const MOST_BRIGHTER_EVER: f64 = 0.05;

/// How far the camera goes for it, of the way to what it is focused on:
/// eight or so of the smallest steps a place in a scene can be told by,
/// which is what rounding comes to over a path, and a ten-thousandth of a
/// pixel of the small picture, which shows nowhere by itself.
const A_HAIR: f32 = 1e-6;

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
/// draws a frame of the same scene, configuration and seed on the processor,
/// seen from the camera it is given, so many samples a pixel: every pixel,
/// settled or not (`adaptive_sampling_threshold` at nought), as the card
/// does here.
///
/// The card may be lost on the way, which panics as any render's does; the
/// next time knows it was tried.
pub fn agrees(renderer: &GpuRenderer, cache: &KernelCache, settings: &FrameSettings, draw: &dyn Fn(&Camera, &mut Framebuffer, u32)) -> Result<(), String> {
    settled(renderer, cache, settings, false, &|| {
        let mut by_card = Framebuffer::new(WIDTH, HEIGHT);
        renderer.render_pass(&mut by_card, settings, SAMPLES);
        let on_processor = move |camera: &Camera| {
            let mut picture = Framebuffer::new(WIDTH, HEIGHT);
            draw(camera, &mut picture, SAMPLES);
            picture
        };
        let by_processor = on_processor(&settings.camera);
        Found {
            apart: apart(&by_card, &by_processor),
            brighter: brighter(&by_card, &by_processor),
            own: Box::new(move || {
                furthest_of(asides(&settings.camera).map(|camera| {
                    let picture = on_processor(&camera);
                    (apart(&picture, &by_processor), brighter(&picture, &by_processor))
                }))
            }),
        }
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
    draw: &dyn Fn(&Camera, &mut Framebuffer, &mut AovBuffers, u32),
) -> Result<(), String> {
    settled(renderer, cache, settings, true, &|| {
        let (mut by_card, mut cards) = (Framebuffer::new(WIDTH, HEIGHT), empty(WIDTH, HEIGHT));
        let mut kept = KeptPixels::new().with_passes(asked.clone());
        renderer.render_pass_kept(&mut kept, &mut by_card, settings, SAMPLES, true, false);
        renderer.bring_passes(&kept, &mut by_card, &mut cards);
        let on_processor = move |camera: &Camera| {
            let (mut picture, mut passes) = (Framebuffer::new(WIDTH, HEIGHT), empty(WIDTH, HEIGHT));
            draw(camera, &mut picture, &mut passes, SAMPLES);
            let passes = passes_of(&passes, asked);
            (picture, passes)
        };
        let furthest = |(one, ones): (&Framebuffer, &[Vec<Spectrum>]), (other, others): (&Framebuffer, &[Vec<Spectrum>])| {
            ones.iter().zip(others).fold(apart(one, other), |far, (one, other)| far.max(pictures_apart(one, other)))
        };
        let cards = passes_of(&cards, asked);
        let (by_processor, processors) = on_processor(&settings.camera);
        let whole = light(by_processor.pixels().iter().map(|p| p.mean()));
        let off = move |(one, ones): (&Framebuffer, &[Vec<Spectrum>]), (other, others): (&Framebuffer, &[Vec<Spectrum>])| {
            ones.iter().zip(others).fold(brighter(one, other), |off, (one, other)| {
                // Of the whole picture's light: a pass may hold next to none.
                off.max((light(one.iter().copied()) - light(other.iter().copied())).abs() / whole.max(1e-9))
            })
        };
        Found {
            apart: furthest((&by_card, &cards), (&by_processor, &processors)),
            brighter: off((&by_card, &cards), (&by_processor, &processors)),
            own: Box::new(move || {
                furthest_of(asides(&settings.camera).map(|camera| {
                    let (picture, passes) = on_processor(&camera);
                    let (this, that) = ((&picture, &passes[..]), (&by_processor, &processors[..]));
                    (furthest(this, that), off(this, that))
                }))
            }),
        }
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

/// `camera` a hair to its right, its left, up and down ([`A_HAIR`]), looking
/// the same way.
fn asides(camera: &Camera) -> [Camera; 4] {
    let hair = A_HAIR * camera.focus_distance.max(camera.position().length());
    [Vec3::X, -Vec3::X, Vec3::Y, -Vec3::Y].map(|way| {
        let step = camera.camera_to_world.transform_vector(way) * hair;
        Camera { camera_to_world: Mat4::translation(step) * camera.camera_to_world, ..*camera }
    })
}

/// The furthest apart and the furthest off of `found`.
fn furthest_of(found: [(f64, f64); 4]) -> (f64, f64) {
    found.into_iter().fold((0.0, 0.0), |far, one| (far.0.max(one.0), far.1.max(one.1)))
}

/// What the two small pictures came to.
struct Found<'a> {
    apart: f64,
    brighter: f64,
    /// As much of the processor's and its own, seen from a hair aside: drawn
    /// only where it is asked for.
    own: Box<dyn Fn() -> (f64, f64) + 'a>,
}

/// What came of the kernel a frame of `settings` renders with, as `look`
/// finds it where it is not known.
fn settled<'a>(renderer: &GpuRenderer, cache: &KernelCache, settings: &FrameSettings, passes: bool, look: &dyn Fn() -> Found<'a>) -> Result<(), String> {
    let Some((kernel, stage)) = unchecked(renderer, cache, settings, passes) else { return Ok(()) };
    let card = renderer.gpu.info.name.trim();
    match cache.known_of(kernel, stage) {
        Known::Right => return Ok(()),
        Known::Wrong => return Err(wrong(card)),
        Known::Untold(tries) if tries >= TRIES => return Err(format!("{card} failed on this scene before, and its driver is still the same")),
        Known::Untold(tries) => cache.keep_known_of(kernel, stage, Known::Untold(tries + 1)),
    }
    let Found { apart, brighter, own } = look();
    let mut of_its_own = None;
    let right = right(apart, brighter, || *of_its_own.insert(own()));
    if apart > MOST_APART || brighter > MOST_BRIGHTER || !right {
        eprintln!(
            "Tequila: {card} drew {:.1}% of a small picture{} otherwise than the processor, its light {:.1}% apart, by the kernel {}{}",
            100.0 * apart,
            if passes { " or its passes" } else { "" },
            100.0 * brighter,
            kernel.names(),
            of_its_own.map_or(String::new(), |(far, off)| format!(": the processor's own are {:.1}% and {:.1}% apart from a hair aside", 100.0 * far, 100.0 * off))
        );
    }
    if !right {
        cache.keep_known_of(kernel, stage, Known::Wrong);
        return Err(wrong(card));
    }
    cache.keep_known_of(kernel, stage, Known::Right);
    renderer.gpu.kept.keep_right(kernel, stage);
    Ok(())
}

/// Whether a small picture so far from the processor's is a right kernel's,
/// `own` telling how far the processor's own are from each other where that
/// has to be known.
fn right(apart: f64, brighter: f64, own: impl FnOnce() -> (f64, f64)) -> bool {
    if apart <= MOST_APART && brighter <= MOST_BRIGHTER {
        return true;
    }
    // Nothing of a scene's own explains so much; no number is no answer either.
    if !(apart <= 1.0 && brighter <= MOST_BRIGHTER_EVER) {
        return false;
    }
    let (far, off) = own();
    apart <= MOST_APART.max(MOST_OF_ITS_OWN * far) && brighter <= MOST_BRIGHTER.max(MOST_OF_ITS_OWN * off)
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Cut glass lets a right kernel by, as far as the processor's own
    /// pictures of it are from each other, and a calm scene lets nothing by.
    #[test]
    fn a_picture_is_held_to_what_the_scene_does_by_itself() {
        let never = || -> (f64, f64) { panic!("the processor was asked for nothing") };
        assert!(right(0.0004, 0.0002, never));
        assert!(right(0.039, 0.018, || (0.05, 0.013)));
        // As far on a scene that stays as it is: a wrong kernel's.
        assert!(!right(0.039, 0.0, || (0.0004, 0.0001)));
        assert!(!right(0.0, 0.018, || (0.0004, 0.0001)));
        // One of the two is not enough.
        assert!(!right(0.039, 0.018, || (0.05, 0.001)));
        assert!(!right(0.15, 0.001, || (0.05, 0.013)));
        // Three times too bright is wrong whatever the scene, and so is none.
        assert!(!right(0.19, 2.0, never));
        assert!(!right(0.0, f64::NAN, never));
        assert!(!right(f64::NAN, 0.0, never));
    }
}
