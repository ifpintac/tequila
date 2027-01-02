//! Tequila's renderer on the graphics card, in the application (`docs/07`
//! R4): final renders (R4.2) and the Rendered view (R4.3, R4.4). The card
//! makes the processor's picture. A render it would make otherwise
//! (`tequila_render_gpu::differences`), and one where there is no card it
//! can use, the processor makes instead, and says why. A card that fails
//! partway leaves the samples it made, and the processor goes on from them:
//! both draw each pixel's samples in the same order (`docs/07` D7), so the
//! picture is the one either would have made alone.

use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use tequila_render_core::devices::{Choice, PROCESSOR};
use tequila_render_core::aov::AovSet;
use tequila_render_core::camera::Camera;
use tequila_render_core::framebuffer::{AovBuffers, Framebuffer};
use tequila_render_core::scene::SceneSnapshot;
use tequila_render_core::scheduler::Tile;
use tequila_render_cpu::RenderContext;
use tequila_render_gpu::differences::Difference;
use tequila_render_gpu::memory;
use tequila_render_gpu::passes::Asked;
use tequila_render_gpu::transport::{FrameSettings, GpuRenderer, KeptPixels, Window};
use tequila_render_gpu::variants::KernelCache;
use tequila_render_gpu::{check, GpuDevice, Needs};

/// Every card here as Tequila's renderer sees it, the one it would use
/// first, or why there is no saying: asked once, since listing the cards
/// wakes their driver.
fn listed() -> &'static Result<Vec<tequila_render_gpu::device::Adapter>, String> {
    static LISTED: OnceLock<Result<Vec<tequila_render_gpu::device::Adapter>, String>> = OnceLock::new();
    LISTED.get_or_init(|| {
        tequila_core::guard::catching(|| tequila_render_gpu::device::adapters(Needs::RayQueries))
            .map_err(|_| "the graphics driver failed while its cards were listed".to_string())
    })
}

/// The cards Tequila's renderer can use, by the name their driver gives them
/// and what it reaches them through; none where they cannot be listed.
pub fn adapters_here() -> Option<Vec<(String, String)>> {
    let adapters = listed().as_ref().ok()?;
    Some(adapters.iter().filter(|a| a.refused.is_none()).map(|a| (a.name.clone(), a.backend.clone())).collect())
}

/// The card Tequila's renderer would use here, by name, or why there is
/// none.
pub fn card_here() -> &'static Result<String, String> {
    static HERE: OnceLock<Result<String, String>> = OnceLock::new();
    HERE.get_or_init(|| {
        let adapters = listed().as_ref().map_err(String::clone)?;
        if let Some(card) = adapters.iter().find(|a| a.refused.is_none() && !a.slower) {
            return Ok(card.name.clone());
        }
        if let Some(card) = adapters.iter().find(|a| a.refused.is_none()) {
            return Err(format!("{} isn't used unless it is chosen in Preferences › Rendering: {}", card.name, tequila_render_gpu::device::SLOWER));
        }
        Err(match adapters.first() {
            Some(card) => format!("{} can't run it: {}", card.name, card.refused.clone().unwrap_or_default()),
            None => "there is no Vulkan or Metal graphics card here".to_string(),
        })
    })
}

/// The card final renders are to use under `choice` (Preferences ›
/// Rendering): the best there is where Tequila chooses, else the first
/// card chosen, by its name and which of that name; `Err` where the
/// processor alone is chosen. The card renderer draws on one card at a time
/// (`docs/07` R5.4).
fn card_for(choice: &Choice) -> Result<Option<(String, usize)>, String> {
    let Choice::Chosen(keys) = choice else { return Ok(None) };
    let Some(key) = keys.iter().find(|k| *k != PROCESSOR) else {
        return Err("Preferences › Rendering has final renders on the processor".to_string());
    };
    let catalogue = crate::render_devices::catalogue();
    match catalogue.adapter(key) {
        Some(card) => Ok(Some(card)),
        None => Err(format!("{} was chosen, and isn't in this computer now", tequila_render_core::devices::name_in(key))),
    }
}

/// The cards opened, kept from one render to the next, each by which card
/// was asked for (final renders and the view may ask for two): opening one
/// takes a moment, and its driver keeps what it has built. Opened again
/// when lost.
static KEPT: Mutex<Vec<(Option<(String, usize)>, GpuDevice)>> = Mutex::new(Vec::new());

fn device(wanted: Option<(String, usize)>) -> Result<GpuDevice, String> {
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    kept.retain(|(_, gpu)| !gpu.is_lost());
    if let Some((_, gpu)) = kept.iter().find(|(which, _)| *which == wanted) {
        return Ok(gpu.clone());
    }
    let gpu = tequila_core::guard::catching(|| GpuDevice::on(Needs::RayQueries, wanted.as_ref().map(|(name, n)| (name.as_str(), *n))))
        .map_err(|why| failure("opening it", why))??;
    kept.push((wanted, gpu.clone()));
    Ok(gpu)
}

/// Where this machine keeps the kernels its card has built
/// (`tequila_render_gpu::variants::KernelCache`), so a render waits on a
/// cold compile only the first time.
fn kernels() -> std::path::PathBuf {
    tequila_format::library::cache_directory().join("kernels")
}

/// How long a call to the card should take: short enough that progress,
/// the preview (once a second), a pause and a cancel answer within about a
/// second, long enough that a call's own cost - listing the pixels still
/// sampling, and bringing their sums back where a preview wants them -
/// is little next to the rendering.
const CALL_SECONDS: f64 = 1.0;

/// The most samples one call renders.
const CALL_SAMPLES: u32 = 256;

/// The frame `context` asks for, as the card takes it.
fn settings(context: &RenderContext) -> FrameSettings {
    FrameSettings {
        camera: context.camera,
        config: context.config.clone(),
        scene_seed: context.scene_seed,
        reject_fireflies: context.reject_fireflies,
        clamp_direct: context.clamp_direct,
        clamp_indirect: context.clamp_indirect,
    }
}

/// What of the card's memory a frame from `context` takes beside its
/// pixels for caustic photons.
fn photon_bytes(context: &RenderContext, width: usize, height: usize) -> u64 {
    if context.config.photon_caustics() { tequila_render_gpu::photons::photon_bytes(width * height) } else { 0 }
}

/// On a kind of card Tequila has not been tried on, whether the kernel a
/// frame of `scene` from `context` takes draws the processor's picture: a
/// small one drawn by both, once for each kernel on this machine
/// (`tequila_render_gpu::check`); or why the processor draws instead.
fn checked(renderer: &GpuRenderer, cache: &KernelCache, scene: &SceneSnapshot, context: &RenderContext) -> Result<(), String> {
    if check::tried(&renderer.gpu) {
        return Ok(());
    }
    let settings = settings(context);
    if !check::wanted(renderer, cache, &settings) {
        return Ok(());
    }
    let begun = Instant::now();
    tequila_core::guard::catching(|| check::agrees(renderer, cache, &settings, &|camera, framebuffer, samples| {
        on_processor(scene, &RenderContext { camera: *camera, ..context.clone() }, framebuffer, samples)
    }))
        .map_err(|why| failure("drawing its first small picture", why))??;
    eprintln!("Tequila: {} drew a small picture as the processor does, looked at in {:.2} s", renderer.gpu.info.name.trim(), begun.elapsed().as_secs_f64());
    Ok(())
}

/// [`checked`] of a render that keeps `set`'s passes, `asked` as the card
/// takes them.
fn checked_with_passes(renderer: &GpuRenderer, cache: &KernelCache, scene: &SceneSnapshot, context: &RenderContext, (set, asked): (&AovSet, &Asked)) -> Result<(), String> {
    let settings = settings(context);
    if !check::wanted_with_passes(renderer, cache, &settings) {
        return Ok(());
    }
    let begun = Instant::now();
    let empty = |width, height| AovBuffers::new(width, height, set);
    let draw = |camera: &Camera, framebuffer: &mut Framebuffer, passes: &mut AovBuffers, samples| {
        on_processor_with(scene, &RenderContext { camera: *camera, ..context.clone() }, framebuffer, Some((passes, set)), samples)
    };
    tequila_core::guard::catching(|| check::agrees_with_passes(renderer, cache, &settings, asked, &empty, &draw)).map_err(|why| failure("drawing its first small passes", why))??;
    eprintln!("Tequila: {} drew a small picture's passes as the processor does, looked at in {:.2} s", renderer.gpu.info.name.trim(), begun.elapsed().as_secs_f64());
    Ok(())
}

/// `samples` samples of `scene` from `context` into every pixel of
/// `framebuffer`, by the processor: into those that have settled as well,
/// as the card's small picture takes them. With caustics it draws a sample
/// at a time, and a pixel settled after 16 of the 32 is not the card's,
/// however right the card is.
fn on_processor(scene: &SceneSnapshot, context: &RenderContext, framebuffer: &mut Framebuffer, samples: u32) {
    on_processor_with(scene, context, framebuffer, None, samples);
}

/// [`on_processor`], its passes with it.
fn on_processor_with(scene: &SceneSnapshot, context: &RenderContext, framebuffer: &mut Framebuffer, passes: Option<(&mut AovBuffers, &AovSet)>, samples: u32) {
    let device = tequila_render_cpu::Device::shared().expect("the processor's ray tracer");
    let intersector = tequila_render_cpu::EmbreeIntersector::build(&device, scene.clone()).expect("the scene set up for the processor");
    let mut context = RenderContext { region: None, ..context.clone() };
    context.config.adaptive_sampling_threshold = 0.0;
    let mut schedule = tequila_render_core::scheduler::ProgressiveSchedule::default();
    schedule.update(60_000);
    tequila_render_cpu::render_pass_with_aovs(&intersector, framebuffer, passes, &context, &schedule, samples);
}

/// A render on the card, ready to draw.
pub struct CardPass {
    renderer: GpuRenderer,
    settings: FrameSettings,
    /// Samples the next call draws: as many as the card makes in about
    /// [`CALL_SECONDS`], as the calls so far have timed it.
    batch: u32,
    /// The card, by name.
    pub card: String,
    /// The calls made, and the seconds they took, for the log.
    calls: u32,
    seconds: f64,
    /// The pixels' sums, kept on the card from one call to the next
    /// (`docs/07` R4.6, as the Rendered view keeps them): taking every
    /// pixel's sums to the card and back on each call cost 0.12 s a call at
    /// 1920 x 1080 on the laptop's RTX 4070, a sixth of a final render's
    /// sampling, where nothing looked at them in between.
    kept: KeptPixels,
    /// Whether the card holds samples the framebuffer has not been given,
    /// and whether it holds passes nothing has been given.
    behind: bool,
    passes_behind: bool,
    /// A render's region (`RenderContext::region`), all of it the card is
    /// given: a small picture of its own, laid into the framebuffer where it
    /// belongs whenever it is brought back.
    region: Option<(Tile, Framebuffer)>,
}

/// How much of a `width` by `height` picture the card draws: `region`, where
/// there is one.
fn drawn((width, height): (usize, usize), region: Option<Tile>) -> (usize, usize) {
    region.map_or((width, height), |r| (r.x1 - r.x0, r.y1 - r.y0))
}

/// `from`, a region's own picture, laid into the whole at `region`.
fn lay(from: &Framebuffer, region: &Tile, into: &mut Framebuffer) {
    for y in 0..from.height {
        for x in 0..from.width {
            *into.pixel_mut(region.x0 + x, region.y0 + y) = *from.pixel(x, y);
        }
    }
}

impl CardPass {
    /// `scene` set up on the card for a `width` by `height` render from
    /// `context`, or its region alone, on the card `choice` takes, or why
    /// the processor renders it instead: no card it can use, one the person
    /// chose that is not here, a picture the card would make otherwise than
    /// the processor (each way, `name` naming the materials), or one its
    /// memory has no room for (`docs/07` R4.5). `passes`, where the render
    /// asks for any, are kept from the first sample on, and come back with
    /// [`CardPass::bring_back`].
    pub fn start(scene: &SceneSnapshot, context: &RenderContext, size: (usize, usize), passes: Option<&AovSet>, choice: &Choice, name: &dyn Fn(usize) -> String) -> Result<CardPass, String> {
        CardPass::start_with(scene, context, size, passes, choice, name, &memory::free)
    }

    /// [`CardPass::start`] on a card with `free` of its memory free, where
    /// that is known.
    fn start_with(scene: &SceneSnapshot, context: &RenderContext, size: (usize, usize), passes: Option<&AovSet>, choice: &Choice, name: &dyn Fn(usize) -> String, free: &dyn Fn(&GpuDevice) -> Option<u64>) -> Result<CardPass, String> {
        let wanted = card_for(choice)?;
        CardPass::set_up(device(wanted)?, None, scene, context, size, passes, name, free)
    }

    /// The same frame of another scene, `scene`, on the same card: a render
    /// layer's, once this render is done. What the two have in common - the
    /// shapes, the sky, the pictures - stays there.
    pub fn next(self, scene: &SceneSnapshot, context: &RenderContext, size: (usize, usize), name: &dyn Fn(usize) -> String) -> Result<CardPass, String> {
        let CardPass { renderer, kept, .. } = self;
        drop(kept);
        CardPass::set_up(renderer.gpu.clone(), Some(renderer), scene, context, size, None, name, &memory::free)
    }

    #[allow(clippy::too_many_arguments)]
    fn set_up(gpu: GpuDevice, before: Option<GpuRenderer>, scene: &SceneSnapshot, context: &RenderContext, size: (usize, usize), passes: Option<&AovSet>, name: &dyn Fn(usize) -> String, free: &dyn Fn(&GpuDevice) -> Option<u64>) -> Result<CardPass, String> {
        let (width, height) = drawn(size, context.region);
        let mut differences = tequila_render_gpu::differences::differences(scene, &context.camera, &context.config, &gpu.device.limits(), width, height);
        let asked = match passes.map(|set| Asked::of(set, scene, context.ambient_occlusion_radius)).transpose() {
            Ok(asked) => asked,
            Err(what) => {
                differences.push(Difference { material: None, what });
                None
            }
        };
        differences.extend(asked.as_ref().and_then(|asked| asked.refused(&gpu, width, height)).map(|what| Difference { material: None, what }));
        if !differences.is_empty() {
            return Err(said(&differences, name));
        }
        let beside = asked.as_ref().map_or(0, |asked| asked.bytes(width, height)) + photon_bytes(context, width, height);
        // What was let go of for this render given back before it is asked.
        gpu.wait();
        let there = before.as_ref().map_or(0, GpuRenderer::held);
        let short = tequila_core::guard::catching(|| free(&gpu).and_then(|free| memory::no_room(&gpu, scene, width, height, beside, free + there)))
            .map_err(|why| failure("working out the room the scene takes", why))?;
        if let Some(short) = short {
            return Err(short.why);
        }
        let card = gpu.info.name.trim().to_string();
        let cache = KernelCache::new(kernels(), &gpu.info);
        let renderer = tequila_core::guard::catching(|| match before {
            Some(before) => GpuRenderer::after(before, gpu, scene, &cache),
            None => GpuRenderer::with_cache(gpu, scene, &cache),
        })
        .map_err(|why| failure("setting the scene up", why))?;
        let settings = settings(context);
        // Built now too, where the render has caustic photons.
        if let Some(kernels) = renderer.photons_to_build(&settings, size.0, size.1, asked.is_some()) {
            tequila_core::guard::catching(|| kernels.build(&cache)).map_err(|why| failure("setting its caustics up", why))?;
        }
        match (&asked, passes) {
            // A kernel of its own, built now: the first call is timed.
            (Some(asked), Some(set)) => {
                if !context.config.photon_caustics() {
                    tequila_core::guard::catching(|| renderer.build_passes(&settings, size.0, size.1, &cache)).map_err(|why| failure("setting its passes up", why))?;
                }
                checked_with_passes(&renderer, &cache, scene, context, (set, asked))?;
            }
            _ => checked(&renderer, &cache, scene, context)?,
        }
        let region = context.region.map(|r| (r, Framebuffer::new(width, height)));
        let kept = match context.region {
            Some(r) => KeptPixels::of(Window { x: r.x0, y: r.y0, width: size.0, height: size.1 }),
            None => KeptPixels::new(),
        };
        let passes_behind = asked.is_some();
        let kept = match asked {
            Some(asked) => kept.with_passes(asked),
            None => kept,
        };
        Ok(CardPass { renderer, settings, batch: 1, card, calls: 0, seconds: 0.0, kept, behind: false, passes_behind, region })
    }

    /// What the card has done, for the log: "256 samples in 15.9 s, 20
    /// calls".
    pub fn said(&self, samples: u32) -> String {
        format!("{samples} samples in {:.2} s, {} calls", self.seconds, self.calls)
    }

    /// Up to `most` more samples into every pixel of `framebuffer` still
    /// sampling, which only the card and the processor's same-ordered
    /// samples have filled; with adaptive sampling on, every such pixel
    /// brought to the most any holds and settled pixels left (`docs/07` R4,
    /// `GpuRenderer::render_pass_settling`), never past `most` more than
    /// the fewest any holds. The sums stay on the card, and come back into
    /// `framebuffer` where `read_back` asks for them (else see
    /// [`CardPass::bring_back`]). How many, or why the card failed, with
    /// `framebuffer` as the card last brought it back, for the processor to
    /// go on from.
    pub fn render(&mut self, framebuffer: &mut Framebuffer, most: u32, read_back: bool) -> Result<u32, String> {
        let settling = self.settings.config.adaptive_sampling_threshold > 0.0;
        // What the pixels still sampling hold: where the card holds the
        // sums, all of them its count, which every pixel still sampling is
        // brought to by the end of a call; else as the framebuffer has them.
        let (fewest, held) = match self.kept.samples() {
            Some(held) => (held, held),
            None => {
                let ours = self.region.as_ref().map_or(&*framebuffer, |(_, own)| own);
                (ours.min_samples(), ours.max_samples())
            }
        };
        // Settling, a call with none to add still catches up the pixels
        // woken behind the rest.
        let samples = if settling {
            self.batch.min((fewest + most).saturating_sub(held))
        } else {
            self.batch.min(most).max(1)
        };
        let begun = Instant::now();
        self.call(framebuffer, samples, read_back, settling).map_err(|why| failure("rendering", why))?;
        let seconds = begun.elapsed().as_secs_f64();
        self.calls += 1;
        self.seconds += seconds;
        // Aimed at CALL_SECONDS by this call's pace, at most twice or half
        // the last.
        if samples > 0 {
            let wanted = (samples as f64 * CALL_SECONDS / seconds.max(1e-3)) as u32;
            self.batch = wanted.clamp((self.batch / 2).max(1), self.batch * 2).clamp(1, CALL_SAMPLES);
        }
        Ok(samples)
    }

    /// Whether the card holds samples `framebuffer` has not been given:
    /// brought back with [`CardPass::bring_back`] before anything looks at
    /// it.
    pub fn behind(&self) -> bool {
        self.behind
    }

    /// The samples the pixels still sampling hold, and whether every pixel
    /// has settled, as the card holds them (`region_progress`, without
    /// reading the framebuffer); none before the first call.
    pub fn progress(&self) -> Option<(u32, bool)> {
        Some((self.kept.samples()?, self.kept.settled()? >= 1.0))
    }

    /// The sums the card holds brought back into `framebuffer`, adding no
    /// samples, and into `passes`, where the render keeps any, all it holds
    /// of them; or why the card failed, `framebuffer` then as it last
    /// brought it back and `passes` of no use to it
    /// (`AovBuffers::samples`).
    pub fn bring_back(&mut self, framebuffer: &mut Framebuffer, passes: Option<&mut AovBuffers>) -> Result<(), String> {
        if self.behind {
            let settling = self.settings.config.adaptive_sampling_threshold > 0.0;
            self.call(framebuffer, 0, true, settling).map_err(|why| failure("bringing the picture back", why))?;
        }
        let Some(passes) = passes.filter(|_| self.passes_behind && self.kept.samples().is_some()) else { return Ok(()) };
        let (renderer, kept) = (&self.renderer, &self.kept);
        let own = self.region.as_mut().map(|(_, own)| own);
        tequila_core::guard::catching(|| renderer.bring_passes(kept, own.unwrap_or(&mut *framebuffer), passes)).map_err(|why| failure("bringing its passes back", why))?;
        // The depths came with them.
        if let Some((region, own)) = &self.region {
            lay(own, region, framebuffer);
        }
        self.passes_behind = false;
        Ok(())
    }

    fn call(&mut self, framebuffer: &mut Framebuffer, samples: u32, read_back: bool, settling: bool) -> std::thread::Result<()> {
        let (renderer, settings, kept) = (&self.renderer, &self.settings, &mut self.kept);
        let own = self.region.as_mut().map(|(_, own)| own);
        tequila_core::guard::catching(|| renderer.render_pass_kept(kept, own.unwrap_or(&mut *framebuffer), settings, samples, read_back, settling))?;
        if let (Some((region, own)), true) = (&self.region, read_back) {
            lay(own, region, framebuffer);
        }
        self.behind = !read_back;
        self.passes_behind = true;
        Ok(())
    }
}

/// Tequila's renderer on the graphics card in the Rendered view (`docs/07`
/// R4.3, R4.4). The processor draws the view until the card is ready for
/// its scene - set up on a thread of its own, so the view never waits on
/// it - and the card takes over at the end of a pass; a camera that moves
/// costs the card nothing more. An edit of the scene is the card's to draw
/// at once where it brings no new shape, sky, picture or kernel
/// (`GpuRenderer::edited`), and is else set up as the first scene was, with
/// what it left as it was. A scene, or a
/// frame of it, that the card would draw otherwise than the processor
/// (`tequila_render_gpu::differences`), and one it failed on, the processor
/// draws, and the view says why.
pub struct CardView {
    /// The scene the card is ready for, and its renderer.
    ready: Option<(Weak<SceneSnapshot>, GpuRenderer)>,
    /// The devices chosen when it was got ready, and its card's kernels.
    ready_on: Option<(Choice, KernelCache)>,
    /// The scene being set up, since when, and the thread setting it up.
    preparing: Option<Preparing>,
    /// The scene the card does not draw, why, and what it waits for where
    /// the card would once it has room.
    refused: Option<(Weak<SceneSnapshot>, String, Option<Room>)>,
    /// The card, by name, once one is open.
    card: String,
    /// The samples of a pixel the card makes in about [`VIEW_CALL_SECONDS`],
    /// all the frame's pixels together, as the calls so far timed it: what a
    /// still view's next call draws. By the pixel, since the view goes up
    /// through its sizes: counted in samples of the frame, the pace of a
    /// quarter of the size had the first calls of the whole take 0.4 s, and
    /// an edit waited for them.
    pace: f64,
    /// The view's pixels' sums, kept on the card between calls (`docs/07`
    /// R4.6).
    kept: KeptPixels,
    /// The card has been got ready once ([`CardView::get_ahead`]).
    ahead: bool,
    /// The most pixels a frame of the ready scene has been found room for.
    room_for: usize,
    /// The ready scene's kernels for caustic photons being built, since
    /// when, and the thread building them.
    building: Option<(Instant, std::thread::JoinHandle<()>)>,
}

/// Memory a scene waits for on a card that had none for it: other programs
/// come and go, and the card draws the view once they have.
struct Room {
    gpu: GpuDevice,
    needs: u64,
    looked: Instant,
}

/// How often a view waiting for room on its card looks again.
const ROOM_AGAIN: Duration = Duration::from_secs(2);

/// What is free of the view's card, where that is known.
fn view_free(gpu: &GpuDevice) -> Option<u64> {
    #[cfg(test)]
    {
        let pretended = VIEW_FREE.load(std::sync::atomic::Ordering::Acquire);
        if pretended != u64::MAX {
            return Some(pretended);
        }
    }
    memory::free(gpu)
}

/// Why the card's thread did not set a scene up.
struct NotReady {
    why: String,
    room: Option<Room>,
}

impl From<String> for NotReady {
    fn from(why: String) -> NotReady {
        NotReady { why, room: None }
    }
}

struct Preparing {
    scene: Weak<SceneSnapshot>,
    devices: Choice,
    since: Instant,
    thread: std::thread::JoinHandle<Result<(GpuRenderer, String, KernelCache), NotReady>>,
}

/// Who draws a frame of the view.
#[derive(Clone, Debug, PartialEq)]
pub enum ViewCard {
    /// The card.
    Draws,
    /// The processor, while the card is got ready for the scene: for how
    /// long so far.
    Preparing(Duration),
    /// The processor, and why: the card draws this otherwise, or failed.
    Refused(String),
}

/// How long a call to the card should take in a still view: short, since a
/// call cannot be given up and the next camera waits for it. The sums stay
/// on the card between calls, so a call's own cost is small.
const VIEW_CALL_SECONDS: f64 = 0.04;

/// The most samples one call of the view draws.
const VIEW_CALL_SAMPLES: u32 = 64;

fn same(kept: &Weak<SceneSnapshot>, scene: &Arc<SceneSnapshot>) -> bool {
    std::ptr::eq(kept.as_ptr(), Arc::as_ptr(scene))
}

impl CardView {
    pub fn new() -> CardView {
        CardView { ready: None, ready_on: None, preparing: None, refused: None, card: String::new(), pace: 0.0, kept: KeptPixels::new(), ahead: false, room_for: 0, building: None }
    }

    /// The card drawing the view, by name, while it does.
    pub fn card(&self) -> &str {
        if self.ready.is_some() { &self.card } else { "" }
    }

    /// Whether anything is held on the card, or being set up there.
    pub fn holds(&self) -> bool {
        self.ready.is_some() || self.preparing.is_some()
    }

    /// Whether the card is being got ready ahead of a Rendered view
    /// ([`CardView::get_ahead`]).
    pub fn getting_ahead(&self) -> bool {
        !self.ahead && self.preparing.is_some()
    }

    /// Get the card ready for the view while something else shows, once a
    /// session: Tequila's engine there is the one chosen, and `scene` has
    /// stood still a moment (`still`). The first time a machine meets a
    /// version of Tequila the driver takes 8 s over the kernel on an idle
    /// laptop, and later the first of a session took seconds to find the
    /// card and the kernel again; this way they pass while the person looks
    /// around in Solid. The scene goes from the card a while after, as when
    /// the view is left; the card and its kernels stay.
    pub fn get_ahead(&mut self, scene: &Arc<SceneSnapshot>, context: &RenderContext, size: (usize, usize), devices: &Choice, still: bool) {
        if self.ahead || scene.instances.is_empty() || !(still || self.preparing.is_some()) {
            return;
        }
        self.state(scene, context, size, devices);
        #[cfg(test)]
        if self.ready.is_some() {
            VIEW_GOT_AHEAD.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        }
    }

    /// Let go of what the view holds on the card: a final render is
    /// starting, or the view has shown something else a while. A scene
    /// being set up finishes on its own and is let go of then.
    pub fn let_go(&mut self) {
        self.ready = None;
        self.ready_on = None;
        self.preparing = None;
        self.refused = None;
        self.kept = KeptPixels::new();
    }

    /// The samples each pixel of the view holds on the card, where the card
    /// holds the view's sums.
    pub fn samples(&self) -> Option<u32> {
        self.kept.samples()
    }

    /// How much of the view has settled, as the card last judged it, where
    /// the card holds the view's sums.
    pub fn settled(&self) -> Option<f32> {
        self.kept.settled()
    }

    /// Who draws a `width` by `height` frame of `scene` from `context`, the
    /// card `devices` chooses (Preferences › Rendering's view devices)
    /// getting ready for it if it is not yet.
    pub fn state(&mut self, scene: &Arc<SceneSnapshot>, context: &RenderContext, (width, height): (usize, usize), devices: &Choice) -> ViewCard {
        // Before the card is got ready from such a camera too: why it does not
        // draw would be kept for the scene, and this goes as the camera does.
        if let Some(found) = tequila_render_gpu::differences::of_the_eye(scene, &context.camera) {
            return ViewCard::Refused(said(&[found], &|_| "a material".to_string()));
        }
        if let Some((kept, why, room)) = &mut self.refused {
            if same(kept, scene) {
                let room_now = room.as_mut().is_some_and(|room| {
                    room.looked.elapsed() >= ROOM_AGAIN && {
                        room.looked = Instant::now();
                        view_free(&room.gpu).is_none_or(|free| free >= room.needs)
                    }
                });
                if !room_now {
                    return ViewCard::Refused(why.clone());
                }
            }
            self.refused = None;
        }
        if let Some((kept, renderer)) = &self.ready {
            if same(kept, scene) {
                // A frame larger than any there was room for: the view's
                // sums at 3840 x 2160 are 660 MB.
                if width * height > self.room_for {
                    let needs = memory::frame(width, height) + photon_bytes(context, width, height) + memory::LEFT_FREE;
                    if let Some(free) = view_free(&renderer.gpu).map(|free| free + self.kept.bytes()).filter(|&free| free < needs) {
                        return ViewCard::Refused(memory::said(needs, free));
                    }
                    self.room_for = width * height;
                }
                let found = tequila_render_gpu::differences::of_frame(renderer, &context.camera, &context.config, width, height);
                if !found.is_empty() {
                    return ViewCard::Refused(said(&found, &|_| "a material".to_string()));
                }
                // Caustic photons asked for since the card was ready: their
                // kernels are built beside the processor drawing, a few
                // seconds the first time on a machine.
                if let (Some(kernels), Some((_, cache))) = (renderer.photons_to_build(&settings(context), width, height, false), &self.ready_on) {
                    if let Some((since, _)) = self.building.as_ref().filter(|(_, thread)| !thread.is_finished()) {
                        return ViewCard::Preparing(since.elapsed());
                    }
                    match self.building.take().map_or(Ok(()), |(_, thread)| thread.join()) {
                        Ok(()) => {
                            let cache = cache.clone();
                            let thread = std::thread::Builder::new().name("tequila-card-caustics".into()).spawn(move || kernels.build(&cache)).expect("failed to spawn the thread that builds the card's caustics");
                            self.building = Some((Instant::now(), thread));
                            return ViewCard::Preparing(Duration::ZERO);
                        }
                        Err(why) => {
                            let why = failure("setting its caustics up", why);
                            self.refused = Some((Arc::downgrade(scene), why.clone(), None));
                            self.ready = None;
                            self.kept = KeptPixels::new();
                            return ViewCard::Refused(why);
                        }
                    }
                }
                // A camera that takes a part of the kernel no frame has yet.
                let looked = self.ready_on.as_ref().map_or(Ok(()), |(_, cache)| checked(renderer, cache, scene, context));
                if let Err(why) = looked {
                    self.refused = Some((Arc::downgrade(scene), why.clone(), None));
                    self.ready = None;
                    self.kept = KeptPixels::new();
                    return ViewCard::Refused(why);
                }
                return ViewCard::Draws;
            }
        }
        if let Some(preparing) = &self.preparing {
            if !preparing.thread.is_finished() {
                return ViewCard::Preparing(preparing.since.elapsed());
            }
            let preparing = self.preparing.take().expect("looked at above");
            let ours = same(&preparing.scene, scene);
            match preparing.thread.join().unwrap_or_else(|why| Err(failure("setting the scene up", why).into())) {
                // This scene's, or one since replaced, which this is an edit
                // of: a scene changed again and again, as a colour dragged
                // is, would else be set up from nothing each time the last
                // was ready.
                Ok((renderer, card, cache)) => {
                    self.ahead = true;
                    self.ready = Some((preparing.scene, renderer));
                    self.ready_on = Some((preparing.devices, cache));
                    self.room_for = 0;
                    self.card = card;
                    if ours {
                        return self.state(scene, context, (width, height), devices);
                    }
                }
                Err(NotReady { why, room }) if ours => {
                    self.ahead = true;
                    self.refused = Some((preparing.scene, why.clone(), room));
                    return ViewCard::Refused(why);
                }
                Err(_) => {}
            }
        }
        // Ready for another scene: this one is drawn from what that one has
        // on the card, at once or, where it takes more, set up beside the
        // processor; on another card, from nothing, what this one holds let
        // go of first so the two are never there at once.
        let before = match (self.ready.take(), &self.ready_on) {
            (Some((_, renderer)), Some((on, cache))) if on == devices => {
                self.kept.forget();
                match tequila_core::guard::catching(|| renderer.edited(scene, cache)) {
                    Ok(Ok(edited)) => {
                        self.ready = Some((Arc::downgrade(scene), edited));
                        #[cfg(test)]
                        VIEW_EDITED.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                        return self.state(scene, context, (width, height), devices);
                    }
                    Ok(Err(before)) => Some(before),
                    Err(why) => {
                        let why = failure("taking the edit up", why);
                        self.kept = KeptPixels::new();
                        self.refused = Some((Arc::downgrade(scene), why.clone(), None));
                        return ViewCard::Refused(why);
                    }
                }
            }
            _ => {
                self.kept = KeptPixels::new();
                None
            }
        };
        let (scene, context, devices) = (scene.clone(), context.clone(), devices.clone());
        let (weak, chosen) = (Arc::downgrade(&scene), devices.clone());
        // The view's sums stay where they are for the next scene.
        let kept = self.kept.bytes();
        let thread = std::thread::Builder::new()
            .name("tequila-card-view".into())
            .spawn(move || {
                #[cfg(test)]
                if let Some(wait) = *VIEW_SETUP_DELAY.lock().unwrap() {
                    std::thread::sleep(wait);
                }
                #[cfg(test)]
                while VIEW_SETUP_HELD.load(std::sync::atomic::Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                // For trying the processor drawing first and the card
                // taking over, where the card's kernels are long built: its
                // set-up takes this many seconds more.
                if let Some(seconds) = std::env::var("TEQUILA_CARD_VIEW_SLOW").ok().and_then(|s| s.parse::<f64>().ok()) {
                    std::thread::sleep(Duration::from_secs_f64(seconds.clamp(0.0, 3600.0)));
                }
                let begun = Instant::now();
                let wanted = card_for(&devices)?;
                let gpu = device(wanted)?;
                let opened = begun.elapsed().as_secs_f64();
                let found = tequila_render_gpu::differences::differences(&scene, &context.camera, &context.config, &gpu.device.limits(), width, height);
                if !found.is_empty() {
                    return Err(said(&found, &|_| "a material".to_string()).into());
                }
                // Room for the scene, in what is free and what the scene
                // before it holds; else the processor's until there is.
                let there = before.as_ref().filter(|before| before.gpu.device == gpu.device).map_or(0, |before| before.held()) + kept;
                gpu.wait();
                let short = tequila_core::guard::catching(|| view_free(&gpu).and_then(|free| memory::no_room(&gpu, &scene, width, height, photon_bytes(&context, width, height), free + there)))
                    .map_err(|why| failure("working out the room the scene takes", why))?;
                if let Some(short) = short {
                    drop(before);
                    return Err(NotReady { why: short.why, room: Some(Room { gpu, needs: short.needs, looked: Instant::now() }) });
                }
                let card = gpu.info.name.trim().to_string();
                let cache = KernelCache::new(kernels(), &gpu.info);
                let renderer = tequila_core::guard::catching(|| {
                    #[cfg(test)]
                    if VIEW_SETUP_FAILS.load(std::sync::atomic::Ordering::Acquire) {
                        panic!("the driver would not have it (a test's)");
                    }
                    match before {
                        Some(before) => GpuRenderer::after(before, gpu, &scene, &cache),
                        None => GpuRenderer::with_cache(gpu, &scene, &cache),
                    }
                })
                .map_err(|why| failure("setting the scene up", why))?;
                // Two samples of a small frame from the view's camera, so what
                // the first pass makes - the pipelines its frame needs, the
                // lanes - is made here, not on the render thread, and the
                // card's pace is known: a renderer starts at a row a
                // dispatch (`DISPATCH_SECONDS`), and its first pass of a
                // view at 1920 x 1080 was a thousand dispatches, 1.7 s.
                let settings = settings(&context);
                if let Some(kernels) = renderer.photons_to_build(&settings, width, height, false) {
                    tequila_core::guard::catching(|| kernels.build(&cache)).map_err(|why| failure("setting its caustics up", why))?;
                }
                checked(&renderer, &cache, &scene, &context)?;
                tequila_core::guard::catching(|| renderer.render_pass(&mut Framebuffer::new(512, 288), &settings, 2)).map_err(|why| failure("drawing its first pixels", why))?;
                eprintln!("Tequila: {card} ready for the Rendered view in {:.2} s (the card opened in {opened:.2} s)", begun.elapsed().as_secs_f64());
                Ok((renderer, card, cache))
            })
            .expect("failed to spawn the card's set-up thread");
        self.preparing = Some(Preparing { scene: weak, devices: chosen, since: Instant::now(), thread });
        ViewCard::Preparing(Duration::ZERO)
    }

    /// How many samples the next call of a view of `pixels` draws, each
    /// holding `held`, at most `most`: one while the view moves and for a size's
    /// first few, as the processor draws them, so the first picture comes
    /// after one; then as many as the card makes in about
    /// [`VIEW_CALL_SECONDS`].
    pub fn next_samples(&self, pixels: usize, held: u32, moving: bool, most: u32) -> u32 {
        if moving || held < 4 {
            return 1;
        }
        ((self.pace / pixels.max(1) as f64) as u32).clamp(1, VIEW_CALL_SAMPLES).min(most.max(1))
    }

    /// `samples` more samples into every pixel of the view, for `scene` from
    /// `context`, added to the sums the card keeps of the view (`docs/07`
    /// R4.6) - taken from `framebuffer` where `fresh` says it was changed
    /// elsewhere since - and brought back into it when `read_back`; where
    /// `settle`, with the processor's adaptive sampling, every pixel still
    /// sampling brought to the most any holds and `samples` more, and the
    /// settled left (`GpuRenderer::render_pass_settling`). Or why the card
    /// failed: `scene` is then the processor's to draw, and `framebuffer`
    /// is as the card last brought it back.
    #[allow(clippy::too_many_arguments)]
    pub fn render(&mut self, scene: &Arc<SceneSnapshot>, framebuffer: &mut Framebuffer, context: &RenderContext, samples: u32, fresh: bool, read_back: bool, settle: bool) -> Result<(), String> {
        let Some((kept_scene, renderer)) = self.ready.as_ref().filter(|(kept, _)| same(kept, scene)) else {
            return Err("the graphics card is not ready for this scene".to_string());
        };
        if fresh {
            self.kept.forget();
        }
        let settings = settings(context);
        let begun = Instant::now();
        #[cfg(test)]
        let fails = VIEW_FAILS.swap(false, std::sync::atomic::Ordering::AcqRel);
        let kept = &mut self.kept;
        let done = tequila_core::guard::catching(|| {
            #[cfg(test)]
            if fails {
                panic!("the graphics card was lost during the render (a test's)");
            }
            renderer.render_pass_kept(kept, framebuffer, &settings, samples, read_back, settle)
        });
        if let Err(why) = done {
            let why = failure("drawing the view", why);
            self.refused = Some((kept_scene.clone(), why.clone(), None));
            self.ready = None;
            self.kept = KeptPixels::new();
            return Err(why);
        }
        crate::profile::record(if read_back { "card: call, read back" } else { "card: call" }, begun.elapsed().as_secs_f64() * 1000.0);
        // Paced by the calls that bring nothing back, which take the time
        // their samples take.
        if !read_back && samples > 0 {
            let pixels = framebuffer.width * framebuffer.height;
            self.pace = paced(pixels, samples, begun.elapsed().as_secs_f64());
        }
        Ok(())
    }
}

/// A test's: how long the card takes to be set up for the view, on top of
/// its own time.
#[cfg(test)]
pub static VIEW_SETUP_DELAY: Mutex<Option<Duration>> = Mutex::new(None);

/// A test's: the card's set-up for the view waits while this is set, for
/// the test to say when the card takes over.
#[cfg(test)]
pub static VIEW_SETUP_HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A test's: setting a scene up on the card for the view fails while this is
/// set, as a driver that panics does.
#[cfg(test)]
pub static VIEW_SETUP_FAILS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A test's: how many times the card has been got ready while something else
/// than the Rendered view showed.
#[cfg(test)]
pub static VIEW_GOT_AHEAD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// A test's: how much of the view's card is free, whatever is; none at
/// `u64::MAX`.
#[cfg(test)]
pub static VIEW_FREE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);

/// A test's: how many edits the card took up at once, the view never
/// waiting on it.
#[cfg(test)]
pub static VIEW_EDITED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// A test's: the view's next call to the card fails as a lost card does.
#[cfg(test)]
pub static VIEW_FAILS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The pace a call of `samples` for each of `pixels` that took `seconds`
/// tells: the samples of a pixel made in [`VIEW_CALL_SECONDS`], at most
/// twice what the call drew and at least half of it, so one odd call does
/// not set it.
fn paced(pixels: usize, samples: u32, seconds: f64) -> f64 {
    let drew = pixels as f64 * samples as f64;
    (drew * VIEW_CALL_SECONDS / seconds.max(1e-4)).clamp(drew / 2.0, drew * 2.0)
}

/// Why the processor makes a picture the card would make otherwise, each
/// way said, `name` naming the materials.
fn said(differences: &[tequila_render_gpu::differences::Difference], name: &dyn Fn(usize) -> String) -> String {
    let said: Vec<String> = differences
        .iter()
        .map(|d| match d.material {
            Some(m) => format!("{}: {}", name(m), d.what),
            None => d.what.clone(),
        })
        .collect();
    format!("the graphics card can't make this picture as the processor does yet ({})", said.join("; "))
}

/// What a panic in the card's code says, as the reason the processor took
/// over.
fn failure(doing: &str, why: Box<dyn std::any::Any + Send>) -> String {
    let said = why
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| why.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "no reason given".to_string());
    // Taken by something else since it was asked for (`memory::no_room`).
    let lowered = said.to_ascii_lowercase();
    if lowered.contains("out of memory") || lowered.contains("not enough memory") {
        return format!("the graphics card ran out of memory {doing}");
    }
    format!("the graphics card failed {doing}: {said}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tequila_core::math::{vec3, Vec3};

    /// The processor's small picture, which a card's first is held to, has
    /// every sample in every pixel, as the card's has, with caustics too:
    /// those it draws a sample at a time, and would leave the settled pixels
    /// be.
    #[test]
    fn the_small_picture_takes_every_sample() {
        let scene = tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2);
        let config = tequila_render_core::settings::IntegratorConfig { caustics: true, adaptive_sampling_threshold: 0.5, ..tequila_render_core::settings::IntegratorConfig::product() };
        let context = RenderContext { camera: tequila_render_core::camera::Camera::look_at(vec3(2.0, 1.5, 3.0), vec3(0.0, 0.5, 0.0), Vec3::Y), config, ..Default::default() };
        let mut picture = Framebuffer::new(check::WIDTH, check::HEIGHT);
        on_processor(&scene, &context, &mut picture, check::SAMPLES);
        let short = picture.pixels().iter().filter(|p| p.samples != check::SAMPLES).count();
        assert_eq!(short, 0, "{short} pixels were left at fewer samples");
    }

    /// A final render the card's memory has no room for is not started on
    /// it, and the reason is what the render says; with room, it is.
    #[test]
    fn a_render_the_card_has_no_room_for_is_not_started() {
        if let Err(why) = card_here() {
            if std::env::var("TEQUILA_REQUIRE_RAY_QUERIES").is_ok_and(|v| v == "1") {
                panic!("TEQUILA_REQUIRE_RAY_QUERIES is set and {why}");
            }
            eprintln!("skipped: {why}");
            return;
        }
        let scene = tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2);
        // From above the floor, which the default camera lies in: a picture
        // from there is the processor's, whatever room there is.
        let context = RenderContext {
            camera: tequila_render_core::camera::Camera::look_at(vec3(2.0, 1.5, 3.0), vec3(0.0, 0.5, 0.0), Vec3::Y),
            config: tequila_render_core::settings::IntegratorConfig::product(),
            ..Default::default()
        };
        let with = |free: Option<u64>| CardPass::start_with(&scene, &context, (3840, 2160), None, &Choice::default(), &|_| "a material".to_string(), &|_| free).map(|_| ());
        assert_eq!(with(Some(1 << 40)), Ok(()));
        assert_eq!(with(None), Ok(()), "a card that does not say what is free is tried");
        let why = with(Some(512 << 20)).expect_err("half a gigabyte for a picture that needs more");
        assert!(why.contains("graphics card's memory, and 0.5 GB is free"), "{why}");
        // Its passes take room too, more at this size than the picture.
        let set = AovSet::standard_for(&scene);
        let with = |set: Option<&AovSet>, free| CardPass::start_with(&scene, &context, (2560, 1440), set, &Choice::default(), &|_| "a material".to_string(), &|_| Some(free)).map(|_| ());
        assert_eq!(with(None, 1 << 30), Ok(()));
        let why = with(Some(&set), 1 << 30).expect_err("a gigabyte for a picture and passes that need more");
        assert!(why.contains("graphics card's memory, and 1.0 GB is free"), "{why}");
        assert_eq!(with(Some(&set), 1 << 40), Ok(()));
    }

    /// A camera exactly in a floor is the processor's, and says so: what its
    /// rays meet at no distance at all is each ray tracer's rounding to say.
    /// It is no word on the card, which draws the same scene from above and
    /// was turned away from it for good, on a card not tried yet
    /// (2027-01-02), and is the processor's again once the card draws it.
    #[test]
    fn a_camera_in_a_floor_does_not_turn_the_card_away() {
        if let Err(why) = card_here() {
            if std::env::var("TEQUILA_REQUIRE_RAY_QUERIES").is_ok_and(|v| v == "1") {
                panic!("TEQUILA_REQUIRE_RAY_QUERIES is set and {why}");
            }
            eprintln!("skipped: {why}");
            return;
        }
        let scene = tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2);
        let from = |height: f32| {
            let camera = tequila_render_core::camera::Camera::look_at(vec3(0.3, height, 4.0), vec3(0.0, 0.8, 0.0), Vec3::Y);
            let context = RenderContext { camera, config: tequila_render_core::settings::IntegratorConfig::product(), ..Default::default() };
            CardPass::start(&scene, &context, (96, 64), None, &Choice::default(), &|_| "a material".to_string()).map(|_| ())
        };
        let why = from(0.0).expect_err("the card's picture from in the floor is not the processor's");
        assert!(why.contains("the camera is exactly in a surface"), "{why}");
        assert_eq!(from(1e-3), Ok(()), "a thousandth above it the card draws");
        assert_eq!(from(0.0), Err(why), "and never from in it");
    }

    /// A card says what a scene's structures take before any buffer of them is
    /// made, as `memory` asks it: wgpu's Metal side unwrapped the buffers it
    /// was not given, and no scene was set up on a Mac's card (2027-01-02).
    #[test]
    fn a_card_sizes_structures_there_are_no_buffers_of() {
        if let Err(why) = card_here() {
            if std::env::var("TEQUILA_REQUIRE_RAY_QUERIES").is_ok_and(|v| v == "1") {
                panic!("TEQUILA_REQUIRE_RAY_QUERIES is set and {why}");
            }
            eprintln!("skipped: {why}");
            return;
        }
        let gpu = device(None).expect("the card opens");
        // A cube, and a mesh of 60 000 triangles.
        let (meshes, few) = memory::structures(&gpu.device, &[(24, 36), (30_000, 180_000)], 1);
        let (_, many) = memory::structures(&gpu.device, &[], 1000);
        eprintln!("{}: {meshes:?}, over 1 part {few:?}, over 1000 {many:?}", gpu.info.name);
        assert!(meshes[0].structure > 0 && few.structure > 0);
        assert!(meshes[1].structure > 100 * meshes[0].structure, "{meshes:?}");
        assert!(many.structure > few.structure, "{few:?}, {many:?}");
        // Ten to a thousand bytes a triangle: a size, not a number out of the air.
        assert!((600_000..60_000_000).contains(&meshes[1].structure), "{meshes:?}");
    }

    /// A driver that fails as it is asked what a scene takes is a reason the
    /// processor renders, as one that fails on the scene is, not the end of
    /// the thread that renders.
    #[test]
    fn a_card_that_fails_over_the_room_is_a_reason_not_a_panic() {
        if let Err(why) = card_here() {
            eprintln!("skipped: {why}");
            return;
        }
        let scene = tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2);
        // From above the floor, which the default camera lies in.
        let context = RenderContext {
            camera: tequila_render_core::camera::Camera::look_at(vec3(2.0, 1.5, 3.0), vec3(0.0, 0.5, 0.0), Vec3::Y),
            config: tequila_render_core::settings::IntegratorConfig::product(),
            ..Default::default()
        };
        let why = CardPass::start_with(&scene, &context, (96, 64), None, &Choice::default(), &|_| "a material".to_string(), &|_| panic!("the driver would not say")).map(|_| ()).expect_err("the driver failed");
        assert_eq!(why, "the graphics card failed working out the room the scene takes: the driver would not say");
    }

    /// A view's call takes about as long at every size it goes up through:
    /// the pace of a small one, 16 samples in 40 ms, is a sample a call at
    /// 16 times the pixels, not 16.
    #[test]
    fn a_views_calls_keep_their_time_as_it_grows() {
        let (small, whole) = (480 * 270, 1920 * 1080);
        let mut view = CardView::new();
        assert_eq!(view.next_samples(small, 8, false, 100), 1, "nothing timed yet");
        view.pace = paced(small, 16, VIEW_CALL_SECONDS);
        assert_eq!(view.next_samples(small, 8, false, 100), 16);
        assert_eq!(view.next_samples(small, 8, false, 5), 5);
        assert_eq!(view.next_samples(small, 8, true, 100), 1);
        assert_eq!(view.next_samples(small, 2, false, 100), 1);
        assert_eq!(view.next_samples(whole, 8, false, 100), 1);
        assert_eq!(paced(small, 4, 1e-9), 8.0 * small as f64, "twice at the most");
        assert_eq!(paced(small, 4, 10.0), 2.0 * small as f64, "half at the least");
    }

    /// Memory that runs out all the same is said in words.
    #[test]
    fn a_card_out_of_memory_says_so() {
        for said in ["wgpu error: Out of Memory", "Error in create_buffer: Not enough memory left."] {
            assert_eq!(failure("setting the scene up", Box::new(said.to_string())), "the graphics card ran out of memory setting the scene up");
        }
        assert_eq!(failure("drawing", Box::new("lost".to_string())), "the graphics card failed drawing: lost");
    }
}
