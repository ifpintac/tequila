//! Tequila's renderer on the graphics card, in the application (`docs/07`
//! R4): final renders so far (R4.2). The card makes the processor's
//! picture. A render it would make otherwise
//! (`tequila_render_gpu::differences`), and one where there is no card it
//! can use, the processor makes instead, and says why. A card that fails
//! partway leaves the samples it made, and the processor goes on from them:
//! both draw each pixel's samples in the same order (`docs/07` D7), so the
//! picture is the one either would have made alone.

use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use tequila_render_core::devices::{Choice, PROCESSOR};
use tequila_render_core::framebuffer::Framebuffer;
use tequila_render_core::scene::SceneSnapshot;
use tequila_render_cpu::RenderContext;
use tequila_render_gpu::transport::{FrameSettings, GpuRenderer};
use tequila_render_gpu::variants::KernelCache;
use tequila_render_gpu::{GpuDevice, Needs};

/// The card Tequila's renderer would use here, by name, or why there is
/// none: asked once, since listing the cards wakes their driver.
pub fn card_here() -> &'static Result<String, String> {
    static HERE: OnceLock<Result<String, String>> = OnceLock::new();
    HERE.get_or_init(|| {
        let adapters = tequila_core::guard::catching(|| tequila_render_gpu::device::adapters(Needs::RayQueries))
            .map_err(|_| "the graphics driver failed while its cards were listed".to_string())?;
        if let Some(card) = adapters.iter().find(|a| a.refused.is_none()) {
            return Ok(card.name.clone());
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
    let Some(card) = catalogue.card(key) else {
        return Err(format!("{} was chosen, and isn't in this computer now", tequila_render_core::devices::name_in(key)));
    };
    let ordinal = catalogue.cards.iter().take_while(|c| c.key != card.key).filter(|c| c.name == card.name).count();
    Ok(Some((card.name.clone(), ordinal)))
}

/// The card, kept from one render to the next, and which card was asked
/// for: opening one takes a moment, and its driver keeps what it has built.
/// Opened again when it was lost or another is chosen.
static KEPT: Mutex<Option<(Option<(String, usize)>, GpuDevice)>> = Mutex::new(None);

fn device(wanted: Option<(String, usize)>) -> Result<GpuDevice, String> {
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((which, gpu)) = kept.as_ref() {
        if *which == wanted && !gpu.is_lost() {
            return Ok(gpu.clone());
        }
    }
    let gpu = tequila_core::guard::catching(|| GpuDevice::on(Needs::RayQueries, wanted.as_ref().map(|(name, n)| (name.as_str(), *n))))
        .map_err(|why| failure("opening it", why))??;
    *kept = Some((wanted, gpu.clone()));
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
/// second, long enough that bringing each pixel's sums back and forth costs
/// little next to the rendering: 0.07 s a call at 1920 x 1080 on the
/// laptop's RTX 4070 (`tests/speed.rs`' `what_a_call_costs`), so 7% here,
/// where calls of a third of a second, the first rule's, gave it a quarter.
const CALL_SECONDS: f64 = 1.0;

/// The most samples one call renders.
const CALL_SAMPLES: u32 = 256;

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
}

impl CardPass {
    /// `scene` set up on the card for a `width` by `height` render from
    /// `context` on the card `choice` takes, or why the processor renders it
    /// instead: no card it can use, one the person chose that is not here,
    /// or a picture the card would make otherwise than the processor (each
    /// way, `name` naming the materials).
    pub fn start(scene: &SceneSnapshot, context: &RenderContext, (width, height): (usize, usize), choice: &Choice, name: &dyn Fn(usize) -> String) -> Result<CardPass, String> {
        let wanted = card_for(choice)?;
        let gpu = device(wanted)?;
        let differences = tequila_render_gpu::differences::differences(scene, &context.camera, &context.config, &gpu.device.limits(), width, height);
        if !differences.is_empty() {
            let said: Vec<String> = differences
                .iter()
                .map(|d| match d.material {
                    Some(m) => format!("{}: {}", name(m), d.what),
                    None => d.what.clone(),
                })
                .collect();
            return Err(format!("the graphics card can't make this picture as the processor does yet ({})", said.join("; ")));
        }
        let card = gpu.info.name.trim().to_string();
        let cache = KernelCache::new(kernels(), &gpu.info);
        let renderer = tequila_core::guard::catching(|| GpuRenderer::with_cache(gpu, scene, &cache)).map_err(|why| failure("setting the scene up", why))?;
        let settings = FrameSettings {
            camera: context.camera,
            config: context.config.clone(),
            scene_seed: context.scene_seed,
            reject_fireflies: context.reject_fireflies,
            clamp_direct: context.clamp_direct,
            clamp_indirect: context.clamp_indirect,
        };
        Ok(CardPass { renderer, settings, batch: 1, card, calls: 0, seconds: 0.0 })
    }

    /// What the card has done, for the log: "256 samples in 15.9 s, 20
    /// calls".
    pub fn said(&self, samples: u32) -> String {
        format!("{samples} samples in {:.2} s, {} calls", self.seconds, self.calls)
    }

    /// Up to `most` more samples into every pixel of `framebuffer`, which
    /// only the card and the processor's same-ordered samples have filled;
    /// how many, or why the card failed, with `framebuffer` left as it was
    /// for the processor to go on from (the card writes its pixels back
    /// only once a call has finished).
    pub fn render(&mut self, framebuffer: &mut Framebuffer, most: u32) -> Result<u32, String> {
        let samples = self.batch.min(most).max(1);
        let begun = Instant::now();
        let (renderer, settings) = (&self.renderer, &self.settings);
        tequila_core::guard::catching(|| renderer.render_pass(framebuffer, settings, samples)).map_err(|why| failure("rendering", why))?;
        let seconds = begun.elapsed().as_secs_f64();
        self.calls += 1;
        self.seconds += seconds;
        // Aimed at CALL_SECONDS by this call's pace, at most twice or half
        // the last.
        let wanted = (samples as f64 * CALL_SECONDS / seconds.max(1e-3)) as u32;
        self.batch = wanted.clamp((self.batch / 2).max(1), self.batch * 2).clamp(1, CALL_SAMPLES);
        Ok(samples)
    }
}

/// What a panic in the card's code says, as the reason the processor took
/// over.
fn failure(doing: &str, why: Box<dyn std::any::Any + Send>) -> String {
    let said = why
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| why.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "no reason given".to_string());
    format!("the graphics card failed {doing}: {said}")
}
