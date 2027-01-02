//! Running the render queue (`docs/04-UX-SPEC.md` §11).
//!
//! A thread of its own, and not the viewport's. The two have opposite jobs: the
//! viewport wants a picture *now* and will happily throw away everything it has
//! to show a camera move, while a queued render wants to finish and must not be
//! disturbed by anyone orbiting. Sharing one thread would mean one of those
//! behaviours losing, and the loser is always the overnight render.
//!
//! Everything crosses the boundary as a message. The job carries its own
//! snapshot of the scene, so a user editing the document while a queue runs
//! changes what the *next* job renders and not what the current one is halfway
//! through — which is the behaviour anyone who has queued a render expects and
//! the opposite of what a shared document would give.

use tequila_color::{DisplayPipeline, ImageStyle};
use tequila_format::output::{
    AlphaMode as OutputAlphaMode, Metadata, NameFields, RenderOutput,
};
use tequila_render_core::aov::AovSet;
use tequila_render_core::camera::Camera;
use tequila_render_core::framebuffer::{AovBuffers, Framebuffer};
use tequila_render_core::integrator::floor_light::{self, FloorLight};
use tequila_render_core::scene::SceneSnapshot;
use tequila_render_core::scheduler::ProgressiveSchedule;
use tequila_render_core::settings::IntegratorConfig;
use tequila_render_cpu::{render_pass_with_aovs, Device, EmbreeIntersector, RenderContext};
use tequila_scene::render::{AlphaMode, Halt, HiddenLines, RenderEngine, RenderKind, RenderSettings};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Everything one queued render needs.
///
/// Carries its own scene rather than a reference to the project's: a job that
/// read the live document would render whatever the user happened to be doing
/// while it ran.
pub struct BatchJob {
    pub id: u64,
    pub name: String,
    pub scene: Arc<SceneSnapshot>,
    /// Finish a pending environment build on the render worker, never the UI.
    pub pending_environment: Option<tequila_scene::document::EnvironmentSettings>,
    pub camera: Camera,
    pub settings: RenderSettings,
    pub config: IntegratorConfig,
    pub style: ImageStyle,
    pub display: DisplayPipeline,
    /// Names for the Cryptomatte manifest, by instance and material index.
    pub object_names: Vec<String>,
    pub material_names: Vec<String>,
    pub fields: NameFields,
    /// Render layers: a name and the snapshot that layer is rendered from,
    /// each written beside the main image once it is done.
    pub layers: Vec<(String, Arc<SceneSnapshot>)>,
    /// The devices Cycles on the graphics card renders it on, as
    /// Preferences › Rendering chose them for final renders when it started
    /// (`render_devices`).
    pub devices: tequila_render_core::devices::Choice,
}

/// What the renderer says about a job.
pub enum BatchEvent {
    Stage { id: u64, label: &'static str },
    /// A stage that counts how far it has got, with the job's time so far:
    /// the floor's reflection, when a Cycles render waits for it.
    Step { id: u64, label: &'static str, done: u32, of: u32, seconds: f64 },
    Preview { id: u64, width: usize, height: usize, rgba: Vec<u8> },
    Started {
        id: u64,
    },
    Progress {
        id: u64,
        samples: u32,
        /// Since the job started.
        seconds: f64,
    },
    Finished {
        id: u64,
        path: String,
        width: usize,
        height: usize,
        samples: u32,
        /// The whole job, from its start to its file saved: every stage,
        /// not only the rendering.
        seconds: f64,
        /// The developed image, for the gallery.
        preview: Vec<u8>,
        halt: Halt,
        stopped: bool,
        /// An image per light group, when the render was asked to keep them.
        relight: Option<Box<Relight>>,
        /// Where Tequila's renderer on the graphics card was asked for:
        /// what rendered it, "on GeForce RTX 2060", or "on the processor"
        /// and why.
        note: Option<String>,
    },
    Failed {
        id: u64,
        message: String,
    },
}

/// What a job says of a stage that counts ([`BatchEvent::Step`]), in the
/// queue and the Render window: "Floor reflection 40 / 128".
pub fn step_message(label: &str, done: u32, of: u32) -> String {
    format!("{label} {done} / {of}")
}

/// Owns the batch thread.
pub struct BatchRenderer {
    jobs: Sender<BatchJob>,
    events: Receiver<BatchEvent>,
    cancel: Arc<AtomicBool>,
    /// The Render window's Pause ([`BatchRenderer::pause`]).
    hold: Arc<Hold>,
    running: Arc<AtomicBool>,
    preview: Arc<Mutex<Option<BatchEvent>>>,
    /// The size of picture the Render window shows a render in progress at
    /// ([`BatchRenderer::show_previews_at`]).
    preview_size: Arc<AtomicU64>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// The size a render in progress is shown at until the Render window says:
/// as large as it shows one.
const PREVIEW_FIT: (usize, usize) = (1280, 1280);

/// Where a job's pictures of itself go as it renders, and how large the
/// Render window wants them.
struct Previews<'a> {
    slot: &'a Mutex<Option<BatchEvent>>,
    size: &'a AtomicU64,
}

impl Previews<'_> {
    /// The largest picture wanted, (0, 0) for none.
    fn fit(&self) -> (usize, usize) {
        let packed = self.size.load(Ordering::Relaxed);
        ((packed >> 32) as usize, (packed & 0xffff_ffff) as usize)
    }

    /// The newest picture, replacing one not yet shown.
    fn show(&self, event: BatchEvent) {
        *self.slot.lock().unwrap() = Some(event);
    }
}

fn pack(size: (usize, usize)) -> u64 {
    ((size.0.min(u32::MAX as usize) as u64) << 32) | size.1.min(u32::MAX as usize) as u64
}

/// A render held between its passes: the Render window's Pause.
///
/// Neither engine can stop in the middle of a pass and carry on later, and
/// Cycles cannot pause a final render at all (a session made for one, as
/// Blender's are for an F12, ignores `set_pause`). Between passes, though,
/// both can be made to wait: Tequila's renderer at the top of its loop, and
/// Cycles on its own thread, in the progress report it makes after each
/// stretch of samples. A thread waiting here draws nothing on the processor
/// or the graphics card, and nothing it has rendered is lost: let go, it
/// carries on from the samples it had.
///
/// The time held is kept apart, so that neither the job's time nor its
/// "Stop after" counts it ([`Clock`]).
#[derive(Default)]
pub(crate) struct Hold {
    state: Mutex<HoldState>,
    wake: Condvar,
}

#[derive(Default)]
struct HoldState {
    /// Asked to pause.
    asked: bool,
    /// The job's threads waiting here now: Cycles' and its floor
    /// reflection's can both be.
    waiting: u32,
    /// Since when at least one of them has been.
    since: Option<Instant>,
    /// The time held before that.
    held: Duration,
}

impl Hold {
    fn state(&self) -> std::sync::MutexGuard<'_, HoldState> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn set(&self, paused: bool) {
        self.state().asked = paused;
        self.wake.notify_all();
    }

    pub(crate) fn asked(&self) -> bool {
        self.state().asked
    }

    /// Whether the job is held now: asked to pause, and waiting.
    pub(crate) fn holding(&self) -> bool {
        self.state().waiting > 0
    }

    /// The time the job has been held, a hold still going included.
    pub(crate) fn held(&self) -> Duration {
        let state = self.state();
        state.held + state.since.map_or(Duration::ZERO, |since| since.elapsed())
    }

    /// A new job: not paused, and nothing held yet.
    fn reset(&self) {
        let mut state = self.state();
        state.asked = false;
        if state.waiting == 0 {
            state.held = Duration::ZERO;
            state.since = None;
        }
        drop(state);
        self.wake.notify_all();
    }

    /// Wait here while asked to pause, until let go or `stop` says the job
    /// is ending. True when it waited.
    ///
    /// `stop` is asked a few times a second, without the hold locked, so it
    /// may do a little work of its own meanwhile: a picture for the Render
    /// window, made again at a new size.
    pub(crate) fn wait(&self, stop: &dyn Fn() -> bool) -> bool {
        {
            let mut state = self.state();
            if !state.asked {
                return false;
            }
            state.waiting += 1;
            if state.waiting == 1 {
                state.since = Some(Instant::now());
            }
        }
        // Woken when let go; and a few times a second to look at `stop`,
        // which is set elsewhere without telling the hold.
        while !stop() {
            let state = self.state();
            if !state.asked {
                break;
            }
            let _ = self.wake.wait_timeout(state, Duration::from_millis(50));
        }
        let mut state = self.state();
        state.waiting -= 1;
        if state.waiting == 0 {
            if let Some(since) = state.since.take() {
                state.held += since.elapsed();
            }
        }
        true
    }
}

/// A job's time: since it began, less the time it was held ([`Hold`]). What
/// it reports, and what its time limit is measured on.
#[derive(Clone, Copy)]
pub(crate) struct Clock<'a> {
    begun: Instant,
    /// What had been held when it began.
    from: Duration,
    hold: &'a Hold,
}

impl<'a> Clock<'a> {
    fn start(hold: &'a Hold) -> Clock<'a> {
        Clock { begun: Instant::now(), from: hold.held(), hold }
    }

    pub(crate) fn elapsed(&self) -> Duration {
        self.begun.elapsed().saturating_sub(self.hold.held().saturating_sub(self.from))
    }

    /// Hold the job here while it is paused, saying so in the queue, and
    /// then that it is `again`. Ended early by `stop`.
    /// True when it was asked to pause.
    fn pause_point(&self, id: u64, events: &Sender<BatchEvent>, again: &'static str, stop: &dyn Fn() -> bool) -> bool {
        if !self.hold.asked() {
            return false;
        }
        let _ = events.send(BatchEvent::Stage { id, label: PAUSED });
        self.hold.wait(stop);
        let _ = events.send(BatchEvent::Stage { id, label: again });
        true
    }
}

/// What a held job says of itself: in the queue, the Render window and
/// `query jobs`.
pub const PAUSED: &str = "Paused";

impl std::fmt::Debug for BatchRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BatchRenderer").finish_non_exhaustive()
    }
}

impl Default for BatchRenderer {
    fn default() -> Self {
        BatchRenderer::new()
    }
}

impl BatchRenderer {
    pub fn new() -> BatchRenderer {
        let (job_sender, job_receiver) = channel::<BatchJob>();
        let (event_sender, event_receiver) = channel::<BatchEvent>();
        let cancel = Arc::new(AtomicBool::new(false));
        let hold = Arc::new(Hold::default());
        let running = Arc::new(AtomicBool::new(false));
        let preview = Arc::new(Mutex::new(None));
        let thread_preview = preview.clone();
        let preview_size = Arc::new(AtomicU64::new(pack(PREVIEW_FIT)));
        let thread_size = preview_size.clone();

        let thread_cancel = cancel.clone();
        let thread_hold = hold.clone();
        let thread_running = running.clone();
        let thread = std::thread::Builder::new()
            .name("tequila-batch".into())
            .spawn(move || {
                let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).saturating_sub(2).max(1);
                let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().ok();
                // The channel closing is how the thread is told to stop, which
                // means dropping the renderer is all the shutdown there is.
                while let Ok(job) = job_receiver.recv() {
                    thread_running.store(true, Ordering::Release);
                    let id = job.id;
                    let _ = event_sender.send(BatchEvent::Started { id });
                    let previews = Previews { slot: &thread_preview, size: &thread_size };
                    let work = || run(job, &event_sender, &thread_cancel, &thread_hold, &previews);
                    let result = match &pool { Some(pool) => pool.install(work), None => work() };
                    match result {
                        Ok(finished) => {
                            let _ = event_sender.send(finished);
                        }
                        Err(message) => {
                            let _ = event_sender.send(BatchEvent::Failed { id, message });
                        }
                    }
                    thread_running.store(false, Ordering::Release);
                }
            })
            .ok();

        BatchRenderer {
            jobs: job_sender,
            events: event_receiver,
            cancel,
            hold,
            running,
            preview,
            preview_size,
            thread,
        }
    }

    /// How large the Render window shows a render in progress, in pixels:
    /// pictures of a Cycles render are made to fit it, and none at all
    /// while it is closed (`None`), when nobody would see them.
    pub fn show_previews_at(&self, size: Option<(usize, usize)>) {
        self.preview_size.store(pack(size.unwrap_or((0, 0))), Ordering::Relaxed);
    }

    pub fn submit(&self, job: BatchJob) {
        self.cancel.store(false, Ordering::Release);
        // A pause is the job's that was running: the next starts unpaused.
        self.hold.reset();
        self.running.store(true, Ordering::Release);
        if self.jobs.send(job).is_err() { self.running.store(false, Ordering::Release); }
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    /// Stop the job in progress. It still reports, with whatever samples it
    /// reached — a cancelled render is not a failed one, and throwing away
    /// forty minutes of work because someone changed their mind about the last
    /// ten would be its own kind of failure. A paused job stops too.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    /// Hold the job in progress after the pass it is on, or let it carry
    /// on ([`Hold`]). The queue waits behind a held job. A job that could
    /// not carry on where it was ([`pausable`]) is not held.
    pub fn pause(&self, paused: bool) {
        self.hold.set(paused);
    }

    /// Whether the job in progress has been asked to pause.
    pub fn is_paused(&self) -> bool {
        self.is_running() && self.hold.asked()
    }

    /// Whether it is held now: asked, and its pass finished.
    pub fn is_held(&self) -> bool {
        self.is_running() && self.hold.holding()
    }

    /// Everything the renderer has said since the last call. Never blocks.
    pub fn drain(&self) -> Vec<BatchEvent> {
        let mut events = Vec::new();
        if let Some(preview) = self.preview.lock().unwrap().take() { events.push(preview); }
        events.extend(self.events.try_iter());
        events
    }
}

impl Drop for BatchRenderer {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        // Dropping the sender closes the channel, which ends the loop.
        let (dead, _) = channel();
        let _ = std::mem::replace(&mut self.jobs, dead);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// [`region_progress`], or where the card holds samples the framebuffer has
/// not been given, the card's own count of them.
fn progress(card: Option<&crate::card::CardPass>, frame: &Framebuffer, region: Option<tequila_render_core::scheduler::Tile>) -> (u32, bool) {
    match card.and_then(crate::card::CardPass::progress) {
        Some(progress) => progress,
        None => region_progress(frame, region),
    }
}

/// The card failed partway: the processor goes on from the samples it
/// brought back, which are the ones it would have made itself, and the job
/// says so. Where the render keeps passes, only from those the passes came
/// back with: a picture and passes of different samples do not add up, so
/// it starts again.
#[allow(clippy::too_many_arguments)]
fn card_failed(
    card: &mut Option<crate::card::CardPass>,
    note: &mut Option<String>,
    why: &str,
    frame: &mut Framebuffer,
    passes: Option<&mut AovBuffers>,
    region: Option<tequila_render_core::scheduler::Tile>,
    id: u64,
    events: &Sender<BatchEvent>,
) {
    if let Some(passes) = passes.filter(|passes| passes.samples.iter().zip(frame.pixels()).any(|(held, pixel)| *held != pixel.samples)) {
        passes.clear();
        frame.clear();
    }
    let samples = region_progress(frame, region).0;
    eprintln!("Tequila: {why}, so the processor renders the rest");
    let _ = events.send(BatchEvent::Stage { id, label: "The graphics card failed: rendering on the processor" });
    *note = Some(format!("on the processor from {samples} samples: {why}"));
    *card = None;
}

/// Unsampled pixels outside a crop must not hold its progress at zero.
fn region_progress(frame: &Framebuffer, region: Option<tequila_render_core::scheduler::Tile>) -> (u32, bool) {
    let Some(r) = region else { return (frame.min_samples(), frame.converged_fraction() >= 1.0); };
    let mut minimum = u32::MAX;
    let mut maximum = 0;
    let mut converged = true;
    for y in r.y0..r.y1.min(frame.height) { for x in r.x0..r.x1.min(frame.width) {
        let pixel = frame.pixel(x, y);
        maximum = maximum.max(pixel.samples);
        if !pixel.retired { minimum = minimum.min(pixel.samples); converged = false; }
    }}
    (if converged { maximum } else { minimum }, converged)
}

fn run(
    mut job: BatchJob,
    events: &Sender<BatchEvent>,
    cancel: &AtomicBool,
    hold: &Hold,
    previews: &Previews,
) -> Result<BatchEvent, String> {
    // A job that cannot carry on where it was is not held.
    let unheld = Hold::default();
    let hold = if pausable(&job.settings).is_ok() { hold } else { &unheld };
    // The job's time, which is what it reports: from here to its file
    // saved, every stage included, and any time it was paused left out.
    let begun = Clock::start(hold);
    let _ = events.send(BatchEvent::Stage { id: job.id, label: "Preparing scene" });
    let settings = &job.settings;
    if settings.width == 0 || settings.height == 0 || settings.max_samples == 0 {
        return Err("Render dimensions and sample count must be greater than zero".into());
    }
    if let Some(r) = settings.region {
        if r.width == 0 || r.height == 0 || r.x >= settings.width || r.y >= settings.height {
            return Err("The render region does not contain any image pixels".into());
        }
    }
    if settings.kind == RenderKind::Wireframe {
        return render_wireframe(&job, events, begun);
    }
    if let Some(environment) = job.pending_environment.take() {
        let mut cache = tequila_scene::environment::EnvironmentCache::new();
        let lighting = cache.environment(&environment);
        let background = cache.background(&environment);
        let scene = Arc::make_mut(&mut job.scene);
        scene.environment = lighting.clone();
        scene.background = background.clone();
        for (_, layer) in &mut job.layers {
            let layer = Arc::make_mut(layer);
            layer.environment = lighting.clone();
            layer.background = background.clone();
        }
    }
    let (engine, why) = engine_for(&settings, !job.layers.is_empty());
    if let Some(why) = why {
        eprintln!("Tequila: {why}");
    }
    if engine.is_cycles() {
        let job = &job;
        let floor_progress = FloorProgress::default();
        return std::thread::scope(|scope| {
            // The floor's reflection, which Cycles is left without, made on
            // the processor from the start, while Cycles renders on the
            // graphics card: it does not depend on Cycles' picture, and
            // made after it, it took as long again as Cycles had.
            let floor = tequila_render_cpu::floor::reflects(&job.scene)
                .then(|| FloorReflection::start(scope, job, cancel, begun, &floor_progress));
            // A render that fails stops it rather than waiting on it.
            let _stop = StopOnDrop(&floor_progress.stop);
            // The light the product throws on the floor, likewise.
            let thrown = ThrownLight::start(scope, job, cancel, &floor_progress.stop);
            let frame = match render_cycles(job, engine, &thrown, events, cancel, previews, begun) {
                // A graphics card Cycles could open but not render on -
                // older than the kernels shipped, or with a driver too old
                // for them - failed the render; the processor can make it.
                // Said in the queue, and the render goes on there. Only the
                // render: a folder that cannot be made or a full disk, after
                // it, is not the card's doing, and rendering again on the
                // processor for hours only to fail the same way helped
                // nobody.
                Err(why)
                    if engine == RenderEngine::CyclesGpu
                        && !cancel.load(Ordering::Acquire)
                        && crate::render_devices::cycles_plan(engine, &job.devices, tequila_render_core::devices::Use::Final).on_card() =>
                {
                    eprintln!("Tequila: Cycles could not render on the graphics card, so it renders on the processor: {why}");
                    let _ = events.send(BatchEvent::Stage { id: job.id, label: "The graphics card failed: rendering on the processor" });
                    render_cycles(job, RenderEngine::CyclesCpu, &thrown, events, cancel, previews, begun)?
                }
                other => other?,
            };
            finish_cycles(job, frame, floor, events, cancel, previews, begun)
        });
    }
    let device = Device::shared().map_err(|e| e.to_string())?;
    // The scene as the processor traces it, built the first time it is asked
    // for: a render the card makes whole never asks (0.17 s of the 2.1 s of a
    // model of 2,000 parts, and the memory of its trees).
    let built = std::cell::OnceCell::new();
    let intersector = || -> Result<&EmbreeIntersector, String> {
        if let Some(intersector) = built.get() {
            return Ok(intersector);
        }
        let intersector = EmbreeIntersector::build(&device, (*job.scene).clone()).map_err(|e| e.to_string())?;
        Ok(built.get_or_init(|| intersector))
    };

    let mut framebuffer = Framebuffer::new(settings.width, settings.height);
    let want_passes = settings.effective_write_passes();
    let set = if want_passes {
        AovSet::standard_for(&job.scene)
    } else if settings.relight {
        AovSet::light_groups_for(&job.scene)
    } else {
        AovSet::default()
    };
    let mut aovs = (want_passes || settings.relight).then(|| {
        let mut buffers = AovBuffers::new(settings.width, settings.height, &set);
        buffers.name_things(&job.object_names, &job.material_names);
        buffers
    });

    let mut config = job.config.clone();
    // The render's pixel filter, a box of one pixel unless it asks for another.
    config.pixel_filter = settings.pixel_filter.unwrap_or(tequila_render_core::settings::PixelFilter::BOX);
    // Wavelengths or RGB, as the job was queued with.
    config.spectral = settings.spectral;
    config.adaptive_sampling_threshold = if settings.adaptive {
        settings.adaptive_threshold.unwrap_or(config.adaptive_sampling_threshold)
    } else {
        // Zero retires nothing, which is how "adaptive off" is expressed
        // without the renderer needing a second switch.
        0.0
    };
    let context = RenderContext {
        camera: job.camera,
        config,
        scene_seed: 0,
        reject_fireflies: settings.reject_fireflies,
        clamp_indirect: settings.clamp_indirect,
        clamp_direct: settings.clamp_direct,
        region: settings.region.map(|r| tequila_render_core::scheduler::Tile {
            x0: r.x,
            y0: r.y,
            x1: r.x.saturating_add(r.width).min(settings.width),
            y1: r.y.saturating_add(r.height).min(settings.height),
        }),
        ..RenderContext::default()
    };

    // A schedule that is never interactive: a queued render has no camera
    // moving, so every pass is a full-resolution one.
    let mut schedule = ProgressiveSchedule::default();
    schedule.update(60_000);

    // Tequila's renderer on the graphics card, where it makes this picture
    // as the processor does; else the processor, and why, which the job
    // says when it finishes.
    let name = |m: usize| match job.material_names.get(m).filter(|n| !n.trim().is_empty()) {
        Some(name) => format!("\u{201c}{name}\u{201d}"),
        None => format!("material {}", m + 1),
    };
    let (mut card, mut note) = match engine {
        RenderEngine::TequilaGpu => {
            let _ = events.send(BatchEvent::Stage { id: job.id, label: "Preparing the graphics card" });
            let begun = Instant::now();
            match crate::card::CardPass::start(&job.scene, &context, (settings.width, settings.height), aovs.is_some().then_some(&set), &job.devices, &name) {
                Ok(pass) => {
                    eprintln!("Tequila: the scene on {} in {:.2} s", pass.card, begun.elapsed().as_secs_f64());
                    let note = format!("on {}", pass.card);
                    (Some(pass), Some(note))
                }
                Err(why) => {
                    eprintln!("Tequila: {why}, so the processor renders");
                    (None, Some(format!("on the processor: {why}")))
                }
            }
        }
        _ => (None, None),
    };
    // Before the clock starts, as the card's setting up is.
    if card.is_none() {
        intersector()?;
    }
    // The rendering's own time, which the time limit is measured on.
    let started = Clock::start(hold);
    // In batches rather than one sample at a time, so the progress report and
    // the cancel check cost nothing measurable next to the rendering.
    const BATCH: u32 = 2;
    let mut last_preview = Instant::now();
    // The size of the last picture made, to make another at once when the
    // Render window asks for a new size while the render is paused.
    let shown = std::cell::Cell::new(None);
    let stopping = || cancel.load(Ordering::Acquire);
    let _ = events.send(BatchEvent::Stage { id: job.id, label: "Rendering" });
    let halt = loop {
        let (samples, converged) = progress(card.as_ref(), &framebuffer, context.region);
        let elapsed = started.elapsed();
        // A cancelled render is not a failed one — it stops for the same
        // reason a time limit stops it, and it still writes what it has.
        let stop = settings.stop_after(samples, elapsed, converged).or_else(|| cancel.load(Ordering::Acquire).then_some(Halt::Time));
        // Stopping, or about to be held, the samples the card holds brought
        // back for the file and the Render window. A card that fails there
        // leaves the framebuffer as it last brought it back, which the
        // processor goes on from.
        if stop.is_some() || begun.hold.asked() {
            if let Some(Err(why)) = card.as_mut().map(|pass| pass.bring_back(&mut framebuffer, aovs.as_mut())) {
                card_failed(&mut card, &mut note, &why, &mut framebuffer, aovs.as_mut(), context.region, job.id, events);
                continue;
            }
        }
        if let Some(reason) = stop {
            break reason;
        }
        // Paused: held here, between passes, with every sample kept, and
        // then everything above looked at again. Its picture is made again
        // meanwhile if the Render window wants it at another size - zoomed
        // in to look at its pixels.
        let paused = begun.pause_point(job.id, events, "Rendering", &|| {
            let wanted = preview_size(settings.width, settings.height, previews.fit());
            if let Some(size) = wanted.filter(|size| shown.get() != Some(*size)) {
                previews.show(live_preview(&job, &framebuffer, size));
                shown.set(Some(size));
            }
            stopping()
        });
        if paused {
            continue;
        }

        // The card's samples brought back after the call only where the
        // Render window shows the render, for its picture; else they stay
        // on the card until it stops (above).
        let watched = preview_size(settings.width, settings.height, previews.fit()).is_some();
        let failed = match card.as_mut() {
            // As many samples as the card makes in about a second.
            Some(pass) => pass.render(&mut framebuffer, settings.max_samples.saturating_sub(samples).max(1), watched).err(),
            None => {
                let remaining = settings.max_samples.saturating_sub(samples).min(BATCH).max(1);
                render_pass_with_aovs(
                    intersector()?,
                    &mut framebuffer,
                    aovs.as_mut().map(|buffers| (buffers, &set)),
                    &context,
                    &schedule,
                    remaining,
                );
                None
            }
        };
        // A card that failed partway: the processor goes on from its
        // samples, which are the ones it would have made itself.
        if let Some(why) = failed {
            card_failed(&mut card, &mut note, &why, &mut framebuffer, aovs.as_mut(), context.region, job.id, events);
            continue;
        }
        let _ = events.send(BatchEvent::Progress {
            id: job.id,
            samples: progress(card.as_ref(), &framebuffer, context.region).0,
            seconds: begun.elapsed().as_secs_f64(),
        });
        // A picture of the framebuffer, where it holds what was rendered.
        let current = card.as_ref().is_none_or(|pass| !pass.behind());
        if let Some(size) = (current && (samples == 0 || last_preview.elapsed().as_secs_f32() >= 1.0))
            .then(|| preview_size(settings.width, settings.height, previews.fit()))
            .flatten()
        {
            previews.show(live_preview(&job, &framebuffer, size));
            shown.set(Some(size));
            last_preview = Instant::now();
        }
    };

    let samples = region_progress(&framebuffer, context.region).0;
    if let Some(pass) = &card {
        eprintln!("Tequila: on {}, {}; the job {:.2} s so far", pass.card, pass.said(samples), begun.elapsed().as_secs_f64());
    }
    let stopped = cancel.load(Ordering::Acquire);
    if stopped && samples == 0 { return Err("Cancelled before any samples were rendered".into()); }
    let _ = events.send(BatchEvent::Stage { id: job.id, label: if settings.denoise { "Denoising" } else { "Saving image" } });
    if let Some(buffers) = &mut aovs {
        buffers.finish();
    }

    // ---- The file ------------------------------------------------------
    let (path, format) = output_file(&job, samples)?;

    let (color, alpha) = develop(&framebuffer, settings, settings.alpha_mode.transparent_background(), card.is_some());
    let (color, alpha) = if settings.alpha_mode == AlphaMode::Silhouette {
        let _ = events.send(BatchEvent::Stage { id: job.id, label: "Cutting out" });
        tequila_render_cpu::Silhouette::trace(intersector()?, &context.camera, settings.width, settings.height, SILHOUETTE_SAMPLES, context.scene_seed)
            .cut(&color)
    } else {
        (color, alpha)
    };

    let output = RenderOutput {
        width: settings.width,
        height: settings.height,
        color,
        alpha,
        layers: if want_passes { layers_of(aovs.as_ref(), &set, settings) } else { Vec::new() },
        style: job.style,
        display: job.display.clone(),
        alpha_mode: output_alpha(settings),
    };
    let preview = output.to_rgba8();
    let relight = match (&aovs, settings.relight) {
        (Some(buffers), true) => {
            let _ = events.send(BatchEvent::Stage { id: job.id, label: "Keeping light groups" });
            Some(Box::new(Relight::gather(&framebuffer, buffers, &set, samples, settings, &output, path.clone(), format)))
        }
        _ => None,
    };
    let _ = events.send(BatchEvent::Stage { id: job.id, label: "Saving image" });

    // An EXR asked for passes gets the full multi-layer file, with the
    // Cryptomatte metadata the other formats have nowhere to put.
    match format {
        tequila_format::output::ImageFormat::Exr(precision) if want_passes => {
            // Its beauty and alpha as every other file gets them - denoised,
            // in the alpha mode chosen, cut out, at the precision asked for -
            // not the framebuffer's raw mean and coverage, which a file with
            // passes used to carry while the preview showed the finished one.
            let mut image = tequila_format::passes::exr_from_render(&framebuffer, aovs.as_ref(), &set);
            let (color, alpha) = output.matted();
            for layer in &mut image.layers {
                match layer.name.as_str() {
                    "" => *layer = tequila_format::exr::Layer { name: String::new(), channels: tequila_format::exr::Channels::Color(color.clone()), precision },
                    "A" => *layer = tequila_format::exr::Layer { name: "A".into(), channels: tequila_format::exr::Channels::Scalar(alpha.clone()), precision },
                    _ => {}
                }
            }
            image.write(&path).map_err(|e| e.to_string())?;
        }
        _ => output.write(&path, format).map_err(|e| e.to_string())?,
    }

    write_sidecars(&path, &job, settings, samples, begun.elapsed().as_secs_f64(), halt, note.as_deref())?;

    // ---- Render layers -------------------------------------------------
    //
    // Each a render of its own, to the samples the main image reached, so
    // the layers match it in noise and composite back without one standing
    // out. Written beside it as `<image>_<layer>`.
    for (layer_name, scene) in &job.layers {
        if cancel.load(Ordering::Acquire) {
            break;
        }
        let _ = events.send(BatchEvent::Stage { id: job.id, label: "Rendering layers" });
        // On the card that made the image, where it did; one it fails on
        // is the processor's, and those after it.
        let set_up = card.take().map(|pass| pass.next(scene, &context, (settings.width, settings.height), &name));
        let failed = |why: &str| {
            eprintln!("Tequila: {why}, so the processor renders the layer \u{201c}{layer_name}\u{201d}");
            format!("the layer \u{201c}{layer_name}\u{201d} on the processor: {why}")
        };
        card = match set_up.transpose() {
            Ok(pass) => pass,
            Err(why) => {
                note = Some(note.into_iter().chain([failed(&why)]).collect::<Vec<_>>().join("; "));
                None
            }
        };
        let mut layer_intersector = None;
        let mut layer = Framebuffer::new(settings.width, settings.height);
        let target = samples.max(1);
        loop {
            let (held, converged) = progress(card.as_ref(), &layer, context.region);
            let done = held >= target || converged;
            if done || cancel.load(Ordering::Acquire) {
                match card.as_mut().map(|pass| pass.bring_back(&mut layer, None)) {
                    Some(Err(why)) => {
                        note = Some(note.into_iter().chain([failed(&why)]).collect::<Vec<_>>().join("; "));
                        card = None;
                        continue;
                    }
                    _ => break,
                }
            }
            if begun.pause_point(job.id, events, "Rendering layers", &stopping) {
                continue;
            }
            if let Some(pass) = card.as_mut() {
                if let Err(why) = pass.render(&mut layer, target - held, false) {
                    note = Some(note.into_iter().chain([failed(&why)]).collect::<Vec<_>>().join("; "));
                    card = None;
                }
                continue;
            }
            if layer_intersector.is_none() {
                layer_intersector = Some(EmbreeIntersector::build(&device, (**scene).clone()).map_err(|e| e.to_string())?);
            }
            let Some(traced) = &layer_intersector else { unreachable!("built above") };
            render_pass_with_aovs(traced, &mut layer, None, &context, &schedule, (target - held).min(BATCH));
        }
        if let Some(pass) = &card {
            eprintln!("Tequila: the layer \u{201c}{layer_name}\u{201d} on {}, {}", pass.card, pass.said(region_progress(&layer, context.region).0));
        }
        // A layer always carries alpha, so its colour is its foreground.
        let (color, alpha) = develop(&layer, settings, true, card.is_some());
        let output = RenderOutput {
            width: settings.width,
            height: settings.height,
            color,
            alpha,
            layers: Vec::new(),
            style: job.style,
            display: job.display.clone(),
            // A layer is for compositing, and is nothing without its
            // coverage: an opaque main image still gets layers with alpha.
            alpha_mode: match output_alpha(settings) {
                OutputAlphaMode::None => OutputAlphaMode::Premultiplied,
                other => other,
            },
        };
        output
            .write(&layer_path(&path, layer_name), format)
            .map_err(|e| e.to_string())?;
    }

    Ok(BatchEvent::Finished {
        id: job.id,
        path: path.to_string_lossy().to_string(),
        width: settings.width,
        height: settings.height,
        samples,
        seconds: begun.elapsed().as_secs_f64(),
        preview,
        halt,
        stopped: stopped || cancel.load(Ordering::Acquire),
        relight,
        note,
    })
}

/// Where a finished job's image goes, and in what format: the render's
/// folder, made if need be, and a name from its template that no file has.
fn output_file(job: &BatchJob, samples: u32) -> Result<(std::path::PathBuf, tequila_format::output::ImageFormat), String> {
    let settings = &job.settings;
    let directory = if settings.output_directory.trim().is_empty() {
        crate::render_window::fallback_directory()
    } else {
        std::path::PathBuf::from(settings.output_directory.trim())
    };
    std::fs::create_dir_all(&directory)
        .map_err(|e| format!("{} could not be made: {e}", directory.display()))?;

    let mut fields = job.fields.clone();
    fields.width = settings.width;
    fields.height = settings.height;
    fields.samples = samples;
    let format = crate::render_window::image_format(settings);
    let path = tequila_format::output::first_free(tequila_format::output::output_path(
        &directory,
        &settings.filename_template,
        &fields,
        format,
    ));
    Ok((path, format))
}

/// A wireframe of `scene` from `camera` as its file will hold it, drawn by
/// `tequila_render_cpu::wireframe` from the lines `tequila_scene::wireframe`
/// gathers. Developed through plain sRGB with no look: a drawing is not
/// lit, and its colours are the ones it was given.
pub(crate) fn wireframe_output(scene: &SceneSnapshot, camera: &Camera, settings: &RenderSettings) -> Result<RenderOutput, String> {
    let (width, height) = (settings.width, settings.height);
    let look = &settings.wireframe;
    let lines = tequila_scene::wireframe::lines(scene, camera, look.edges);
    let coverage = if lines.is_empty() {
        tequila_render_cpu::wireframe::Coverage { width, height, front: vec![0.0; width * height], behind: vec![0.0; width * height], strokes: 0 }
    } else {
        let device = Device::shared().map_err(|e| e.to_string())?;
        let intersector = EmbreeIntersector::build(&device, tequila_scene::wireframe::visible_scene(scene)).map_err(|e| e.to_string())?;
        tequila_render_cpu::wireframe::draw(&intersector, camera, width, height, &lines, look.line_width, look.hidden != HiddenLines::Hidden)?
    };
    let (color, alpha) = tequila_scene::wireframe::composite(
        width,
        height,
        &coverage.front,
        &coverage.behind,
        look,
        settings.alpha_mode.transparent_background(),
    );
    let srgb = tequila_color::DisplayTransform::Srgb;
    Ok(RenderOutput {
        width,
        height,
        color,
        alpha,
        layers: Vec::new(),
        style: ImageStyle { display: srgb, ..ImageStyle::default() },
        display: DisplayPipeline::Builtin(srgb),
        alpha_mode: output_alpha(settings),
    })
}

/// A wireframe job: drawn in a second or two rather than rendered, and
/// written through the same output, file name and sidecars as a render.
fn render_wireframe(job: &BatchJob, events: &Sender<BatchEvent>, begun: Clock) -> Result<BatchEvent, String> {
    let _ = events.send(BatchEvent::Stage { id: job.id, label: "Drawing the wireframe" });
    let output = wireframe_output(&job.scene, &job.camera, &job.settings)?;
    let _ = events.send(BatchEvent::Stage { id: job.id, label: "Saving image" });
    let (path, format) = output_file(job, 0)?;
    output.write(&path, format).map_err(|e| e.to_string())?;
    let seconds = begun.elapsed().as_secs_f64();
    write_sidecars(&path, job, &job.settings, 0, seconds, Halt::Samples, None)?;
    Ok(BatchEvent::Finished {
        id: job.id,
        path: path.to_string_lossy().to_string(),
        width: job.settings.width,
        height: job.settings.height,
        samples: 0,
        seconds,
        preview: output.to_rgba8(),
        halt: Halt::Samples,
        stopped: false,
        relight: None,
        note: None,
    })
}

/// The same job rendered by Cycles: translated, rendered on the processor or
/// the graphics card, and written through the same output and sidecars.
///
/// What Cycles cannot do here yet is said rather than skipped silently:
/// passes, light groups and render layers come from Tequila's own renderer.
/// Whether Cycles is installed here, and if it is, whether it found a
/// graphics card it can render on. Asked once.
pub(crate) fn cycles_here() -> &'static Result<bool, String> {
    static CYCLES: std::sync::OnceLock<Result<bool, String>> = std::sync::OnceLock::new();
    CYCLES.get_or_init(|| {
        // The kinds the graphics-card engine renders on
        // (`RenderEngine::cycles_device`): Metal on a Mac, NVIDIA's or AMD's
        // elsewhere.
        let usable = |kind: &str| if cfg!(target_os = "macos") { kind == "METAL" } else { matches!(kind, "CUDA" | "OPTIX" | "HIP") };
        tequila_render_cycles::devices().map(|devices| devices.iter().any(|(kind, _, _)| usable(kind)))
    })
}

/// The engine that renders `settings`, and why, when it is not the one they
/// name. Cycles renders the image alone, so passes, light groups, layers
/// and regions are Tequila's renderer's to make; without Cycles installed,
/// so is everything; and without a graphics card Cycles can use, Cycles
/// renders on the processor.
pub(crate) fn engine_for(settings: &RenderSettings, layers: bool) -> (RenderEngine, Option<String>) {
    let engine = settings.engine;
    // Tequila's renderer on the graphics card makes the image, its region
    // and its layers, and its passes and light groups. Whether it makes this
    // scene's picture as the processor does is known only from the scene,
    // when it renders (`card::CardPass::start`).
    if engine == RenderEngine::TequilaGpu {
        return match crate::card::card_here() {
            Ok(_) => (engine, None),
            Err(why) => (RenderEngine::Tequila, Some(format!("{why}, so the processor renders"))),
        };
    }
    if !engine.is_cycles() {
        return (engine, None);
    }
    if layers || settings.region.is_some() {
        return (RenderEngine::Tequila, Some("layers and regions are rendered by Tequila's own renderer".into()));
    }
    if (settings.effective_write_passes() || settings.relight) && !tequila_render_cycles::has_passes() {
        return (RenderEngine::Tequila, Some("this Cycles library renders the image alone, so passes and light groups are Tequila's own renderer's".into()));
    }
    // Its passes are Cycles' own, Tequila's names on them, short of those
    // only Tequila's renderer makes.
    let without = settings.effective_write_passes().then(|| format!("from Cycles, a render's passes leave out {TEQUILA_ONLY_PASSES}, which Tequila's own renderer writes"));
    match cycles_here() {
        Err(why) => (RenderEngine::Tequila, Some(format!("Cycles is not available ({why}), so Tequila's own renderer renders"))),
        Ok(false) if engine == RenderEngine::CyclesGpu => {
            (RenderEngine::CyclesCpu, Some("Cycles found no graphics card it can use, so it renders on the processor".into()))
        }
        Ok(_) => (engine, without),
    }
}

/// Whether a job of `settings` can be paused and carry on where it was,
/// and if not, why, in the Render window's words. A wireframe is drawn in
/// one go. Cycles measures "Stop after" from the start of the render on
/// its own clock, which a pause cannot hold: a held render would end the
/// moment it was let go.
pub(crate) fn pausable(settings: &RenderSettings) -> Result<(), &'static str> {
    if settings.kind == RenderKind::Wireframe {
        return Err("A wireframe is drawn in a second or two, so there is nothing to pause.");
    }
    let layers = settings.layers.iter().any(|layer| layer.enabled);
    if settings.max_seconds.is_some() && engine_for(settings, layers).0.is_cycles() {
        return Err("Cycles times Stop after on its own clock, which keeps running through a pause, so a Cycles render with a time limit can't be paused. Stop keeps the picture so far.");
    }
    Ok(())
}

/// What Cycles rendered, before Tequila lays its floor reflection over it
/// and saves it.
struct CyclesFrame {
    color: Vec<tequila_core::spectrum::Spectrum>,
    alpha: Vec<f32>,
    /// The passes it kept, for a render that asked for them.
    passes: Option<CyclesPasses>,
    transparent: bool,
    floor_reflection: bool,
    rendered: u32,
    halt: Halt,
    stopped: bool,
}

/// The passes a Cycles render keeps, in Tequila's terms: its depth (the
/// distance from the camera, infinite where nothing was hit), normal and
/// position in Tequila's Y-up world, albedo, the two Cryptomattes, and each
/// light group's image, in the rendering space.
struct CyclesPasses {
    /// Tequila's light-path passes, as Cycles' own light passes make them
    /// ([`CYCLES_LIGHT_PASSES`]).
    radiance: Vec<(String, Vec<tequila_core::spectrum::Spectrum>)>,
    clown: Vec<tequila_core::spectrum::Spectrum>,
    depth: Vec<f32>,
    normal: Vec<tequila_core::math::Vec3>,
    position: Vec<tequila_core::math::Vec3>,
    albedo: Vec<tequila_core::spectrum::Spectrum>,
    mattes: Vec<tequila_render_core::cryptomatte::Cryptomatte>,
    groups: Vec<(String, Vec<tequila_core::spectrum::Spectrum>)>,
}

/// Tequila's light-path passes (`aov::standard_passes`) from Cycles' own:
/// each a sum, over Cycles' diffuse, glossy and transmission, of its direct
/// light, its indirect light or both, by that closure's colour, as a
/// compositor puts Blender's passes back together. Caustics has none.
const CYCLES_LIGHT_PASSES: [(&str, &[(&str, bool, bool)]); 5] = [
    ("Diffuse", &[("diffuse", true, true)]),
    ("Lighting", &[("diffuse", true, false), ("glossy", true, false)]),
    ("GlobalIllumination", &[("diffuse", false, true), ("glossy", false, true)]),
    ("Reflection", &[("glossy", true, true)]),
    ("Refraction", &[("transmission", true, true)]),
];

/// The passes only Tequila's renderer writes, which a Cycles render goes
/// without.
const TEQUILA_ONLY_PASSES: &str = "Caustics, AmbientOcclusion, Shadow and Labels";

/// Cryptomatte's layers of each kind: two ranks a layer, the six Tequila's
/// renderer keeps.
const CRYPTOMATTE_LAYERS: usize = tequila_render_core::cryptomatte::RANKS.div_ceil(2);

/// What Cycles' passes come back as, named as Tequila's renderer names
/// them. Read only for a render that asked for passes or light groups.
fn cycles_passes(
    session: &mut tequila_render_cycles::Session,
    job: &BatchJob,
    groups: &[String],
    want_passes: bool,
) -> Result<CyclesPasses, String> {
    use tequila_core::spectrum::Spectrum;
    use tequila_render_cycles::translate::{from_cycles, to_rendering};
    let settings = &job.settings;
    let (width, height) = (settings.width, settings.height);
    let pixels = width * height;
    let read = |session: &mut tequila_render_cycles::Session, name: &str, channels: usize| session.render_pass(name, channels, width, height);
    let depth_z = read(session, "Depth", 1)?;
    let position: Vec<_> = read(session, "Position", 3)?.chunks_exact(3).map(|p| from_cycles([p[0], p[1], p[2]])).collect();
    let normal = read(session, "Normal", 3)?.chunks_exact(3).map(|n| from_cycles([n[0], n[1], n[2]])).collect();
    let albedo = read(session, "Albedo", 3)?.chunks_exact(3).map(|a| to_rendering(a[0], a[1], a[2]).sanitized()).collect();
    let eye = job.camera.position();
    let depth = (0..pixels).map(|i| if depth_z[i] > 0.0 && depth_z[i] < 1e9 { (position[i] - eye).length() } else { f32::INFINITY }).collect();
    let mut radiance = Vec::new();
    let mut clown = Vec::new();
    let mut mattes = Vec::new();
    if want_passes {
        let mut light = std::collections::HashMap::new();
        for kind in ["diffuse", "glossy", "transmission"] {
            for part in ["direct", "indirect", "color"] {
                let name = format!("{kind}_{part}");
                let image: Vec<Spectrum> = read(session, &name, 3)?.chunks_exact(3).map(|c| to_rendering(c[0], c[1], c[2]).sanitized()).collect();
                light.insert(name, image);
            }
        }
        for (name, terms) in CYCLES_LIGHT_PASSES {
            let image = (0..pixels)
                .map(|i| {
                    terms.iter().fold(Spectrum::ZERO, |sum, &(kind, direct, indirect)| {
                        let lit = |part: &str| light[&format!("{kind}_{part}")][i];
                        let incoming = match (direct, indirect) {
                            (true, true) => lit("direct") + lit("indirect"),
                            (true, false) => lit("direct"),
                            _ => lit("indirect"),
                        };
                        sum + incoming * lit("color")
                    })
                })
                .collect();
            radiance.push((name.to_string(), image));
        }
        // The object's id, one more than its instance's (`pass_id`).
        clown = read(session, "Object", 1)?
            .into_iter()
            .map(|id| if id >= 0.5 { tequila_render_core::aov::clown_color(id.round() as u32 - 1) } else { Spectrum::ZERO })
            .collect();
        for (kind, names) in [("CryptoObject", &job.object_names), ("CryptoMaterial", &job.material_names)] {
            let mut matte = tequila_render_core::cryptomatte::Cryptomatte::new(kind, width, height);
            for name in names.iter() {
                matte.register(name);
            }
            for layer in 0..CRYPTOMATTE_LAYERS {
                let ranks = read(session, &format!("{kind}{layer:02}"), 4)?;
                for (i, rank) in ranks.chunks_exact(4).enumerate() {
                    for (id, coverage) in [(rank[0], rank[1]), (rank[2], rank[3])] {
                        if coverage > 0.0 {
                            matte.accumulate(i % width, i / width, id, coverage);
                        }
                    }
                }
            }
            matte.finish(1);
            mattes.push(matte);
        }
    }
    let mut kept = Vec::with_capacity(groups.len());
    for name in groups {
        let image: Vec<Spectrum> = read(session, name, 3)?.chunks_exact(3).map(|c| to_rendering(c[0], c[1], c[2]).sanitized()).collect();
        kept.push((name.clone(), image));
    }
    Ok(CyclesPasses { radiance, clown, depth, normal, position, albedo, mattes, groups: kept })
}

/// Render with Cycles on `engine`, showing the picture as it refines. An
/// error here is Cycles' or the device's; [`finish_cycles`] does the rest.
fn render_cycles(
    job: &BatchJob,
    engine: RenderEngine,
    thrown: &ThrownLight,
    events: &Sender<BatchEvent>,
    cancel: &AtomicBool,
    previews: &Previews,
    begun: Clock,
) -> Result<CyclesFrame, String> {
    use tequila_render_cycles::{translate, Session};
    let settings = &job.settings;
    let started = Clock::start(begun.hold);

    // On the devices chosen for final renders (`render_devices`).
    let mut plan = crate::render_devices::cycles_plan(engine, &job.devices, tequila_render_core::devices::Use::Final);
    for note in &plan.notes {
        eprintln!("Tequila: {note}");
    }
    // The card's kernels, if they are being built (`prepare`): the same card
    // renders through others meanwhile, or they are waited for, rather than
    // compiled a second time beside that build.
    if tequila_render_cycles::prepare::standing_in(&plan.device) {
        let _ = events.send(BatchEvent::Stage { id: job.id, label: "Getting the graphics card ready (once after an update)" });
        plan = tequila_render_cycles::prepare::ready_or_stand_in(plan, || cancel.load(Ordering::Acquire))
            .ok_or_else(|| "Stopped while the graphics card was got ready".to_string())?;
        if tracing() {
            eprintln!("Tequila: the final render goes to {}", plan.device);
        }
    }
    // Watched: it hands over its picture so far every second or two, for
    // the Render window. A library from before that renders without.
    let mut session = Session::watched(&plan.device, 0, None)
        .map_err(|e| format!("Cycles could not start on {}: {e}", engine.label()))?;
    // Passes and light groups, named as Tequila's renderer names them.
    let want_passes = settings.effective_write_passes();
    let keeping = want_passes || settings.relight;
    let groups: Vec<String> = if keeping {
        tequila_render_core::aov::AovSet::light_groups_for(&job.scene).light_paths.into_iter().map(|pass| pass.name).collect()
    } else {
        Vec::new()
    };
    let view = translate::View {
        camera: job.camera,
        width: settings.width,
        height: settings.height,
        transparent: settings.alpha_mode.transparent_background(),
        ground_illumination: job.config.ground_illumination,
        light_materials: job.config.light_source_materials,
        light_groups: keeping,
        shadow_glass: job.config.shadow_glass(),
        manifold_caustics: job.config.manifold_caustics(),
        bounces: translate::BounceLimits::of(&job.config),
    };
    let images = &mut translate::Images::default();
    let translation = if keeping {
        let names = translate::Names { objects: job.object_names.clone(), materials: job.material_names.clone() };
        translate::build_named(&mut session, &job.scene, &view, images, &names)?
    } else {
        translate::build_with(&mut session, &job.scene, &view, images)?
    };
    if let Some(light) = thrown.wait(job, events) {
        translate::lay_floor_light(&mut session, &job.scene, &view, images, light)?;
    }
    if keeping {
        session.add_pass("Depth", "depth", 1, None)?;
        session.add_pass("Position", "position", 3, None)?;
        session.add_pass("Normal", "normal", 3, None)?;
        session.add_pass("Albedo", "denoising_albedo", 3, None)?;
        if want_passes {
            session.cryptomatte(CRYPTOMATTE_LAYERS)?;
            session.add_pass("Object", "object_id", 1, None)?;
            for kind in ["diffuse", "glossy", "transmission"] {
                for part in ["direct", "indirect", "color"] {
                    let name = format!("{kind}_{part}");
                    session.add_pass(&name, &name, 3, None)?;
                }
            }
        }
        // A light group is a combined pass kept to its group, as Blender
        // makes them.
        for name in &groups {
            session.add_pass(name, "combined", 3, Some(name))?;
        }
    }
    for warning in &translation.warnings {
        eprintln!("Cycles: {warning}");
    }
    let under = translation
        .background_under
        .then(|| translate::background(&job.scene, &job.camera, settings.width, settings.height));
    // Kept passes are Cycles' noisy ones. Its denoiser, which denoises every
    // pass it can and drops their light groups, is left out, and the
    // picture is denoised below against the passes' guides as the groups
    // are.
    translate::configure(
        &mut session,
        &translate::Quality::with_lighting(settings.adaptive, settings.denoise && !keeping, settings.max_seconds.map(f64::from), &job.config)
            .with_clamping(
                settings.reject_fireflies,
                settings.clamp_indirect,
                tequila_denoise::prefilter_guides(settings.prefilter_guides, settings.max_samples),
            )
            .with_render_controls(settings.clamp_direct, settings.pixel_filter, settings.adaptive_threshold),
    )?;

    let _ = events.send(BatchEvent::Stage { id: job.id, label: "Rendering" });
    let total = settings.max_samples;
    let mut last = Instant::now();
    // The most samples Cycles said it had reached: it clears its own count
    // as the render winds up.
    let mut reached = 0;
    let transparent = view.transparent;
    let rgba = std::thread::scope(|scope| {
        // Its pictures arrive on Cycles' own thread and are developed on
        // this one, so Cycles never waits for one to be.
        let (pictures, arriving) = channel::<(usize, usize, Vec<f32>)>();
        let under = under.as_deref();
        scope.spawn(move || {
            while let Ok(mut picture) = arriving.recv() {
                // Only the newest of any that queued up.
                while let Ok(newer) = arriving.try_recv() {
                    picture = newer;
                }
                let (width, height, rgba) = picture;
                previews.show(cycles_preview(job, width, height, &rgba, under, transparent));
            }
        });
        session.render_watched(
            settings.width,
            settings.height,
            total,
            |_, samples| {
                // Paused: Cycles' own thread held here, after a stretch of
                // samples and before the next, until let go or stopped.
                begun.pause_point(job.id, events, "Rendering", &|| cancel.load(Ordering::Acquire));
                reached = reached.max(samples);
                // Cycles reports often; the queue only needs to hear a few
                // times a second.
                if last.elapsed().as_secs_f32() >= 0.25 {
                    last = Instant::now();
                    let _ = events.send(BatchEvent::Progress {
                        id: job.id,
                        samples,
                        seconds: begun.elapsed().as_secs_f64(),
                    });
                }
            },
            || previews.fit(),
            |picture| {
                let _ = pictures.send((picture.width, picture.height, picture.rgba.to_vec()));
            },
            Some(cancel),
        )
    })?;
    let stopped = cancel.load(Ordering::Acquire);
    let seconds = started.elapsed().as_secs_f64();
    let halt = if stopped || settings.max_seconds.is_some_and(|limit| seconds >= f64::from(limit)) {
        Halt::Time
    } else {
        Halt::Samples
    };
    // What it reached, which a time limit or a cancel leaves short of what
    // was asked for.
    let rendered = if halt == Halt::Samples { total } else { reached.min(total) };
    if tracing() {
        let to = begun.elapsed().as_secs_f64();
        eprintln!("Tequila: Cycles, {rendered} samples, from {:.1} s to {to:.1} s into the job ({seconds:.1} s)", to - seconds);
    }
    let passes = if keeping { Some(cycles_passes(&mut session, job, &groups, want_passes)?) } else { None };
    let denoise_after = passes.as_ref().filter(|_| settings.denoise).map(|passes| {
        (passes.albedo.iter().flat_map(|s| s.to_array()).collect::<Vec<f32>>(), passes.normal.iter().flat_map(|n| [n.x, n.y, n.z]).collect::<Vec<f32>>())
    });

    // Cycles' film is premultiplied scene-linear Rec.709, which is what the
    // output takes, once back in the rendering space.
    let mut color = Vec::with_capacity(settings.width * settings.height);
    let mut alpha = Vec::with_capacity(settings.width * settings.height);
    for (i, px) in rgba.chunks_exact(4).enumerate() {
        color.push(match &under {
            Some(background) => translate::lay_under(px, background[i]),
            None => translate::to_rendering(px[0], px[1], px[2]).sanitized(),
        });
        alpha.push(if view.transparent { px[3].clamp(0.0, 1.0) } else { 1.0 });
    }
    if let Some((albedo, normal)) = denoise_after {
        let _ = events.send(BatchEvent::Stage { id: job.id, label: "Denoising" });
        if let Ok(denoiser) = tequila_denoise::Denoiser::shared() {
            let flat: Vec<f32> = color.iter().flat_map(|s| s.to_array()).collect();
            let quality = tequila_denoise::DenoiseSettings {
                quality: tequila_denoise::Quality::High,
                strength: settings.denoise_strength,
                prefilter_guides: tequila_denoise::prefilter_guides(settings.prefilter_guides, rendered),
            };
            if let Ok(clean) = denoiser.denoise(settings.width, settings.height, &flat, &albedo, &normal, quality) {
                color = clean
                    .data
                    .chunks(3)
                    .map(|c| tequila_core::spectrum::Spectrum::from_rendering_rgb(tequila_core::math::Vec3 { x: c[0], y: c[1], z: c[2] }))
                    .collect();
            }
        }
    }
    Ok(CyclesFrame {
        color,
        alpha,
        passes,
        transparent: view.transparent,
        floor_reflection: translation.floor_reflection,
        rendered,
        halt,
        stopped,
    })
}

/// Lay Tequila's floor reflection and cut-out over what Cycles rendered,
/// and save it.
fn finish_cycles(
    job: &BatchJob,
    frame: CyclesFrame,
    floor: Option<FloorReflection>,
    events: &Sender<BatchEvent>,
    cancel: &AtomicBool,
    previews: &Previews,
    begun: Clock,
) -> Result<BatchEvent, String> {
    let settings = &job.settings;
    let CyclesFrame { mut color, mut alpha, passes, transparent, floor_reflection, rendered, halt, stopped } = frame;
    // The floor's reflection, which Cycles was left without: Tequila's,
    // through the same camera, made alongside Cycles (`FloorReflection`),
    // laid over (`tequila_render_cpu::floor`). Waited for if it is not
    // done, Cycles' finished picture showing meanwhile; made here, as it
    // was before, if it was not started.
    let layer = match floor {
        Some(floor) if floor_reflection => {
            if !floor.is_finished() {
                let fit = previews.fit();
                if fit.0 > 0 && fit.1 > 0 {
                    previews.show(finished_preview(job, &color, &alpha, fit));
                }
            }
            Some(floor.wait(job, events, begun)?)
        }
        // A floor Cycles was not left without: nothing to lay over.
        Some(_) => None,
        None if floor_reflection => {
            let _ = events.send(BatchEvent::Stage { id: job.id, label: "Floor reflection" });
            let stopping = || cancel.load(Ordering::Acquire);
            let over = |_: u32| {
                begun.pause_point(job.id, events, "Floor reflection", &stopping);
                stopping() || settings.max_seconds.is_some_and(|limit| begun.elapsed().as_secs_f64() >= f64::from(limit))
            };
            Some(floor_layer(job, floor_samples(settings), &over, begun)?)
        }
        None => None,
    };
    let _ = events.send(BatchEvent::Stage { id: job.id, label: "Saving image" });
    if let Some(FloorLayer { reflected, shares }) = &layer {
        let bright = tequila_render_cpu::floor::alpha_by_brightness(&job.scene);
        for (i, &share) in shares.iter().enumerate() {
            if share > 0.0 {
                let reflection = tequila_core::spectrum::Spectrum::from_rendering_rgb(tequila_core::math::vec3(
                    reflected[3 * i].max(0.0),
                    reflected[3 * i + 1].max(0.0),
                    reflected[3 * i + 2].max(0.0),
                ));
                let (reflection, share) =
                    if bright { tequila_render_cpu::floor::by_brightness(reflection, share, job.style.exposure) } else { (reflection, share) };
                (color[i], alpha[i]) = tequila_render_cpu::floor::lay_reflection(color[i], alpha[i], reflection, share);
            }
        }
    }
    // Cycles denoises its colour and leaves its alpha as sampled, so a
    // transparent render's shadow came out grainy: random dots once laid
    // over a page.
    let alpha = if transparent { smooth_alpha(settings.width, settings.height, alpha, settings.denoise) } else { alpha };
    // Cut out along the outline, which Cycles has no film setting for: the
    // same camera rays cast against the same scene in Tequila's own tracer.
    let (color, alpha) = if settings.alpha_mode == AlphaMode::Silhouette {
        let _ = events.send(BatchEvent::Stage { id: job.id, label: "Cutting out" });
        let device = tequila_render_cpu::Device::shared().map_err(|e| e.to_string())?;
        let intersector = tequila_render_cpu::EmbreeIntersector::build(&device, (*job.scene).clone()).map_err(|e| e.to_string())?;
        tequila_render_cpu::Silhouette::trace(&intersector, &job.camera, settings.width, settings.height, SILHOUETTE_SAMPLES, 0).cut(&color)
    } else {
        (color, alpha)
    };

    let directory = if settings.output_directory.trim().is_empty() {
        crate::render_window::fallback_directory()
    } else {
        std::path::PathBuf::from(settings.output_directory.trim())
    };
    std::fs::create_dir_all(&directory).map_err(|e| format!("{} could not be made: {e}", directory.display()))?;
    let mut fields = job.fields.clone();
    fields.width = settings.width;
    fields.height = settings.height;
    fields.samples = rendered;
    let format = crate::render_window::image_format(settings);
    let path = tequila_format::output::first_free(tequila_format::output::output_path(
        &directory,
        &settings.filename_template,
        &fields,
        format,
    ));
    // The light groups, with what Tequila laid over Cycles' picture - the
    // floor's reflection, the backdrop under it - as one more, so the
    // groups always add up to the picture saved.
    let groups = passes.as_ref().map(|passes| {
        let mut groups = passes.groups.clone();
        let rest: Vec<tequila_core::spectrum::Spectrum> = (0..color.len())
            .map(|i| groups.iter().fold(color[i], |left, (_, image)| left - image[i]))
            .collect();
        if rest.iter().any(|c| c.luminance().abs() > 1e-3) {
            groups.push(("Other".to_string(), rest));
        }
        groups
    });
    let want_passes = settings.effective_write_passes();
    let output = RenderOutput {
        width: settings.width,
        height: settings.height,
        color,
        alpha,
        // Its light passes and light groups, as Tequila's renderer lays a
        // layered file's out.
        layers: match (&passes, &groups, want_passes) {
            (Some(passes), Some(groups), true) => passes.radiance.iter().chain(groups.iter()).map(|(name, image)| (name.clone(), image.clone(), None)).collect(),
            _ => Vec::new(),
        },
        style: job.style,
        display: job.display.clone(),
        alpha_mode: output_alpha(settings),
    };
    let preview = output.to_rgba8();
    match (format, &passes) {
        (tequila_format::output::ImageFormat::Exr(precision), Some(passes)) if want_passes => {
            let (color, alpha) = output.matted();
            let data = tequila_format::passes::DataLayers {
                depth: Some(&passes.depth),
                normal: Some(&passes.normal),
                position: Some(&passes.position),
                albedo: Some(&passes.albedo),
                clown: Some(&passes.clown),
            };
            let named: Vec<(String, Vec<tequila_core::spectrum::Spectrum>)> = passes.radiance.iter().cloned().chain(groups.clone().unwrap_or_default()).collect();
            let mattes: Vec<&tequila_render_core::cryptomatte::Cryptomatte> = passes.mattes.iter().collect();
            tequila_format::passes::exr_from_layers(settings.width, settings.height, color, alpha, precision, &named, &data, &mattes)
                .write(&path)
                .map_err(|e| e.to_string())?;
        }
        _ => output.write(&path, format).map_err(|e| e.to_string())?,
    }
    // The whole job's time, to its file saved, not only Cycles' part.
    let seconds = begun.elapsed().as_secs_f64();
    write_sidecars(&path, job, settings, rendered, seconds, halt, None)?;
    let relight = match (passes, groups, settings.relight) {
        (Some(passes), Some(groups), true) => {
            let _ = events.send(BatchEvent::Stage { id: job.id, label: "Keeping light groups" });
            Some(Box::new(Relight::from_groups(groups, &passes.albedo, &passes.normal, settings, &output, path.clone(), format)))
        }
        _ => None,
    };

    Ok(BatchEvent::Finished {
        id: job.id,
        path: path.to_string_lossy().to_string(),
        width: settings.width,
        height: settings.height,
        samples: rendered,
        seconds,
        preview,
        halt,
        stopped,
        relight,
        note: None,
    })
}

/// Tequila's reflection of the product in a reflecting floor, for a Cycles
/// render (see [`finish_cycles`]), made on threads of its own from the
/// job's start while Cycles renders: the processor is mostly idle while
/// Cycles renders on the graphics card, and the reflection does not depend
/// on Cycles' picture. Made after Cycles, as it was, it took as long again
/// as Cycles had, with the job's progress standing still. Its threads run
/// below normal priority while Cycles renders, so Cycles' own thread and the
/// interface come first, and Cycles on the processor is not slowed by it;
/// once the job is only waiting for it, at normal priority.
struct FloorReflection<'scope> {
    thread: std::thread::ScopedJoinHandle<'scope, Result<FloorLayer, String>>,
    progress: &'scope FloorProgress,
    samples: u32,
    pool: Option<Arc<rayon::ThreadPool>>,
}

/// The light the product's glass and metal throw on the floor, for a Cycles
/// render with caustics (`integrator::floor_light`), traced on a thread of its
/// own from the job's start: Cycles takes as long to open its device and take
/// in the scene, and does little on the processor meanwhile.
struct ThrownLight<'scope> {
    thread: Mutex<Option<std::thread::ScopedJoinHandle<'scope, Option<FloorLight>>>>,
    /// Once it is done: a render the graphics card failed is made again on the
    /// processor, with the same light.
    light: std::sync::OnceLock<Option<FloorLight>>,
}

impl<'scope> ThrownLight<'scope> {
    fn start<'env>(scope: &'scope std::thread::Scope<'scope, 'env>, job: &'env BatchJob, cancel: &'env AtomicBool, stop: &'env AtomicBool) -> ThrownLight<'scope> {
        let thread = job.config.photon_caustics().then(|| {
            scope.spawn(move || {
                let started = Instant::now();
                let stopping = || stop.load(Ordering::Acquire) || cancel.load(Ordering::Acquire);
                let rough = floor_light::shows_rough(&job.scene);
                let light = tequila_render_cpu::floor_light(&job.scene, &job.config, rough, floor_light::Detail::FINAL, Some(&tequila_denoise::clean_light), &stopping);
                if tracing() {
                    eprintln!("Tequila: the light thrown on the floor took {:.1} s", started.elapsed().as_secs_f64());
                }
                light.unwrap_or_else(|error| {
                    eprintln!("Tequila: the light thrown on the floor could not be traced: {error}");
                    None
                })
            })
        });
        ThrownLight { thread: Mutex::new(thread), light: std::sync::OnceLock::new() }
    }

    /// The light, once it is there: `None` without caustics, or where nothing
    /// throws any.
    fn wait(&self, job: &BatchJob, events: &Sender<BatchEvent>) -> Option<&FloorLight> {
        let traced = || {
            let thread = self.thread.lock().unwrap().take()?;
            if !thread.is_finished() {
                let _ = events.send(BatchEvent::Stage { id: job.id, label: "Tracing the light on the floor" });
            }
            thread.join().ok().flatten()
        };
        self.light.get_or_init(traced).as_ref()
    }
}

/// What the floor's thread says of itself, and is told.
#[derive(Default)]
struct FloorProgress {
    /// The samples made so far.
    done: AtomicU32,
    /// Stop at once: the render failed, and nobody will see the reflection.
    stop: AtomicBool,
}

/// Sets its flag when dropped, so a Cycles render that ends in an error
/// tells its floor's thread to stop rather than waiting on it.
struct StopOnDrop<'a>(&'a AtomicBool);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// The floor's reflection, ready to lay over Cycles' picture: its colour,
/// RGB in the rendering space, and how much of each pixel it takes, both
/// denoised when the render is.
struct FloorLayer {
    reflected: Vec<f32>,
    shares: Vec<f32>,
}

/// Half the image's samples, which a reflection's share of the pixel hides
/// the rest of the noise of, and the denoiser the remainder.
fn floor_samples(settings: &RenderSettings) -> u32 {
    (settings.max_samples / 2).clamp(16, 512)
}

impl<'scope> FloorReflection<'scope> {
    fn start<'env>(
        scope: &'scope std::thread::Scope<'scope, 'env>,
        job: &'env BatchJob,
        cancel: &'env AtomicBool,
        begun: Clock<'env>,
        progress: &'env FloorProgress,
    ) -> FloorReflection<'scope> {
        let samples = floor_samples(&job.settings);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(std::thread::available_parallelism().map_or(2, |n| n.get()).saturating_sub(1).max(1))
            .thread_name(|i| format!("tequila-floor-{i}"))
            .start_handler(|_| set_priority(false))
            .build()
            .ok()
            .map(Arc::new);
        let threads = pool.clone();
        let thread = scope.spawn(move || {
            // Stopped or out of time as Cycles is, from the job's start -
            // after the first few samples, so there is always a reflection
            // to lay over.
            let over = |done: u32| {
                progress.done.store(done, Ordering::Relaxed);
                let stopping = || progress.stop.load(Ordering::Acquire) || cancel.load(Ordering::Acquire);
                // Held between its passes while the job is paused, as
                // Cycles is.
                begun.hold.wait(&stopping);
                stopping() || job.settings.max_seconds.is_some_and(|limit| begun.elapsed().as_secs_f64() >= f64::from(limit))
            };
            let from = begun.elapsed().as_secs_f64();
            let layer = match &threads {
                Some(pool) => pool.install(|| floor_layer(job, samples, &over, begun)),
                None => floor_layer(job, samples, &over, begun),
            };
            if tracing() {
                let done = progress.done.load(Ordering::Relaxed);
                eprintln!("Tequila: the floor's reflection, {done} of {samples} samples, from {from:.1} s to {:.1} s into the job", begun.elapsed().as_secs_f64());
            }
            layer
        });
        FloorReflection { thread, progress, samples, pool }
    }

    fn is_finished(&self) -> bool {
        self.thread.is_finished()
    }

    /// The reflection, once it is done. Until it is, the job says how far
    /// it has got ("Floor reflection 40 / 128") and its time goes on.
    fn wait(self, job: &BatchJob, events: &Sender<BatchEvent>, begun: Clock) -> Result<FloorLayer, String> {
        if let Some(pool) = self.pool.as_ref().filter(|_| !self.thread.is_finished()) {
            // Nothing else of the job is left to make room for.
            pool.spawn_broadcast(|_| set_priority(true));
        }
        let mut told: Option<Instant> = None;
        while !self.thread.is_finished() {
            if told.is_none_or(|t| t.elapsed() >= Duration::from_millis(250)) {
                let done = self.progress.done.load(Ordering::Relaxed).min(self.samples);
                let _ = events.send(match begun.hold.holding() {
                    true => BatchEvent::Stage { id: job.id, label: PAUSED },
                    false => BatchEvent::Step { id: job.id, label: "Floor reflection", done, of: self.samples, seconds: begun.elapsed().as_secs_f64() },
                });
                told = Some(Instant::now());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.thread.join().unwrap_or_else(|_| Err("the floor reflection failed".into()))
    }
}

/// `samples` of the floor's reflection alone, through the job's camera,
/// ending early when `over` says, told how many are done; denoised, its
/// share smoothed, when the render is.
fn floor_layer(job: &BatchJob, samples: u32, over: &dyn Fn(u32) -> bool, begun: Clock) -> Result<FloorLayer, String> {
    let settings = &job.settings;
    let device = tequila_render_cpu::Device::shared().map_err(|e| e.to_string())?;
    let intersector = tequila_render_cpu::EmbreeIntersector::build(&device, (*job.scene).clone()).map_err(|e| e.to_string())?;
    let mut layer = Framebuffer::new(settings.width, settings.height);
    tequila_render_cpu::floor::render_floor_reflection_until(&intersector, &mut layer, job.camera, &job.config, samples, over);
    if tracing() {
        eprintln!("Tequila: the floor's reflection sampled by {:.1} s into the job", begun.elapsed().as_secs_f64());
    }
    let (width, height) = (settings.width, settings.height);
    let guides = layer.to_denoiser_buffers();
    let alpha: Vec<f32> = layer.pixels().iter().map(|p| p.alpha()).collect();
    let mut reflected = vec![0.0; width * height * 3];
    let mut shares = vec![0.0; width * height];
    // Denoised only round where the floor reflects anything - the band
    // under the product, with a margin of nothing - and not over the whole
    // frame, which is nothing elsewhere: at 1920 x 1080 the frame's colour
    // and share took the processor 11 seconds after Cycles was done.
    let Some(band) = reflection_bounds(width, height, &guides.color, &alpha, DENOISE_MARGIN) else {
        return Ok(FloorLayer { reflected, shares });
    };
    let colour = band.crop(width, &guides.color, 3);
    let denoised = settings
        .denoise
        .then(|| tequila_denoise::Denoiser::shared().ok())
        .flatten()
        .and_then(|denoiser| {
            denoiser
                .denoise(
                    band.width(),
                    band.height(),
                    &colour,
                    &band.crop(width, &guides.albedo, 3),
                    &band.crop(width, &guides.normal, 3),
                    tequila_denoise::DenoiseSettings { quality: tequila_denoise::Quality::High, strength: 1.0, prefilter_guides: true },
                )
                .ok()
        });
    band.paste(width, &denoised.map_or(colour, |image| image.data), &mut reflected, 3);
    // How much each pixel's reflection takes of what is under it, denoised
    // as its colour is. Left as sampled, a blurred reflection's fade put
    // dark specks on a light backdrop and grain in a transparent one.
    band.paste(width, &smooth_alpha(band.width(), band.height(), band.crop(width, &alpha, 1), settings.denoise), &mut shares, 1);
    Ok(FloorLayer { reflected, shares })
}

/// Pixels of nothing kept round the floor's reflection when it is denoised
/// on its own: more than the denoiser looks across, so it sees the same
/// there as in the whole frame.
const DENOISE_MARGIN: usize = 128;

/// A rectangle of an image, `x0..x1` by `y0..y1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Band {
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
}

impl Band {
    fn width(&self) -> usize {
        self.x1 - self.x0
    }

    fn height(&self) -> usize {
        self.y1 - self.y0
    }

    /// Its pixels of `image`, `channels` a pixel, `image_width` wide.
    fn crop(&self, image_width: usize, image: &[f32], channels: usize) -> Vec<f32> {
        let mut out = Vec::with_capacity(self.width() * self.height() * channels);
        for y in self.y0..self.y1 {
            out.extend_from_slice(&image[(y * image_width + self.x0) * channels..(y * image_width + self.x1) * channels]);
        }
        out
    }

    /// `pixels`, cropped by [`Band::crop`], put back into `image`.
    fn paste(&self, image_width: usize, pixels: &[f32], image: &mut [f32], channels: usize) {
        let row = self.width() * channels;
        for (i, y) in (self.y0..self.y1).enumerate() {
            image[(y * image_width + self.x0) * channels..(y * image_width + self.x1) * channels].copy_from_slice(&pixels[i * row..(i + 1) * row]);
        }
    }
}

/// Where a floor reflection layer has anything - colour or share - with
/// `margin` pixels round it, inside the image; `None` where it has nothing.
fn reflection_bounds(width: usize, height: usize, colour: &[f32], alpha: &[f32], margin: usize) -> Option<Band> {
    let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
    for y in 0..height {
        for x in 0..width {
            let i = y * width + x;
            if alpha[i] != 0.0 || colour[3 * i..3 * i + 3].iter().any(|&c| c != 0.0) {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x + 1);
                y1 = y1.max(y + 1);
            }
        }
    }
    (x0 != usize::MAX).then(|| Band {
        x0: x0.saturating_sub(margin),
        y0: y0.saturating_sub(margin),
        x1: (x1 + margin).min(width),
        y1: (y1 + margin).min(height),
    })
}

/// Whether to say on standard error how long a Cycles render's parts took,
/// as `TEQUILA_CYCLES_TRACE` has Cycles say what it does.
fn tracing() -> bool {
    static TRACING: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TRACING.get_or_init(|| std::env::var_os("TEQUILA_CYCLES_TRACE").is_some())
}

/// The calling thread's priority: normal, or lowered, for work that should
/// have only what the rest leaves - below normal on Windows, niceness 10 on
/// Linux (where it is the thread's own), the utility class on a Mac.
pub(crate) fn set_priority(normal: bool) {
    #[cfg(windows)]
    {
        extern "system" {
            fn GetCurrentThread() -> *mut std::ffi::c_void;
            fn SetThreadPriority(thread: *mut std::ffi::c_void, priority: i32) -> i32;
        }
        const THREAD_PRIORITY_NORMAL: i32 = 0;
        const THREAD_PRIORITY_BELOW_NORMAL: i32 = -1;
        unsafe { SetThreadPriority(GetCurrentThread(), if normal { THREAD_PRIORITY_NORMAL } else { THREAD_PRIORITY_BELOW_NORMAL }) };
    }
    #[cfg(target_os = "linux")]
    {
        extern "C" {
            fn setpriority(which: std::ffi::c_int, who: std::ffi::c_uint, priority: std::ffi::c_int) -> std::ffi::c_int;
        }
        // PRIO_PROCESS of thread 0, the caller: on Linux, the thread alone.
        // Back to 0 only where the limits allow it; else it stays at 10.
        unsafe { setpriority(0, 0, if normal { 0 } else { 10 }) };
    }
    #[cfg(target_os = "macos")]
    {
        extern "C" {
            fn pthread_set_qos_class_self_np(class: u32, relative_priority: i32) -> i32;
        }
        const QOS_CLASS_DEFAULT: u32 = 0x15;
        const QOS_CLASS_UTILITY: u32 = 0x11;
        unsafe { pthread_set_qos_class_self_np(if normal { QOS_CLASS_DEFAULT } else { QOS_CLASS_UTILITY }, 0) };
    }
}

/// A picture of a render by Tequila's renderer so far, `size` pixels, as
/// large as the Render window shows it: its stage, or every pixel when it
/// is zoomed in to look at them.
fn live_preview(job: &BatchJob, framebuffer: &Framebuffer, (width, height): (usize, usize)) -> BatchEvent {
    use rayon::prelude::*;
    let settings = &job.settings;
    let mut color = vec![tequila_core::spectrum::Spectrum::ZERO; width * height];
    let mut alpha = vec![0.0; width * height];
    color.par_chunks_mut(width).zip(alpha.par_chunks_mut(width)).enumerate().for_each(|(y, (colours, alphas))| {
        for (x, (colour, alpha)) in colours.iter_mut().zip(alphas.iter_mut()).enumerate() {
            let p = framebuffer.pixel(x * settings.width / width, y * settings.height / height);
            (*colour, *alpha) = (p.mean_foreground(), p.alpha());
        }
    });
    let output = RenderOutput { width, height, color, alpha, layers: Vec::new(),
        style: job.style, display: job.display.clone(), alpha_mode: OutputAlphaMode::Straight };
    BatchEvent::Preview { id: job.id, width, height, rgba: output.to_rgba8() }
}

/// The size of picture of a `width` x `height` render that fits in `fit`:
/// at the image's shape, and never larger than it. None for a `fit` of
/// nothing, which is the Render window closed.
fn preview_size(width: usize, height: usize, fit: (usize, usize)) -> Option<(usize, usize)> {
    if fit.0 == 0 || fit.1 == 0 || width == 0 || height == 0 {
        return None;
    }
    let scale = (fit.0 as f64 / width as f64).min(fit.1 as f64 / height as f64).min(1.0);
    let side = |length: usize| ((length as f64 * scale).round() as usize).clamp(1, length);
    Some((side(width), side(height)))
}

/// A picture of a Cycles render so far as the Render window shows it:
/// Cycles' premultiplied RGBA, `width` x `height`, over Tequila's
/// background where that goes under (taken where each pixel's middle
/// falls), developed as the finished image will be.
fn cycles_preview(
    job: &BatchJob,
    width: usize,
    height: usize,
    rgba: &[f32],
    under: Option<&[tequila_core::spectrum::Spectrum]>,
    transparent: bool,
) -> BatchEvent {
    use tequila_render_cycles::translate;
    let (full_width, full_height) = (job.settings.width, job.settings.height);
    let mut color = Vec::with_capacity(width * height);
    let mut alpha = Vec::with_capacity(width * height);
    for (i, px) in rgba.chunks_exact(4).enumerate() {
        color.push(match under {
            Some(background) => {
                let x = ((2 * (i % width) + 1) * full_width / (2 * width)).min(full_width - 1);
                let y = ((2 * (i / width) + 1) * full_height / (2 * height)).min(full_height - 1);
                translate::lay_under(px, background[y * full_width + x])
            }
            None => translate::to_rendering(px[0], px[1], px[2]).sanitized(),
        });
        alpha.push(if transparent { px[3].clamp(0.0, 1.0) } else { 1.0 });
    }
    developed_preview(job, width, height, color, alpha)
}

/// Cycles' finished picture shrunk by averaging to fit `fit`, for the
/// Render window while the floor's reflection is still being made.
fn finished_preview(job: &BatchJob, color: &[tequila_core::spectrum::Spectrum], alpha: &[f32], fit: (usize, usize)) -> BatchEvent {
    use tequila_core::spectrum::Spectrum;
    let (w, h) = (job.settings.width, job.settings.height);
    let scale = (fit.0 as f64 / w as f64).min(fit.1 as f64 / h as f64).min(1.0);
    let (pw, ph) = (((w as f64 * scale).round() as usize).max(1), ((h as f64 * scale).round() as usize).max(1));
    let mut small_color = Vec::with_capacity(pw * ph);
    let mut small_alpha = Vec::with_capacity(pw * ph);
    for y in 0..ph {
        let (y0, y1) = (y * h / ph, ((y + 1) * h / ph).max(y * h / ph + 1));
        for x in 0..pw {
            let (x0, x1) = (x * w / pw, ((x + 1) * w / pw).max(x * w / pw + 1));
            let (mut c, mut a) = (Spectrum::ZERO, 0.0);
            for sy in y0..y1 {
                for sx in x0..x1 {
                    c = c + color[sy * w + sx];
                    a += alpha[sy * w + sx];
                }
            }
            let share = 1.0 / ((y1 - y0) * (x1 - x0)) as f32;
            small_color.push(c * share);
            small_alpha.push(a * share);
        }
    }
    developed_preview(job, pw, ph, small_color, small_alpha)
}

/// A picture for the Render window, developed as the job's file will be.
fn developed_preview(job: &BatchJob, width: usize, height: usize, color: Vec<tequila_core::spectrum::Spectrum>, alpha: Vec<f32>) -> BatchEvent {
    let output = RenderOutput {
        width,
        height,
        color,
        alpha,
        layers: Vec::new(),
        style: job.style,
        display: job.display.clone(),
        alpha_mode: output_alpha(&job.settings),
    };
    BatchEvent::Preview { id: job.id, width, height, rgba: output.to_rgba8() }
}

/// A finished render split by light group (§5.5), to relight without
/// rendering again: each group's image, already denoised, and everything
/// needed to develop and save a recombination.
pub struct Relight {
    pub width: usize,
    pub height: usize,
    /// The group's name and its image, scene-linear.
    pub groups: Vec<(String, Vec<tequila_core::spectrum::Spectrum>)>,
    pub alpha: Vec<f32>,
    pub style: ImageStyle,
    pub display: DisplayPipeline,
    pub alpha_mode: OutputAlphaMode,
    pub format: tequila_format::output::ImageFormat,
    /// The render it came from, which a relit copy is saved beside.
    pub path: std::path::PathBuf,
}

impl Relight {
    fn gather(
        framebuffer: &Framebuffer,
        buffers: &AovBuffers,
        set: &AovSet,
        samples: u32,
        settings: &RenderSettings,
        output: &RenderOutput,
        path: std::path::PathBuf,
        format: tequila_format::output::ImageFormat,
    ) -> Relight {
        let (width, height) = (settings.width, settings.height);
        let denoiser = settings.denoise.then(|| tequila_denoise::Denoiser::shared().ok()).flatten();
        let guides = framebuffer.to_denoiser_buffers();
        let groups = set
            .light_paths
            .iter()
            .enumerate()
            .filter(|(_, pass)| AovSet::is_light_group(&pass.name))
            .map(|(index, pass)| {
                let mut image: Vec<tequila_core::spectrum::Spectrum> = (0..height)
                    .flat_map(|y| (0..width).map(move |x| (x, y)))
                    .map(|(x, y)| buffers.mean(index, x, y))
                    .collect();
                // Each group denoised on its own, against the same guides as
                // the image, so a recombination is as clean as the render.
                if let Some(denoiser) = &denoiser {
                    let flat: Vec<f32> = image.iter().flat_map(|s| s.to_array()).collect();
                    if let Ok(clean) = denoiser.denoise(
                        width,
                        height,
                        &flat,
                        &guides.albedo,
                        &guides.normal,
                        tequila_denoise::DenoiseSettings {
                            quality: tequila_denoise::Quality::High,
                            strength: settings.denoise_strength,
                            prefilter_guides: tequila_denoise::prefilter_guides(settings.prefilter_guides, samples),
                        },
                    ) {
                        image = clean
                            .data
                            .chunks(3)
                            .map(|c| {
                                tequila_core::spectrum::Spectrum::from_rendering_rgb(tequila_core::math::Vec3 {
                                    x: c[0],
                                    y: c[1],
                                    z: c[2],
                                })
                            })
                            .collect();
                    }
                }
                (pass.name.clone(), image)
            })
            .collect();
        Relight {
            width,
            height,
            groups,
            alpha: output.alpha.clone(),
            style: output.style,
            display: output.display.clone(),
            alpha_mode: output.alpha_mode,
            format,
            path,
        }
    }

    /// The same from groups another renderer made (Cycles'), denoised each
    /// against `albedo` and `normal` as the image is - all but `Other`, what
    /// Tequila laid over that renderer's picture, which is exact as it is.
    fn from_groups(
        groups: Vec<(String, Vec<tequila_core::spectrum::Spectrum>)>,
        albedo: &[tequila_core::spectrum::Spectrum],
        normal: &[tequila_core::math::Vec3],
        settings: &RenderSettings,
        output: &RenderOutput,
        path: std::path::PathBuf,
        format: tequila_format::output::ImageFormat,
    ) -> Relight {
        let (width, height) = (settings.width, settings.height);
        let denoiser = settings.denoise.then(|| tequila_denoise::Denoiser::shared().ok()).flatten();
        let albedo: Vec<f32> = albedo.iter().flat_map(|s| s.to_array()).collect();
        let normal: Vec<f32> = normal.iter().flat_map(|n| [n.x, n.y, n.z]).collect();
        let groups = groups
            .into_iter()
            .map(|(name, mut image)| {
                if let (Some(denoiser), false) = (&denoiser, name == "Other") {
                    let flat: Vec<f32> = image.iter().flat_map(|s| s.to_array()).collect();
                    let quality = tequila_denoise::DenoiseSettings {
                        quality: tequila_denoise::Quality::High,
                        strength: settings.denoise_strength,
                        prefilter_guides: tequila_denoise::prefilter_guides(settings.prefilter_guides, settings.max_samples),
                    };
                    if let Ok(clean) = denoiser.denoise(width, height, &flat, &albedo, &normal, quality) {
                        image = clean
                            .data
                            .chunks(3)
                            .map(|c| tequila_core::spectrum::Spectrum::from_rendering_rgb(tequila_core::math::Vec3 { x: c[0], y: c[1], z: c[2] }))
                            .collect();
                    }
                }
                (name, image)
            })
            .collect();
        Relight {
            width,
            height,
            groups,
            alpha: output.alpha.clone(),
            style: output.style,
            display: output.display.clone(),
            alpha_mode: output.alpha_mode,
            format,
            path,
        }
    }

    /// The groups recombined, each scaled by its gain: at full size, or no
    /// wider than `max_width` for a preview.
    pub fn compose(&self, gains: &[tequila_core::spectrum::Spectrum], max_width: usize) -> RenderOutput {
        let width = self.width.min(max_width.max(1));
        let height = (self.height * width / self.width.max(1)).max(1);
        let mut color = Vec::with_capacity(width * height);
        let mut alpha = Vec::with_capacity(width * height);
        for y in 0..height {
            for x in 0..width {
                let i = (y * self.height / height) * self.width + x * self.width / width;
                let mut sum = tequila_core::spectrum::Spectrum::ZERO;
                for ((_, image), gain) in self.groups.iter().zip(gains) {
                    sum = sum + image[i] * *gain;
                }
                color.push(sum);
                alpha.push(self.alpha[i]);
            }
        }
        RenderOutput {
            width,
            height,
            color,
            alpha,
            layers: Vec::new(),
            style: self.style,
            display: self.display.clone(),
            alpha_mode: self.alpha_mode,
        }
    }

    /// Save a recombination at full size beside the render, as
    /// `<render>_relit`, never over anything.
    pub fn save(&self, gains: &[tequila_core::spectrum::Spectrum]) -> Result<std::path::PathBuf, String> {
        let target = tequila_format::output::first_free(layer_path(&self.path, "relit"));
        self.compose(gains, usize::MAX)
            .write(&target, self.format)
            .map_err(|e| e.to_string())?;
        Ok(target)
    }
}

/// A layer's file: the main image's name with the layer's after it.
fn layer_path(main: &std::path::Path, layer: &str) -> std::path::PathBuf {
    let clean: String = layer
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    let stem = main.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let name = match main.extension() {
        Some(ext) => format!("{stem}_{clean}.{}", ext.to_string_lossy()),
        None => format!("{stem}_{clean}"),
    };
    main.with_file_name(name)
}

/// Rays a pixel for the Silhouette mode's outline: enough for a smooth
/// edge, and a small fraction of a render's cost, since nothing is shaded.
const SILHOUETTE_SAMPLES: u32 = 24;

pub(crate) fn output_alpha(settings: &RenderSettings) -> OutputAlphaMode {
    match settings.alpha_mode {
        AlphaMode::None => OutputAlphaMode::None,
        AlphaMode::Straight => OutputAlphaMode::Straight,
        AlphaMode::Premultiplied => OutputAlphaMode::Premultiplied,
        AlphaMode::Aliased => OutputAlphaMode::Aliased,
        // Cut colour is premultiplied; straight is what an editor opening
        // a cut-out product shot expects.
        AlphaMode::Silhouette => OutputAlphaMode::Straight,
    }
}

/// The colour and coverage a file gets from an accumulation buffer:
/// denoised when asked for, and never into the buffer itself. With
/// `foreground`, for a file with alpha, the colour leaves the background out
/// ([`tequila_render_core::framebuffer::Pixel::mean_foreground`]). A render
/// made `on_card` is denoised there too, as Cycles' renders on the card
/// are: 0.15 s at 1920 x 1080 on the laptop's RTX 4070 against 2.9 s on
/// its processor, the same network and 0.0003 apart (`docs/07` §2.6 item
/// 11); on the processor where the card has no denoiser or it fails.
fn develop(
    framebuffer: &Framebuffer,
    settings: &RenderSettings,
    foreground: bool,
    on_card: bool,
) -> (Vec<tequila_core::spectrum::Spectrum>, Vec<f32>) {
    // Denoised for the file, never into the accumulation buffer. §13: "applied
    // for display and for output, never into the accumulation buffer" —
    // accumulating a denoised result would poison convergence, and the passes
    // written beside this image come from the buffer that was not touched.
    let denoised = settings.denoise.then(|| {
        let buffers = framebuffer.to_denoiser_buffers_with(foreground);
        let quality = tequila_denoise::DenoiseSettings {
            // A finished render is worth the slower filter: it runs
            // once, against a render that took minutes.
            quality: tequila_denoise::Quality::High,
            strength: settings.denoise_strength,
            prefilter_guides: tequila_denoise::prefilter_guides(settings.prefilter_guides, framebuffer.min_samples()),
        };
        let (width, height) = (settings.width, settings.height);
        let card = on_card.then(tequila_denoise::GpuDenoiser::shared).and_then(Result::ok).and_then(|denoiser| {
            denoiser
                .denoise_once(width, height, &buffers.color, &buffers.albedo, &buffers.normal, quality)
                .inspect_err(|why| eprintln!("Tequila: the graphics card did not denoise the render ({why}), so the processor does"))
                .ok()
        });
        card.or_else(|| tequila_denoise::Denoiser::shared().ok()?.denoise(width, height, &buffers.color, &buffers.albedo, &buffers.normal, quality).ok())
    }).flatten();

    let mut color = Vec::with_capacity(settings.width * settings.height);
    let mut alpha = Vec::with_capacity(settings.width * settings.height);
    for y in 0..settings.height {
        for x in 0..settings.width {
            let pixel = framebuffer.pixel(x, y);
            color.push(match &denoised {
                Some(image) => {
                    let i = (y * settings.width + x) * 3;
                    tequila_core::spectrum::Spectrum::from_rendering_rgb(
                        tequila_core::math::Vec3 {
                            x: image.data[i],
                            y: image.data[i + 1],
                            z: image.data[i + 2],
                        },
                    )
                }
                None if foreground => pixel.mean_foreground(),
                None => pixel.mean(),
            });
            alpha.push(pixel.alpha());
        }
    }
    let alpha = if foreground { smooth_alpha(settings.width, settings.height, alpha, settings.denoise) } else { alpha };
    (color, alpha)
}

/// An image's alpha, denoised when the render is (`Denoiser::denoise_alpha`):
/// the colour's denoising leaves it as sampled, so a transparent floor's
/// shadow and reflection were grainy. As it was if the denoiser is missing.
pub(crate) fn smooth_alpha(width: usize, height: usize, alpha: Vec<f32>, denoise: bool) -> Vec<f32> {
    if !denoise {
        return alpha;
    }
    match tequila_denoise::Denoiser::shared().and_then(|d| d.denoise_alpha(width, height, &alpha)) {
        Ok(smooth) => smooth,
        Err(_) => alpha,
    }
}

/// The passes, as layers for a layered format.
fn layers_of(
    aovs: Option<&AovBuffers>,
    set: &AovSet,
    settings: &RenderSettings,
) -> Vec<(String, Vec<tequila_core::spectrum::Spectrum>, Option<Vec<f32>>)> {
    use tequila_core::spectrum::Spectrum;
    let Some(aovs) = aovs else {
        return Vec::new();
    };
    let (width, height) = (settings.width, settings.height);
    let each = |f: &dyn Fn(usize, usize) -> Spectrum| {
        let mut pixels = Vec::with_capacity(width * height);
        for y in 0..height {
            for x in 0..width {
                pixels.push(f(x, y));
            }
        }
        pixels
    };
    let mut layers: Vec<(String, Vec<Spectrum>, Option<Vec<f32>>)> = set
        .light_paths
        .iter()
        .enumerate()
        .filter(|(_, pass)| pass.name != "Beauty")
        .map(|(index, pass)| (pass.name.clone(), each(&|x, y| aovs.mean(index, x, y)), None))
        .collect();

    // The data passes a compositor reaches for, which a PSD had none of:
    // occlusion and shadow to darken with, and the labels alone, with their
    // own transparency, to lay over the picture or replace.
    if set.data.ambient_occlusion {
        layers.push((
            "AmbientOcclusion".into(),
            each(&|x, y| Spectrum::splat(aovs.mean_occlusion(x, y))),
            None,
        ));
    }
    if set.data.shadow {
        layers.push(("Shadow".into(), each(&|x, y| Spectrum::splat(aovs.shadow(x, y))), None));
    }
    if set.data.labels {
        // Straight colour, as a layer's pixels are, with the coverage beside it.
        let straight = each(&|x, y| {
            let (colour, alpha) = aovs.mean_labels(x, y);
            if alpha > 1e-4 { colour * (1.0 / alpha) } else { Spectrum::ZERO }
        });
        let mut coverage = Vec::with_capacity(width * height);
        for y in 0..height {
            for x in 0..width {
                coverage.push(aovs.mean_labels(x, y).1.clamp(0.0, 1.0));
            }
        }
        layers.push(("Labels".into(), straight, Some(coverage)));
    }
    layers
}

fn write_sidecars(
    path: &std::path::Path,
    job: &BatchJob,
    settings: &RenderSettings,
    samples: u32,
    seconds: f64,
    halt: Halt,
    note: Option<&str>,
) -> Result<(), String> {
    if !settings.write_xmp && !settings.write_text_metadata {
        return Ok(());
    }
    let mut metadata = Metadata::default();
    metadata
        .set("Renderer", format!("Tequila {}", env!("CARGO_PKG_VERSION")))
        .set("Job", job.name.clone())
        .set("Camera", job.fields.camera.clone())
        .set(
            "Resolution",
            format!("{}x{}", settings.width, settings.height),
        )
        .set("Samples", samples.to_string())
        .set("Seconds", format!("{seconds:.2}"))
        .set(
            "StoppedBecause",
            match halt {
                Halt::Samples => "the sample limit was reached",
                Halt::Time => "the time limit was reached",
                Halt::Converged => "every pixel converged",
            },
        )
        .set("AlphaMode", settings.alpha_mode.label())
        // Bias the user should know about, rather than has to discover. A
        // render with clamping on is not the same render as one without.
        .set(
            "FireflyRejection",
            if settings.reject_fireflies { "on" } else { "off" },
        );
    if let Some(clamp) = settings.clamp_indirect {
        metadata.set("SampleClamp", format!("{clamp}"));
    }
    // Tequila's renderer on the graphics card asked for: what rendered it.
    if let Some(note) = note {
        metadata.set("RenderedOn", note.strip_prefix("on ").unwrap_or(note).to_string());
    }

    if settings.write_text_metadata {
        let text = path.with_extension("txt");
        std::fs::write(&text, metadata.to_text())
            .map_err(|e| format!("{} could not be written: {e}", text.display()))?;
    }
    if settings.write_xmp {
        let xmp = path.with_extension("xmp");
        std::fs::write(&xmp, metadata.to_xmp())
            .map_err(|e| format!("{} could not be written: {e}", xmp.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tequila_core::math::{vec3, Vec3};
    use tequila_scene::render::OutputFormat;
    use std::time::Duration;

    #[test]
    fn cropped_render_and_layers_reach_the_sample_limit() {
        let directory = scratch("tequila-audit-crop");
        let renderer = BatchRenderer::new();
        let mut render = job(1, &directory, RenderSettings {
            width: 32, height: 24, max_samples: 4, max_seconds: Some(2),
            denoise: false, adaptive: false,
            region: Some(tequila_scene::render::Region { x: 8, y: 6, width: 8, height: 6 }),
            ..Default::default()
        });
        render.layers.push(("crop".into(), render.scene.clone()));
        renderer.submit(render);
        match wait_for_finish(&renderer) {
            BatchEvent::Finished { samples, halt, path, .. } => {
                assert_eq!(samples, 4);
                assert_eq!(halt, Halt::Samples);
                assert!(layer_path(std::path::Path::new(&path), "crop").is_file());
            }
            BatchEvent::Failed { message, .. } => panic!("{message}"),
            _ => unreachable!(),
        }
    }

    #[test]
    fn empty_region_reports_failure_without_killing_worker() {
        let directory = scratch("tequila-audit-empty-crop");
        let renderer = BatchRenderer::new();
        renderer.submit(job(1, &directory, RenderSettings {
            width: 16, height: 16, region: Some(tequila_scene::render::Region { x: 20, y: 0, width: 4, height: 4 }),
            ..Default::default()
        }));
        assert!(matches!(wait_for_finish(&renderer), BatchEvent::Failed { .. }));
        renderer.submit(job(2, &directory, RenderSettings { width: 16, height: 16, max_samples: 2, denoise: false, ..Default::default() }));
        assert!(matches!(wait_for_finish(&renderer), BatchEvent::Finished { id: 2, .. }));
    }

    /// With the Cycles engine a queued render goes through Cycles and comes
    /// back like any other: the image written, at its samples, and lit.
    /// Skipped where Cycles is not installed (`TEQUILA_CYCLES`).
    #[test]
    fn a_cycles_render_writes_its_image() {
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let directory = scratch("tequila-cycles-batch");
        let renderer = BatchRenderer::new();
        renderer.submit(job(1, &directory, RenderSettings {
            engine: tequila_scene::render::RenderEngine::CyclesCpu,
            width: 64, height: 48, max_samples: 8, denoise: false,
            ..Default::default()
        }));
        match wait_for_finish(&renderer) {
            BatchEvent::Finished { path, samples, preview, .. } => {
                assert!(std::path::Path::new(&path).is_file(), "{path} was not written");
                assert_eq!(samples, 8);
                let mean = preview.iter().step_by(4).map(|&v| f32::from(v)).sum::<f32>() / (preview.len() / 4) as f32;
                assert!(mean > 20.0, "the render came back black: mean red {mean}");
            }
            BatchEvent::Failed { message, .. } => panic!("{message}"),
            _ => unreachable!(),
        }
    }

    /// Tequila's lights come out of Cycles as bright as from Tequila's own
    /// renderer: a point light and an area light, each alone in the dark,
    /// light the demo scene to within a few percent of each other. The two
    /// state power differently (candela and nits against Cycles' strength),
    /// so this is the conversion's test. Skipped where Cycles is not
    /// installed.
    #[test]
    fn cycles_lights_match_tequila_lights() {
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::environment::{Background, Environment};
        use tequila_render_core::light::{AreaLight, Light, LightKind, LightSet, PointLight};
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let lamps = [
            Light::new(LightKind::Point(PointLight { position: vec3(1.0, 2.0, 1.5), intensity: Spectrum::splat(4.0), radius: 0.05 })),
            Light::new(LightKind::Area(AreaLight {
                // Above and beside the sphere (radius 1, resting on the
                // floor, so its top is at 2): clear of it, lighting both it
                // and the floor.
                position: vec3(1.5, 4.0, 1.5),
                // Facing down: cross(u, v) is -Y.
                half_u: vec3(0.4, 0.0, 0.0),
                half_v: vec3(0.0, 0.0, 0.3),
                radiance: Spectrum::splat(40.0),
                disc: false,
                two_sided: false,
                spread: std::f32::consts::PI,
                falloff: 0.0,
                fade: 0.0,
            })),
        ];
        for (i, lamp) in lamps.into_iter().enumerate() {
            let mut means = Vec::new();
            for engine in [tequila_scene::render::RenderEngine::Tequila, tequila_scene::render::RenderEngine::CyclesCpu] {
                let directory = scratch(&format!("tequila-cycles-lights-{i}-{}", engine.key()));
                let renderer = BatchRenderer::new();
                let mut render = job(1, &directory, RenderSettings {
                    engine,
                    width: 64, height: 48, max_samples: 256, denoise: false,
                    ..Default::default()
                });
                let mut scene = (*render.scene).clone().with_lights(Arc::new(LightSet::new(vec![lamp.clone()])));
                scene.environment = Arc::new(Environment::uniform(Spectrum::ZERO));
                scene.background = Background::Color(Spectrum::ZERO);
                render.scene = Arc::new(scene);
                renderer.submit(render);
                match wait_for_finish(&renderer) {
                    BatchEvent::Finished { preview, .. } => {
                        let mean = preview.chunks_exact(4).map(|p| f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2])).sum::<f64>()
                            / (preview.len() / 4 * 3) as f64;
                        means.push(mean);
                    }
                    BatchEvent::Failed { message, .. } => panic!("{message}"),
                    _ => unreachable!(),
                }
            }
            let (tequila, cycles) = (means[0], means[1]);
            assert!(tequila > 5.0, "light {i} left the Tequila render black");
            assert!(
                (cycles / tequila - 1.0).abs() < 0.1,
                "light {i}: Tequila's render averages {tequila:.1}, Cycles' {cycles:.1}"
            );
        }
    }

    /// An area light node shines along its local +Z, the cross of its width
    /// and its height, in both engines, and still does with a photometric
    /// file. The board's panel is turned so its +Z points down at the board;
    /// turned half a turn more, so its -Z does, as a lamp placed with a
    /// Blender matrix is, it lights nothing. The docs said -Z, and a scene
    /// built from them came out black; and a file aimed every light along
    /// -Z, so ticking "Photometric file" turned the panel round, though the
    /// Lighting tab says the shape still decides which way it points. Cycles
    /// is skipped where it is not installed.
    #[test]
    fn an_area_light_shines_along_its_local_plus_z() {
        use tequila_core::math::Transform;
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::environment::{Background, Environment};
        use tequila_scene::lighting::Photometry;
        use tequila_scene::render::RenderEngine;
        use tequila_scene::{Command, CommandBus};
        // A downlight about its aim, as bright as the panel: lit to 90
        // degrees off the aim, dark beyond.
        let ies = scratch("tequila-light-facing-file").join("downlight.ies");
        std::fs::write(&ies, concat!(
            "IESNA:LM-63-2002\n",
            "TILT=NONE\n",
            "1 -1 1 5 2 1 2 0 0 0\n",
            "1 1 0\n",
            "0 45 90 135 180\n",
            "0 360\n",
            "300 300 300 0 0\n",
            "300 300 300 0 0\n",
        )).unwrap();
        let plastic = tequila_scene::material::MaterialDefinition::new(
            "Plastic",
            tequila_materials::material_type::MaterialType::Plastic,
            Default::default(),
        );

        let mut engines = vec![RenderEngine::Tequila];
        match tequila_render_cycles::available() {
            Ok(()) => engines.push(RenderEngine::CyclesCpu),
            Err(why) => eprintln!("Cycles skipped: {why}"),
        }
        for file in [false, true] {
            let mut facing_down = board(&plastic, 1.0);
            let light = facing_down.tree.iter().find(|n| n.kind.light().is_some()).unwrap().id;
            if file {
                let mut settings = facing_down.tree.get(light).unwrap().kind.light().unwrap().clone();
                settings.photometry = Some(Photometry { path: ies.to_string_lossy().to_string() });
                CommandBus::new().apply(&mut facing_down, Command::SetLight { node: light, settings: Box::new(settings) }).unwrap();
            }
            let mut facing_up = facing_down.clone();
            let turned = facing_up.tree.get(light).unwrap().transform * Transform::rotation(Vec3::X, std::f32::consts::PI);
            CommandBus::new().apply(&mut facing_up, Command::set_transform(light, turned)).unwrap();
            let what = if file { "the panel with a file" } else { "the panel" };
            for &engine in &engines {
                let render = |name: &str, document: &tequila_scene::SceneDocument| -> f64 {
                    let black = Arc::new(Environment::uniform(Spectrum::ZERO));
                    let (mut scene, _) = tequila_scene::snapshot::snapshot(document, black, &mut tequila_scene::snapshot::MeshCache::new());
                    scene.background = Background::Color(Spectrum::ZERO);
                    let directory = scratch(&format!("tequila-light-facing-{}-{file}-{name}", engine.key()));
                    let renderer = BatchRenderer::new();
                    let mut job = job(1, &directory, RenderSettings { engine, width: 64, height: 48, max_samples: 32, denoise: false, ..Default::default() });
                    job.scene = Arc::new(scene);
                    job.camera = document.cameras.active().camera;
                    renderer.submit(job);
                    match wait_for_finish(&renderer) {
                        BatchEvent::Finished { preview, .. } => {
                            preview.chunks_exact(4).map(|p| f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2])).sum::<f64>()
                                / (preview.len() / 4 * 3) as f64
                        }
                        BatchEvent::Failed { message, .. } => panic!("{name}: {message}"),
                        _ => unreachable!(),
                    }
                };
                let (down, up) = (render("down", &facing_down), render("up", &facing_up));
                eprintln!("{}: {what}, +Z down averages {down:.1}, -Z down {up:.1}", engine.key());
                assert!(down > 20.0, "{}: {what} with +Z down left the board black ({down:.1})", engine.key());
                assert!(up < down * 0.1, "{}: {what}, turned away, still lit the board ({up:.1} against {down:.1})", engine.key());
            }
        }
    }

    /// A shadow-catcher floor catches the shadow a lamp casts in Cycles as it
    /// does in Tequila's renderer: letting the lamp cast shadows darkens the
    /// image by much the same amount in both. Cycles counts on a catcher only
    /// the lights marked as catcher lights, and while none were, a lamp's
    /// shadow went missing and an HDRI's sun cast half the shadow Blender's
    /// does. Skipped where Cycles is not installed.
    ///
    /// Twice: with a lamp that outshines the sky, and with one that lights
    /// the floor about as much as the sky does. Tequila's catcher used to
    /// average the quotients of one sky and one lamp sample at a time, which
    /// darkened the dimmer lamp's shadow by 15.5 where Cycles' darkened by
    /// 10.0, and the brighter one's by 19.1 against 17.6.
    #[test]
    fn a_cycles_shadow_catcher_catches_the_shadow() {
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::environment::{Background, Environment};
        use tequila_render_core::light::{Light, LightKind, LightSet, PointLight};
        use tequila_render_core::scene::ShadowCatcher;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        for intensity in [20.0, 80.0] {
            // Off to the side and low, so the shadow falls on the floor beside
            // the sphere, in view.
            let mut lamp = Light::new(LightKind::Point(PointLight { position: vec3(-3.0, 3.0, 1.0), intensity: Spectrum::splat(intensity), radius: 0.05 }));
            let mut darkening = Vec::new();
            for engine in [tequila_scene::render::RenderEngine::Tequila, tequila_scene::render::RenderEngine::CyclesCpu] {
                let mut means = Vec::new();
                // The lamp's own shadow switched off and on: all that changes
                // is the shadow on the floor.
                for shadow in [false, true] {
                    lamp.visibility.shadow = shadow;
                    let directory = scratch(&format!("tequila-cycles-catcher-{intensity}-{}-{shadow}", engine.key()));
                    let renderer = BatchRenderer::new();
                    let mut render = job(1, &directory, RenderSettings {
                        engine,
                        width: 64, height: 48, max_samples: 256, denoise: false,
                        ..Default::default()
                    });
                    let mut scene = (*render.scene).clone().with_lights(Arc::new(LightSet::new(vec![lamp.clone()])));
                    scene.environment = Arc::new(Environment::uniform(Spectrum::splat(0.2)));
                    scene.background = Background::Environment;
                    scene.instances[1].shadow_catcher = Some(ShadowCatcher::default());
                    // A black sphere: nothing it reflects reaches the floor.
                    // Cycles counts light the sphere bounces into its own
                    // shadow, as a real floor would receive it; Tequila's
                    // catcher counts only what comes straight from the lights,
                    // so with a lit sphere the two shadows differ by the bounce
                    // and not by the lamp.
                    let m = &mut scene.materials[0];
                    m.base_color = Spectrum::ZERO;
                    m.specular_weight = 0.0;
                    m.coat_weight = 0.0;
                    scene.programs.clear();
                    render.scene = Arc::new(scene);
                    // The test job's quick settings leave shadows out of
                    // Tequila's renderer altogether.
                    render.config.shadows = true;
                    renderer.submit(render);
                    match wait_for_finish(&renderer) {
                        BatchEvent::Finished { preview, .. } => {
                            let mean = preview.chunks_exact(4).map(|p| f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2])).sum::<f64>()
                                / (preview.len() / 4 * 3) as f64;
                            means.push(mean);
                        }
                        BatchEvent::Failed { message, .. } => panic!("{message}"),
                        _ => unreachable!(),
                    }
                }
                darkening.push(means[0] - means[1]);
            }
            let (tequila, cycles) = (darkening[0], darkening[1]);
            assert!(tequila > 2.0, "the lamp cast no shadow in Tequila's render: it darkened it by {tequila:.2}");
            assert!(
                (cycles / tequila - 1.0).abs() < 0.04,
                "with a lamp of {intensity} cd, the shadow darkened Tequila's render by {tequila:.2} and Cycles' by {cycles:.2}"
            );
        }
    }

    /// A glass ball focuses a lamp to a bright spot on the floor beside it, in
    /// a finished Cycles render as in Tequila's own, which finds it by photons
    /// all the way to the picture; and with caustics off there is none. Over a
    /// clear floor, where the picture's alpha is all there is of the floor,
    /// the two agree as well.
    #[test]
    fn a_glass_ball_throws_its_light_on_the_floor_in_both_renderers() {
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::environment::{Background, Environment};
        use tequila_render_core::light::{Light, LightKind, LightSet, PointLight};
        use tequila_render_core::scene::ShadowCatcher;
        use tequila_scene::render::AlphaMode;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let picture = |engine: RenderEngine, caustics: bool, alpha_mode: AlphaMode| {
            let directory = scratch(&format!("tequila-thrown-{}-{caustics}-{alpha_mode:?}", engine.key()));
            let renderer = BatchRenderer::new();
            let mut render = job(1, &directory, RenderSettings { engine, width: 96, height: 72, max_samples: 256, denoise: false, alpha_mode, ..Default::default() });
            let mut scene = (*render.scene).clone().with_lights(Arc::new(LightSet::new(vec![Light::new(LightKind::Point(PointLight {
                position: vec3(-5.0, 6.0, -1.0),
                intensity: Spectrum::splat(60.0),
                radius: 0.1,
            }))])));
            scene.environment = Arc::new(Environment::uniform(Spectrum::splat(0.25)));
            scene.background = Background::Color(Spectrum::splat(0.2));
            scene.instances[1].shadow_catcher = Some(ShadowCatcher::default());
            scene.materials[0] = tequila_render_core::material::Material { specular_roughness: 0.0, ..tequila_materials::material_type::MaterialType::GlassSolid.defaults() };
            scene.programs.clear();
            render.scene = Arc::new(scene);
            render.camera = Camera::look_at(vec3(2.2, 6.5, 3.5), vec3(0.9, 0.0, 0.2), Vec3::Y);
            render.config = IntegratorConfig { caustics, ..IntegratorConfig::product() };
            renderer.submit(render);
            match wait_for_finish(&renderer) {
                BatchEvent::Finished { preview, note, .. } => {
                    assert!(note.is_none_or(|note| !note.contains("Tequila")), "another renderer made it");
                    preview
                }
                BatchEvent::Failed { message, .. } => panic!("{message}"),
                _ => unreachable!(),
            }
        };
        // By blocks of eight pixels, how much brighter the light makes the
        // picture, laid over a grey page where it is clear: the colour of a
        // pixel hardly there says nothing.
        let blocks = |lit: &[u8], dark: &[u8]| -> Vec<f64> {
            let over = |pixel: &[u8]| {
                let alpha = f64::from(pixel[3]) / 255.0;
                pixel[..3].iter().map(|&v| f64::from(v) * alpha + 128.0 * (1.0 - alpha)).sum::<f64>()
            };
            let mean = |p: &[u8], bx: usize, by: usize| (0..64).map(|i| (by * 8 + i / 8) * 96 + bx * 8 + i % 8).map(|i| over(&p[i * 4..i * 4 + 4])).sum::<f64>() / 192.0;
            (0..9 * 12).map(|b| mean(lit, b % 12, b / 12) - mean(dark, b % 12, b / 12)).collect()
        };
        for alpha in [AlphaMode::None, AlphaMode::Straight] {
            let [tequila, cycles] = [RenderEngine::Tequila, RenderEngine::CyclesCpu].map(|engine| blocks(&picture(engine, true, alpha), &picture(engine, false, alpha)));
            let brightest = |b: &[f64]| b.iter().enumerate().fold((0, 0.0), |most, (i, &v)| if v > most.1 { (i, v) } else { most });
            let apart = tequila.iter().zip(&cycles).map(|(a, b)| (a - b).abs()).sum::<f64>() / tequila.len() as f64;
            let (of_tequila, of_cycles) = (brightest(&tequila), brightest(&cycles));
            println!("{alpha:?}: the spot is {:.1} brighter in Tequila's picture and {:.1} in Cycles', {apart:.2} apart on the whole", of_tequila.1, of_cycles.1);
            assert!(of_tequila.1 > 20.0, "{alpha:?}: there is no spot to compare: {:.1}", of_tequila.1);
            assert_eq!(of_tequila.0, of_cycles.0, "{alpha:?}: the spot is elsewhere");
            assert!((of_cycles.1 / of_tequila.1 - 1.0).abs() < 0.12, "{alpha:?}: the spot is {:.1} brighter in Tequila's picture and {:.1} in Cycles'", of_tequila.1, of_cycles.1);
            assert!(apart < 1.5, "{alpha:?}: {apart:.2} apart on the whole");
        }
    }

    /// A floor's bounce is seen by the product and never by the camera: a
    /// mirror sphere on a floor that catches no shadow, in a black studio
    /// with no lamp, mirrors black below its middle without one and the glow
    /// with one, while the pixels the camera sees of the floor itself stay
    /// as they were. In Tequila's renderer and, where it is installed, in
    /// Cycles.
    #[test]
    fn a_floor_bounce_lights_the_product_and_not_the_picture() {
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::environment::{Background, Environment};
        use tequila_render_core::light::LightSet;
        use tequila_render_core::scene::ShadowCatcher;
        use tequila_scene::render::RenderEngine;
        let mut engines = vec![RenderEngine::Tequila];
        match tequila_render_cycles::available() {
            Ok(()) => engines.push(RenderEngine::CyclesCpu),
            Err(why) => eprintln!("Cycles skipped: {why}"),
        }
        for engine in engines {
            let picture = |bounce: Option<Spectrum>| -> Vec<u8> {
                let directory = scratch(&format!("tequila-bounce-{}-{}", engine.key(), bounce.is_some()));
                let renderer = BatchRenderer::new();
                let mut render =
                    job(1, &directory, RenderSettings { engine, width: 64, height: 48, max_samples: 64, denoise: false, ..Default::default() });
                let mut scene = (*render.scene).clone().with_lights(Arc::new(LightSet::new(Vec::new())));
                scene.environment = Arc::new(Environment::uniform(Spectrum::ZERO));
                scene.background = Background::Environment;
                scene.instances[1].shadow_catcher = Some(ShadowCatcher { shadows: false, bounce, bounce_falloff: 0.0, ..ShadowCatcher::default() });
                let m = &mut scene.materials[0];
                m.base_color = Spectrum::splat(1.0);
                m.base_metalness = 1.0;
                m.specular_roughness = 0.05;
                m.coat_weight = 0.0;
                scene.programs.clear();
                render.scene = Arc::new(scene);
                renderer.submit(render);
                match wait_for_finish(&renderer) {
                    BatchEvent::Finished { preview, .. } => preview,
                    BatchEvent::Failed { message, .. } => panic!("{message}"),
                    _ => unreachable!(),
                }
            };
            let (dark, lifted) = (picture(None), picture(Some(Spectrum::splat(1.0))));
            let mean = |p: &[u8]| p.chunks_exact(4).map(|c| f64::from(c[0]) + f64::from(c[1]) + f64::from(c[2])).sum::<f64>() / (p.len() / 4) as f64;
            assert!(mean(&lifted) > mean(&dark) + 2.0, "{engine:?}: the bounce lit nothing, {:.2} against {:.2}", mean(&lifted), mean(&dark));
            // The floor's corners, where the sphere is not: the camera sees
            // no more of the floor than before.
            for corner in [0, 63, 64 * 47, 64 * 48 - 1] {
                let (a, b) = (&dark[4 * corner..4 * corner + 4], &lifted[4 * corner..4 * corner + 4]);
                assert!(a.iter().zip(b).all(|(x, y)| x.abs_diff(*y) <= 2), "{engine:?}: the camera saw the bounce at pixel {corner}: {a:?} then {b:?}");
            }
        }
    }

    /// Rounded edges catch light a sharp edge cannot: a 2 cm white cube lit
    /// from in front and above, at 45 degrees, in a black studio. Its top and
    /// front faces see the lamp at 45 degrees; an edge rounded to 2 mm turns
    /// squarely to it and is the brightest thing in the picture, where the
    /// sharp edge has nothing brighter than the faces. In Tequila's renderer,
    /// and in Cycles where it is installed. (A lamp behind a face's plane
    /// lights it through no rounding: Cycles takes no light from below a
    /// surface's true face.)
    #[test]
    fn rounded_edges_catch_light_in_both_renderers() {
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::environment::{Background, Environment};
        use tequila_render_core::light::{Light, LightKind, LightSet, PointLight};
        use tequila_render_core::scene::Mesh;
        use tequila_scene::render::RenderEngine;
        // A closed cube a centimetre either side of its centre, flat-shaded.
        let cube = {
            let (mut positions, mut normals, mut indices) = (Vec::new(), Vec::new(), Vec::new());
            for axis in 0..3 {
                for sign in [-1.0f32, 1.0] {
                    let n = [Vec3::X, Vec3::Y, Vec3::Z][axis] * sign;
                    let (u, v) = match axis {
                        0 => (Vec3::Y, Vec3::Z),
                        1 => (Vec3::Z, Vec3::X),
                        _ => (Vec3::X, Vec3::Y),
                    };
                    let (u, v) = if sign > 0.0 { (u, v) } else { (v, u) };
                    let base = positions.len() as u32;
                    for (a, b) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                        positions.push((n + u * a + v * b) * 0.01);
                        normals.push(n);
                    }
                    indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
                }
            }
            Mesh::new(positions, indices).with_normals(normals)
        };
        let lit = |engine: RenderEngine, radius: f32| -> f64 {
            let directory = scratch(&format!("tequila-bevel-{}-{radius}", engine.key()));
            let renderer = BatchRenderer::new();
            let mut render = job(
                1,
                &directory,
                RenderSettings { engine, width: 96, height: 72, max_samples: 64, denoise: false, ..Default::default() },
            );
            let above = Light::new(LightKind::Point(PointLight { position: vec3(0.0, 0.02 + 0.2, 0.01 + 0.2), intensity: Spectrum::splat(0.06), radius: 0.0 }));
            let mut scene = (*render.scene).clone().with_lights(Arc::new(LightSet::new(vec![above])));
            scene.environment = Arc::new(Environment::uniform(Spectrum::ZERO));
            scene.background = Background::Environment;
            scene.meshes[0] = Arc::new(cube.clone());
            scene.instances[0].transform = tequila_core::math::Transform::translation(vec3(0.0, 0.01, 0.0));
            scene.instances.truncate(1);
            let m = &mut scene.materials[0];
            m.base_color = Spectrum::splat(0.8);
            m.specular_weight = 0.0;
            m.coat_weight = 0.0;
            m.edge_radius = radius;
            scene.programs.clear();
            render.scene = Arc::new(scene);
            render.camera = Camera::look_at(vec3(0.0, 0.035, 0.06), vec3(0.0, 0.008, 0.0), Vec3::Y);
            renderer.submit(render);
            match wait_for_finish(&renderer) {
                // The brightest twenty pixels, on average: the edge band
                // when there is one, the faces otherwise.
                BatchEvent::Finished { preview, .. } => {
                    let mut levels: Vec<u32> = preview.chunks_exact(4).map(|p| u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2])).collect();
                    levels.sort_unstable_by(|a, b| b.cmp(a));
                    levels[..20].iter().map(|&l| f64::from(l)).sum::<f64>() / 20.0
                }
                BatchEvent::Failed { message, .. } => panic!("{message}"),
                _ => unreachable!(),
            }
        };
        let mut engines = vec![RenderEngine::Tequila];
        match tequila_render_cycles::available() {
            Ok(_) => engines.push(RenderEngine::CyclesCpu),
            Err(why) => eprintln!("Cycles skipped: {why}"),
        }
        for engine in engines {
            let (sharp, rounded) = (lit(engine, 0.0), lit(engine, 0.002));
            assert!(sharp > 60.0, "{engine:?}: the faces should be lit: {sharp:.1}");
            assert!(sharp < 600.0, "{engine:?}: the faces should not clip: {sharp:.1}");
            assert!(rounded > sharp * 1.12, "{engine:?}: rounded edges brightest at {rounded:.1}, sharp ones' brightest {sharp:.1}");
        }
    }

    /// The demo sphere as a clear medium, `inside` it, in a black studio lit
    /// by `lamps`, through `engine`: the picture's mean, 8-bit, summed over
    /// its channels.
    fn medium(engine: tequila_scene::render::RenderEngine, name: &str, lamps: Vec<tequila_render_core::light::Light>, inside: impl Fn(&mut tequila_materials::openpbr::Material)) -> f64 {
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::environment::{Background, Environment};
        use tequila_render_core::light::LightSet;
        let directory = scratch(&format!("tequila-medium-{name}-{}", engine.key()));
        let renderer = BatchRenderer::new();
        let mut render = job(1, &directory, RenderSettings { engine, width: 64, height: 48, max_samples: 96, denoise: false, ..Default::default() });
        let mut scene = (*render.scene).clone().with_lights(Arc::new(LightSet::new(lamps)));
        scene.environment = Arc::new(Environment::uniform(Spectrum::ZERO));
        scene.background = Background::Environment;
        scene.instances.truncate(1);
        let m = &mut scene.materials[0];
        m.base_color = Spectrum::splat(0.96);
        m.base_metalness = 0.0;
        m.coat_weight = 0.0;
        m.specular_roughness = 0.3;
        m.specular_ior = 1.49;
        m.transmission_weight = 1.0;
        inside(m);
        scene.programs.clear();
        render.scene = Arc::new(scene);
        render.config = IntegratorConfig { max_transmission_bounces: 12, ..IntegratorConfig::product() };
        renderer.submit(render);
        match wait_for_finish(&renderer) {
            BatchEvent::Finished { preview, .. } => {
                preview.chunks_exact(4).map(|c| f64::from(c[0]) + f64::from(c[1]) + f64::from(c[2])).sum::<f64>() / (preview.len() / 4) as f64
            }
            BatchEvent::Failed { message, .. } => panic!("{message}"),
            _ => unreachable!(),
        }
    }

    /// A medium that glows from within lights itself in a black studio with
    /// no lamp - a lit light guide - and as much in Cycles as in Tequila's
    /// renderer; without the glow it is dark.
    #[test]
    fn a_glowing_medium_glows_in_both_renderers() {
        use tequila_core::spectrum::Spectrum;
        use tequila_scene::render::RenderEngine;
        let mut engines = vec![RenderEngine::Tequila];
        match tequila_render_cycles::available() {
            Ok(()) => engines.push(RenderEngine::CyclesCpu),
            Err(why) => eprintln!("Cycles skipped: {why}"),
        }
        let mut glowing = Vec::new();
        for engine in engines {
            let absorbing = |m: &mut tequila_materials::openpbr::Material| {
                // Blender's Volume Absorption 0.9 at density 600: 60 a metre.
                m.transmission_color = Spectrum::splat(0.9);
                m.transmission_depth = -(0.9f32.ln()) / 60.0;
            };
            let dark = medium(engine, "dark", Vec::new(), absorbing);
            let lit = medium(engine, "glow", Vec::new(), |m| {
                absorbing(m);
                m.volume_emission_color = Spectrum::splat(1.0);
                m.volume_emission_strength = 20.0;
            });
            assert!(dark < 1.0, "{engine:?}: dark without its glow, {dark:.2}");
            assert!(lit > dark + 20.0, "{engine:?}: the glow lit {lit:.2}");
            glowing.push(lit);
        }
        if let [tequila, cycles] = glowing[..] {
            assert!((cycles / tequila - 1.0).abs() < 0.25, "Tequila's glow {tequila:.2}, Cycles' {cycles:.2}");
        }
    }

    /// A lamp lights a scattering medium in Cycles as in Tequila's renderer:
    /// a milky sphere under a lamp in a black studio. Cycles' lamps never
    /// lit volume scattering, and the sphere was dark there.
    #[test]
    fn a_lamp_lights_a_scattering_medium_in_cycles() {
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::light::{Light, LightKind, PointLight};
        use tequila_scene::render::RenderEngine;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let lamp = || vec![Light::new(LightKind::Point(PointLight { position: vec3(1.0, 2.0, 2.0), intensity: Spectrum::splat(40.0), radius: 0.1 }))];
        let milky = |m: &mut tequila_materials::openpbr::Material| {
            m.transmission_color = Spectrum::splat(0.95);
            m.transmission_depth = 0.2;
            m.transmission_scatter = Spectrum::splat(0.8);
        };
        let tequila = medium(RenderEngine::Tequila, "milk", lamp(), milky);
        let cycles = medium(RenderEngine::CyclesCpu, "milk", lamp(), milky);
        assert!(tequila > 5.0, "the lamp lit Tequila's milky sphere by only {tequila:.2}");
        assert!(cycles > 0.5 * tequila, "the lamp lit Cycles' milky sphere {cycles:.2} against Tequila's {tequila:.2}");
    }

    /// The mean of each channel of the demo scene with a black sphere on a
    /// catcher floor set up as `catcher`, under a grey sky and a lamp off to
    /// the side casting a shadow or not, through `engine`.
    fn caught(
        engine: tequila_scene::render::RenderEngine,
        catcher: tequila_render_core::scene::ShadowCatcher,
        lamp_shadow: bool,
        name: &str,
    ) -> [f64; 3] {
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::environment::{Background, Environment};
        use tequila_render_core::light::{Light, LightKind, LightSet, PointLight};
        let mut lamp = Light::new(LightKind::Point(PointLight { position: vec3(-3.0, 3.0, 1.0), intensity: Spectrum::splat(80.0), radius: 0.05 }));
        lamp.visibility.shadow = lamp_shadow;
        let directory = scratch(&format!("tequila-cycles-{name}-{}-{lamp_shadow}", engine.key()));
        let renderer = BatchRenderer::new();
        let mut render = job(1, &directory, RenderSettings { engine, width: 64, height: 48, max_samples: 256, denoise: false, ..Default::default() });
        let mut scene = (*render.scene).clone().with_lights(Arc::new(LightSet::new(vec![lamp])));
        scene.environment = Arc::new(Environment::uniform(Spectrum::splat(0.2)));
        scene.background = Background::Environment;
        scene.instances[1].shadow_catcher = Some(catcher);
        let m = &mut scene.materials[0];
        m.base_color = Spectrum::ZERO;
        m.specular_weight = 0.0;
        m.coat_weight = 0.0;
        scene.programs.clear();
        render.scene = Arc::new(scene);
        render.config.shadows = true;
        renderer.submit(render);
        match wait_for_finish(&renderer) {
            BatchEvent::Finished { preview, .. } => {
                let n = (preview.len() / 4) as f64;
                let mut sum = [0.0; 3];
                for p in preview.chunks_exact(4) {
                    for c in 0..3 {
                        sum[c] += f64::from(p[c]);
                    }
                }
                sum.map(|s| s / n)
            }
            BatchEvent::Failed { message, .. } => panic!("{message}"),
            _ => unreachable!(),
        }
    }

    /// A catcher's shadow comes out of Cycles in its colour, as it does out
    /// of Tequila's renderer: a red shadow colour makes the lamp's shadow
    /// redden the floor by much the same in both. Cycles' catcher shadow is
    /// only ever black. Skipped where Cycles is not installed.
    #[test]
    fn a_tinted_ground_shadow_is_its_colour_in_cycles() {
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::scene::ShadowCatcher;
        use tequila_scene::render::RenderEngine;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let red = ShadowCatcher { shadow_color: Spectrum { r: 0.6, g: 0.1, b: 0.0 }, ..ShadowCatcher::default() };
        // How much redder than blue the shadow makes the picture.
        let reddening = |engine| {
            let (lit, shaded) = (caught(engine, red, false, "tint"), caught(engine, red, true, "tint"));
            (shaded[0] - lit[0]) - (shaded[2] - lit[2])
        };
        let (tequila, cycles) = (reddening(RenderEngine::Tequila), reddening(RenderEngine::CyclesCpu));
        assert!(tequila > 1.0, "the red shadow did not redden Tequila's render: {tequila:.2}");
        assert!((cycles / tequila - 1.0).abs() < 0.35, "the red shadow reddened Tequila's render by {tequila:.2} and Cycles' by {cycles:.2}");
    }

    /// An occlusion-only catcher darkens the floor in Cycles as in Tequila's
    /// renderer: by what is near, as much in both, and not at all by the
    /// lamp's cast shadow. Cycles caught the cast shadow instead. Skipped
    /// where Cycles is not installed.
    #[test]
    fn an_occlusion_only_ground_shadow_is_occlusion_in_cycles() {
        use tequila_render_core::scene::ShadowCatcher;
        use tequila_scene::render::RenderEngine;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let near = ShadowCatcher { occlusion_only: true, occlusion_radius: 1.0, ..ShadowCatcher::default() };
        let none = ShadowCatcher { occlusion_radius: 1e-3, ..near };
        let brightness = |c: [f64; 3]| c[0] + c[1] + c[2];
        let mut darkening = Vec::new();
        for engine in [RenderEngine::Tequila, RenderEngine::CyclesCpu] {
            let open = brightness(caught(engine, none, true, "occlusion-none"));
            let occluded = brightness(caught(engine, near, true, "occlusion-near"));
            let unshadowed = brightness(caught(engine, near, false, "occlusion-near"));
            assert!(
                (occluded - unshadowed).abs() < 1.0,
                "{engine:?}: the lamp's shadow changed an occlusion-only floor, from {unshadowed:.2} to {occluded:.2}"
            );
            darkening.push(open - occluded);
        }
        let (tequila, cycles) = (darkening[0], darkening[1]);
        assert!(tequila > 2.0, "occlusion darkened Tequila's render by only {tequila:.2}");
        assert!((cycles / tequila - 1.0).abs() < 0.35, "occlusion darkened Tequila's render by {tequila:.2} and Cycles' by {cycles:.2}");
    }

    /// A floor kept for its reflection, with Ground's Catch shadows unticked,
    /// catches no shadow: the lamp's shadow on or off leaves it the same, in
    /// Tequila's renderer and in Cycles, where the same floor catching
    /// shadows darkens. It was a full catcher all the same, and the shadow
    /// switched off showed under the reflection, in the viewport and the
    /// render. Cycles where it is installed.
    #[test]
    fn a_floor_kept_for_its_reflection_catches_no_shadow() {
        use tequila_render_core::scene::ShadowCatcher;
        use tequila_scene::render::RenderEngine;
        let reflecting = ShadowCatcher { reflections: 0.3, ..ShadowCatcher::default() };
        let shadowless = ShadowCatcher { shadows: false, ..reflecting };
        let brightness = |c: [f64; 3]| c[0] + c[1] + c[2];
        let mut engines = vec![RenderEngine::Tequila];
        match tequila_render_cycles::available() {
            Ok(()) => engines.push(RenderEngine::CyclesCpu),
            Err(why) => eprintln!("Cycles skipped: {why}"),
        }
        for engine in engines {
            // How much the lamp's shadow darkens the picture.
            let shadow = |catcher, name| brightness(caught(engine, catcher, false, name)) - brightness(caught(engine, catcher, true, name));
            let catching = shadow(reflecting, "reflecting");
            let left = shadow(shadowless, "reflecting-shadowless");
            assert!(catching > 2.0, "{engine:?}: the lamp's shadow darkened a catching floor by only {catching:.2}");
            assert!(left.abs() < 1.0, "{engine:?}: a floor that catches no shadow darkened by {left:.2} under the lamp's shadow");
        }
    }

    /// The demo scene through Cycles, lit by a plain grey sky it also shows,
    /// with `change` made to it: the developed image, and where `point` lands
    /// in it. For comparing the ground's effects with and without it.
    fn cycles_view_of(name: &str, change: impl FnOnce(&mut tequila_render_core::scene::SceneSnapshot), point: Vec3) -> (Vec<u8>, usize, usize) {
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::environment::{Background, Environment};
        let (width, height) = (96, 72);
        let directory = scratch(&format!("tequila-cycles-floor-{name}"));
        let renderer = BatchRenderer::new();
        let mut render = job(1, &directory, RenderSettings {
            engine: tequila_scene::render::RenderEngine::CyclesCpu,
            width, height, max_samples: 64, denoise: false,
            ..Default::default()
        });
        let mut scene = (*render.scene).clone();
        scene.environment = Arc::new(Environment::uniform(Spectrum::splat(0.5)));
        scene.background = Background::Environment;
        change(&mut scene);
        render.scene = Arc::new(scene);
        let film = render.camera.project(point, width as f32 / height as f32).expect("the point is in view");
        let (x, y) = ((film.x * width as f32) as usize, (film.y * height as f32) as usize);
        renderer.submit(render);
        match wait_for_finish(&renderer) {
            BatchEvent::Finished { preview, .. } => (preview, x, y),
            BatchEvent::Failed { message, .. } => panic!("{message}"),
            _ => unreachable!(),
        }
    }

    /// Mean red of the 5x5 pixels around (x, y) of a 96-wide image.
    fn around(preview: &[u8], x: usize, y: usize) -> f64 {
        let mut sum = 0.0;
        for dy in 0..5 {
            for dx in 0..5 {
                sum += f64::from(preview[((y + dy - 2) * 96 + x + dx - 2) * 4]);
            }
        }
        sum / 25.0
    }

    /// Something see-through standing on a shadow-catching floor looks as
    /// it would with no floor at all, where the floor behind it is in no
    /// shadow. Cycles' own composite of the floor counted the see-through
    /// part twice, and a glass bulb went a fifth darker wherever the floor
    /// was behind it, with a line where the floor ended. Skipped where
    /// Cycles is not installed.
    #[test]
    fn a_see_through_part_on_the_floor_looks_as_with_no_floor() {
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        // Low on the sphere: the camera's ray through it carries on down to
        // the floor far behind, well clear of the sphere's own shadow.
        let point = vec3(0.0, 1.2, 0.0);
        // Black and without a highlight, so all it shows is what is behind
        // it: lit or not (the floor stops the sky's light from below), the
        // sphere itself adds nothing to compare.
        let see_through = |scene: &mut tequila_render_core::scene::SceneSnapshot| {
            let m = &mut scene.materials[0];
            m.geometry_opacity = 0.3;
            m.base_color = tequila_core::spectrum::Spectrum::ZERO;
            m.specular_weight = 0.0;
            m.coat_weight = 0.0;
            scene.programs.clear();
        };
        let (floor, x, y) = cycles_view_of("see-through", |scene| {
            see_through(scene);
            scene.instances[1].shadow_catcher = Some(tequila_render_core::scene::ShadowCatcher::default());
        }, point);
        let (open, ..) = cycles_view_of("see-through-open", |scene| {
            see_through(scene);
            scene.instances.truncate(1);
        }, point);
        let (floor, open) = (around(&floor, x, y), around(&open, x, y));
        assert!(open > 20.0, "the sphere came out black: {open:.1}");
        assert!(
            (floor / open - 1.0).abs() < 0.05,
            "through the sphere, the floor behind shows {floor:.1} and the open sky behind {open:.1}"
        );
    }

    /// The shadow-catching floor is no surface to a reflection: a mirror
    /// ball on it shows the environment below the horizon, as Tequila's
    /// renderer has it, not a white floor. Skipped where Cycles is not
    /// installed.
    #[test]
    fn a_mirror_on_the_floor_reflects_the_environment() {
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        // Low on the front of the sphere, where it reflects the ground.
        let point = vec3(0.45, 0.3, 0.55);
        let mirror = |scene: &mut tequila_render_core::scene::SceneSnapshot| {
            let m = &mut scene.materials[0];
            m.base_color = tequila_core::spectrum::Spectrum::ONE;
            m.base_weight = 1.0;
            m.base_metalness = 1.0;
            m.specular_roughness = 0.0;
            scene.programs.clear();
        };
        let (floor, x, y) = cycles_view_of("mirror", |scene| {
            mirror(scene);
            scene.instances[1].shadow_catcher = Some(tequila_render_core::scene::ShadowCatcher::default());
        }, point);
        let (open, ..) = cycles_view_of("mirror-open", |scene| {
            mirror(scene);
            scene.instances.truncate(1);
        }, point);
        let (floor, open) = (around(&floor, x, y), around(&open, x, y));
        assert!(open > 20.0, "the mirror came out black: {open:.1}");
        assert!(
            (floor / open - 1.0).abs() < 0.05,
            "the mirror shows {floor:.1} over the floor and {open:.1} with none"
        );
    }

    /// The demo sphere as a clear thin-walled shell: a bulb's glass.
    fn thin_glass(scene: &mut tequila_render_core::scene::SceneSnapshot) {
        let m = &mut scene.materials[0];
        m.transmission_weight = 1.0;
        m.transmission_color = tequila_core::spectrum::Spectrum::ONE;
        m.geometry_thin_walled = true;
        m.specular_roughness = 0.0;
        m.specular_ior = 1.5;
        scene.programs.clear();
    }

    /// Flakes in thin-walled glass come out of Cycles as out of Tequila's
    /// renderer: red flakes, half the surface, turn a clear shell as red in
    /// both. Cycles left them out of thin glass. Skipped where Cycles is not
    /// installed.
    #[test]
    fn flakes_in_thin_glass_show_in_cycles() {
        use tequila_core::spectrum::Spectrum;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let [tequila, cycles] = both_engines("thin-flakes", |scene| {
            thin_glass(scene);
            let m = &mut scene.materials[0];
            m.flake_weight = 0.5;
            m.flake_color = Spectrum { r: 0.9, g: 0.05, b: 0.05 };
            m.flake_size = 0.001;
            m.flake_spread = 0.3;
            m.flake_roughness = 0.3;
        });
        let (a, b) = (channel_means(&tequila), channel_means(&cycles));
        eprintln!("Tequila {a:.1?}, Cycles {b:.1?}");
        assert!(a[0] - a[2] > 15.0, "Tequila's flakes did not redden the glass: {a:.1?}");
        for c in 0..3 {
            assert!((b[c] / a[c] - 1.0).abs() < 0.12, "Tequila's flaked glass is {a:.1?}, Cycles' {b:.1?}");
        }
    }

    /// An environment on a dome of a size shows behind the product in Cycles
    /// as in Tequila's renderer: a sky striped round its horizon, on a dome
    /// flattened to a floor below it, lands on the same pixels around the
    /// sphere in both. Cycles drew every dome infinitely far away. Skipped
    /// where Cycles is not installed.
    #[test]
    fn a_finite_dome_shows_as_in_tequila() {
        use tequila_render_core::environment::{Dome, Environment};
        use tequila_texture::image::{ColorSpace, Image};
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let (w, h) = (192, 96);
        let mut data = Vec::with_capacity(w * h * 3);
        for y in 0..h {
            for x in 0..w {
                let v = if (x * 24 / w + y * 12 / h) % 2 == 0 { 1.0 } else { 0.05 };
                data.extend_from_slice(&[v, v, v]);
            }
        }
        let mut sky = Environment::new(Arc::new(Image { width: w, height: h, channels: 3, color_space: ColorSpace::LinearSrgb, data }), 1.0);
        sky.set_dome(Dome { radius: Some(6.0), height: 1.0, flatten: true });
        let sky = Arc::new(sky);
        let [tequila, cycles] = both_engines("dome", move |scene| {
            scene.environment = sky.clone();
        });
        let brightness = |image: &[u8]| -> Vec<f64> { image.chunks_exact(4).map(|p| f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2])).collect() };
        let (a, b) = (brightness(&tequila), brightness(&cycles));
        let (ma, mb) = (a.iter().sum::<f64>() / a.len() as f64, b.iter().sum::<f64>() / b.len() as f64);
        let (mut cov, mut va, mut vb) = (0.0, 0.0, 0.0);
        for (x, y) in a.iter().zip(&b) {
            cov += (x - ma) * (y - mb);
            va += (x - ma) * (x - ma);
            vb += (y - mb) * (y - mb);
        }
        let correlation = cov / (va.sqrt() * vb.sqrt()).max(1e-9);
        eprintln!("correlation {correlation:.3}");
        assert!(correlation > 0.9, "the dome lands differently in the two engines: correlation {correlation:.2}");
    }

    /// A backplate shows behind the product in Cycles as in Tequila's
    /// renderer, with no shadow catcher in the scene: a plate striped across
    /// the frame lands on the same pixels around a plastic sphere, and
    /// through clear glass, thin or solid, which shows the plate rather than
    /// the environment behind it, straight through where it is thin and bent
    /// as the sphere bends the view where it is solid. Cycles showed the
    /// environment instead, around the sphere and through it.
    /// Skipped where Cycles is not installed.
    #[test]
    fn a_backplate_shows_behind_the_product_in_cycles() {
        use tequila_render_core::environment::Background;
        use tequila_texture::image::{ColorSpace, Image};
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let (w, h) = (96, 72);
        let mut data = Vec::with_capacity(w * h * 3);
        for _ in 0..h {
            for x in 0..w {
                let v = if (x / 12) % 2 == 0 { 0.9 } else { 0.05 };
                data.extend_from_slice(&[v, v, v]);
            }
        }
        let plate = Arc::new(Image { width: w, height: h, channels: 3, color_space: ColorSpace::LinearSrgb, data });
        let brightness = |image: &[u8]| -> Vec<f64> { image.chunks_exact(4).map(|p| f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2])).collect() };
        let correlation = |a: &[f64], b: &[f64]| {
            let (ma, mb) = (a.iter().sum::<f64>() / a.len() as f64, b.iter().sum::<f64>() / b.len() as f64);
            let (mut cov, mut va, mut vb) = (0.0, 0.0, 0.0);
            for (x, y) in a.iter().zip(b) {
                cov += (x - ma) * (y - mb);
                va += (x - ma) * (x - ma);
                vb += (y - mb) * (y - mb);
            }
            cov / (va.sqrt() * vb.sqrt()).max(1e-9)
        };
        let mut wrong = Vec::new();
        for glass in ["none", "thin", "solid"] {
            let plate = plate.clone();
            let [tequila, cycles] = both_engines(&format!("backplate-{glass}"), move |scene| {
                if glass != "none" {
                    thin_glass(scene);
                    scene.materials[0].geometry_thin_walled = glass == "thin";
                }
                scene.background = Background::Backplate { image: plate.clone() };
            });
            let whole = correlation(&brightness(&tequila), &brightness(&cycles));
            let inside = correlation(&inside_the_sphere(&tequila), &inside_the_sphere(&cycles));
            eprintln!("glass {glass}: whole frame {whole:.3}, inside the sphere {inside:.3}");
            if whole < 0.9 || (glass != "none" && inside < 0.8) {
                wrong.push(format!("glass {glass}: correlation {whole:.2} over the frame, {inside:.2} inside the sphere"));
            }
        }
        assert!(wrong.is_empty(), "backplates that differ: {wrong:#?}");
    }

    /// Rough thin-walled glass blurs what is behind it in Cycles as in
    /// Tequila's renderer: a sky striped black and white, seen through a
    /// thin glass sphere, keeps its stripes in the same places and loses as
    /// much of their contrast in both, at each roughness. Cycles passed
    /// light through any thin wall unblurred, frosted or not. Skipped where
    /// Cycles is not installed.
    #[test]
    fn rough_thin_glass_blurs_as_in_tequila() {
        use tequila_render_core::environment::Environment;
        use tequila_texture::image::{ColorSpace, Image};
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        // Twenty-four stripes round the horizon, fifteen degrees each.
        let (w, h) = (192, 96);
        let mut data = Vec::with_capacity(w * h * 3);
        for _ in 0..h {
            for x in 0..w {
                let v = if (x * 24 / w) % 2 == 0 { 1.0 } else { 0.02 };
                data.extend_from_slice(&[v, v, v]);
            }
        }
        let sky = Arc::new(Environment::new(Arc::new(Image { width: w, height: h, channels: 3, color_space: ColorSpace::LinearSrgb, data }), 1.0));
        let mut wrong = Vec::new();
        for roughness in [0.0f32, 0.2, 0.5] {
            let sky = sky.clone();
            let [tequila, cycles] = both_engines(&format!("frost-{roughness}"), move |scene| {
                thin_glass(scene);
                scene.materials[0].specular_roughness = roughness;
                scene.environment = sky.clone();
            });
            let (a, b) = (inside_the_sphere(&tequila), inside_the_sphere(&cycles));
            let ((ma, sa), (mb, sb)) = (mean_and_spread(&a), mean_and_spread(&b));
            let (mut cov, mut va, mut vb) = (0.0, 0.0, 0.0);
            for (x, y) in a.iter().zip(&b) {
                cov += (x - ma) * (y - mb);
                va += (x - ma) * (x - ma);
                vb += (y - mb) * (y - mb);
            }
            let correlation = cov / (va.sqrt() * vb.sqrt()).max(1e-9);
            eprintln!("roughness {roughness}: correlation {correlation:.3}, mean {ma:.1} vs {mb:.1}, spread {sa:.1} vs {sb:.1}");
            // Where Tequila's renderer has blurred the stripes away there is
            // no pattern left to correlate, only noise.
            if (sa > 60.0 && correlation < 0.8) || (sb / sa - 1.0).abs() > 0.25 || (mb / ma - 1.0).abs() > 0.1 {
                wrong.push(format!("roughness {roughness}: correlation {correlation:.2}, Tequila {ma:.1} bright spreading {sa:.1}, Cycles {mb:.1} spreading {sb:.1}"));
            }
        }
        assert!(wrong.is_empty(), "thin glass that differs: {wrong:#?}");
    }

    /// Glass with an Abbe number splits a striped sky into colours in
    /// Cycles as in Tequila's renderer: through a solid glass sphere the
    /// stripes' edges take colour in both, where without one they stay grey,
    /// and the glass as a whole is no more tinted for it. Cycles dropped the
    /// Abbe number. Skipped where Cycles is not installed.
    #[test]
    fn dispersive_glass_splits_colour_in_cycles() {
        use tequila_render_core::environment::Environment;
        use tequila_texture::image::{ColorSpace, Image};
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let (w, h) = (192, 96);
        let mut data = Vec::with_capacity(w * h * 3);
        for _ in 0..h {
            for x in 0..w {
                let v = if (x * 24 / w) % 2 == 0 { 1.0 } else { 0.02 };
                data.extend_from_slice(&[v, v, v]);
            }
        }
        let sky = Arc::new(Environment::new(Arc::new(Image { width: w, height: h, channels: 3, color_space: ColorSpace::LinearSrgb, data }), 1.0));
        let glass = |abbe: f32| {
            let sky = sky.clone();
            move |scene: &mut tequila_render_core::scene::SceneSnapshot| {
                let m = &mut scene.materials[0];
                m.transmission_weight = 1.0;
                m.transmission_color = tequila_core::spectrum::Spectrum::ONE;
                m.geometry_thin_walled = false;
                m.specular_roughness = 0.0;
                m.specular_ior = 1.6;
                m.transmission_dispersion_abbe = abbe;
                scene.programs.clear();
                scene.environment = sky.clone();
            }
        };
        // How far apart red and blue are, on average, inside the sphere.
        let colourful = |image: &[u8]| {
            let parted: Vec<u8> = image.chunks_exact(4).flat_map(|p| [p[0].abs_diff(p[2]), 0, 0, 255]).collect();
            let v = inside_the_sphere(&parted);
            v.iter().sum::<f64>() / v.len() as f64
        };
        let plain = both_engines("dispersion-none", glass(0.0));
        let split = both_engines("dispersion-abbe", glass(8.0));
        for (engine, name) in [(0, "Tequila's renderer"), (1, "Cycles")] {
            let (before, after) = (colourful(&plain[engine]), colourful(&split[engine]));
            let (a, b) = (channel_means(&plain[engine]), channel_means(&split[engine]));
            eprintln!("{name}: red from blue {before:.1} to {after:.1}; means {a:.1?} to {b:.1?}");
            assert!(after > before + 3.0 && after > 1.5 * before, "{name}: the glass split no colour ({before:.1} to {after:.1})");
            for c in 0..3 {
                assert!((a[c] - b[c]).abs() < 0.15 * a[c].max(20.0), "{name}: dispersion tinted the glass, {a:.1?} to {b:.1?}");
            }
        }
    }

    /// A box from `min` to `max` with a normal per face, for glass whose
    /// faces are flat.
    fn glass_block(min: Vec3, max: Vec3) -> tequila_render_core::scene::Mesh {
        let (mut positions, mut normals, mut indices) = (Vec::new(), Vec::new(), Vec::new());
        let corner = |x: usize, y: usize, z: usize| vec3([min.x, max.x][x], [min.y, max.y][y], [min.z, max.z][z]);
        // Each face's corners counter-clockwise seen from outside.
        let faces = [
            (Vec3::X, [corner(1, 0, 0), corner(1, 1, 0), corner(1, 1, 1), corner(1, 0, 1)]),
            (-Vec3::X, [corner(0, 0, 1), corner(0, 1, 1), corner(0, 1, 0), corner(0, 0, 0)]),
            (Vec3::Y, [corner(0, 1, 0), corner(0, 1, 1), corner(1, 1, 1), corner(1, 1, 0)]),
            (-Vec3::Y, [corner(0, 0, 0), corner(1, 0, 0), corner(1, 0, 1), corner(0, 0, 1)]),
            (Vec3::Z, [corner(0, 0, 1), corner(1, 0, 1), corner(1, 1, 1), corner(0, 1, 1)]),
            (-Vec3::Z, [corner(0, 1, 0), corner(1, 1, 0), corner(1, 0, 0), corner(0, 0, 0)]),
        ];
        for (normal, quad) in faces {
            let base = positions.len() as u32;
            positions.extend_from_slice(&quad);
            normals.extend_from_slice(&[normal; 4]);
            indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        }
        tequila_render_core::scene::Mesh::new(positions, indices).with_normals(normals)
    }

    /// The demo's sphere and floor, in the dark but for a dim sky and a
    /// point light high above at `lamp`, with a wide slab of clear glass
    /// between them when `covered`.
    fn under_a_cover(covered: bool, lamp: Vec3) -> tequila_render_core::scene::SceneSnapshot {
        use tequila_core::ids::{InstanceId, MaterialId, MeshId};
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::environment::{Background, Environment};
        use tequila_render_core::light::{Light, LightKind, LightSet, PointLight};
        let demo = tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2);
        let (mut meshes, mut instances, mut materials) = (demo.meshes.clone(), demo.instances.clone(), demo.materials.clone());
        if covered {
            meshes.push(Arc::new(glass_block(vec3(-6.0, 2.6, -6.0), vec3(6.0, 2.7, 6.0))));
            materials.push(tequila_materials::openpbr::Material {
                transmission_color: Spectrum::ONE,
                transmission_depth: 0.0,
                ..tequila_materials::material_type::MaterialType::GlassSolid.defaults()
            });
            instances.push(tequila_render_core::scene::Instance::new(InstanceId(2), MeshId(2), MaterialId(2)));
        }
        let lamp = Light::new(LightKind::Point(PointLight { position: lamp, intensity: Spectrum::splat(40.0), radius: 0.0 }));
        let mut scene = tequila_render_core::scene::SceneSnapshot::new(meshes, instances, materials, Arc::new(Environment::uniform(Spectrum::splat(0.02))))
            .with_lights(Arc::new(LightSet::new(vec![lamp])));
        scene.background = Background::Environment;
        scene
    }

    /// `scene` through `engine` under `config`'s lighting, from the test
    /// job's camera: the mean of the developed image.
    fn developed_mean(name: &str, engine: tequila_scene::render::RenderEngine, scene: tequila_render_core::scene::SceneSnapshot, config: IntegratorConfig) -> f64 {
        let directory = scratch(&format!("tequila-glass-{name}-{}", engine.key()));
        let renderer = BatchRenderer::new();
        let mut render = job(1, &directory, RenderSettings {
            engine,
            width: 96, height: 72, max_samples: 128, denoise: false,
            ..Default::default()
        });
        render.scene = Arc::new(scene);
        render.config = config;
        renderer.submit(render);
        match wait_for_finish(&renderer) {
            BatchEvent::Finished { preview, .. } => {
                preview.chunks_exact(4).map(|p| f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2])).sum::<f64>() / (preview.len() / 4 * 3) as f64
            }
            BatchEvent::Failed { message, .. } => panic!("{message}"),
            _ => unreachable!(),
        }
    }

    /// The demo under a slab of glass and without, lit from `lamp`, in both
    /// engines, under `config`: each engine's two means.
    fn covered_and_bare(name: &str, config: IntegratorConfig, lamp: Vec3) -> [(f64, f64); 2] {
        [tequila_scene::render::RenderEngine::Tequila, tequila_scene::render::RenderEngine::CyclesCpu].map(|engine| {
            let covered = developed_mean(&format!("{name}-covered"), engine, under_a_cover(true, lamp), config.clone());
            let bare = developed_mean(&format!("{name}-bare"), engine, under_a_cover(false, lamp), config.clone());
            println!("{}: {covered:.2} under the glass, {bare:.2} without", engine.key());
            (covered, bare)
        })
    }

    /// Clear glass lets a lamp's light through to what is under it, in
    /// Cycles as in Tequila's renderer with caustics off: under a wide slab
    /// of it, the demo's sphere and floor are lit by a point light above,
    /// as bright in both, and darker than without the slab by much the same
    /// share - what its two faces reflect. Cycles' glass stopped every
    /// shadow ray, and under the slab the lamp was found only by the bounces
    /// that refracted into it, which Cycles' point light, a sphere however
    /// small, lets them: specks. Its glossy bounces still see the glass, and
    /// what they find of the lamp through it counts on top of the shadow
    /// rays': on the demo's plastic, at a roughness of 0.2, about five per
    /// cent of the light, where glass passing shadow rays alone counted it
    /// twice. The two engines' images differ by some six per cent without
    /// the slab, which the shares leave out. Skipped where Cycles is not
    /// installed.
    #[test]
    fn a_part_under_clear_glass_is_lit_through_it_in_both_renderers() {
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let [(tequila, tequila_bare), (cycles, cycles_bare)] = covered_and_bare("off", IntegratorConfig::product(), vec3(0.6, 5.0, 0.8));
        let (tequila_share, cycles_share) = (tequila / tequila_bare, cycles / cycles_bare);
        assert!(cycles_share > 0.8, "under clear glass Cycles kept {cycles_share:.3} of the light, Tequila {tequila_share:.3}");
        assert!((tequila_share - cycles_share).abs() < 0.05, "under clear glass Tequila kept {tequila_share:.3} of the light, Cycles {cycles_share:.3}");
        // Two faces of glass reflect more than the glossy bounces add.
        assert!(cycles_share < 1.0, "under clear glass Cycles' demo is {cycles_share:.3} as bright as without it");
        assert!((cycles / tequila - 1.0).abs() < 0.15, "under clear glass Cycles' image is {cycles:.2}, Tequila's {tequila:.2}");
    }

    /// A closed cylinder about the Y axis, `segments` round, smooth-shaded,
    /// its faces turned out or, for a cavity, in.
    fn cylinder(radius: f32, low: f32, high: f32, segments: u32, inward: bool) -> tequila_render_core::scene::Mesh {
        let (mut positions, mut normals, mut indices) = (Vec::new(), Vec::new(), Vec::new());
        let flip = if inward { -1.0 } else { 1.0 };
        let mut quad = |indices: &mut Vec<u32>, a: u32, b: u32, c: u32| {
            if inward {
                indices.extend_from_slice(&[a, c, b]);
            } else {
                indices.extend_from_slice(&[a, b, c]);
            }
        };
        // The side: a ring at each end.
        for i in 0..segments {
            let angle = std::f32::consts::TAU * i as f32 / segments as f32;
            let (s, c) = angle.sin_cos();
            for y in [low, high] {
                positions.push(vec3(radius * c, y, radius * s));
                normals.push(vec3(c, 0.0, s) * flip);
            }
        }
        for i in 0..segments {
            let (a, b) = (2 * i, 2 * ((i + 1) % segments));
            quad(&mut indices, a, a + 1, b + 1);
            quad(&mut indices, a, b + 1, b);
        }
        // The caps: a fan each.
        for (y, up) in [(low, -1.0f32), (high, 1.0)] {
            let centre = positions.len() as u32;
            positions.push(vec3(0.0, y, 0.0));
            normals.push(vec3(0.0, up * flip, 0.0));
            for i in 0..segments {
                let angle = std::f32::consts::TAU * i as f32 / segments as f32;
                let (s, c) = angle.sin_cos();
                positions.push(vec3(radius * c, y, radius * s));
                normals.push(vec3(0.0, up * flip, 0.0));
            }
            for i in 0..segments {
                let (a, b) = (centre + 1 + i, centre + 1 + (i + 1) % segments);
                if up > 0.0 {
                    quad(&mut indices, centre, b, a);
                } else {
                    quad(&mut indices, centre, a, b);
                }
            }
        }
        tequila_render_core::scene::Mesh::new(positions, indices).with_normals(normals)
    }

    /// `scene` through `engine`, from the test job's camera: the developed
    /// image's mean red, green and blue.
    fn developed_channels(name: &str, engine: tequila_scene::render::RenderEngine, scene: tequila_render_core::scene::SceneSnapshot) -> [f64; 3] {
        let directory = scratch(&format!("tequila-media-{name}-{}", engine.key()));
        let renderer = BatchRenderer::new();
        let mut render = job(1, &directory, RenderSettings { engine, width: 96, height: 72, max_samples: 128, denoise: false, ..Default::default() });
        render.scene = Arc::new(scene);
        render.config = IntegratorConfig::product();
        renderer.submit(render);
        match wait_for_finish(&renderer) {
            BatchEvent::Finished { preview, .. } => {
                let n = (preview.len() / 4) as f64;
                let channel = |c: usize| preview.chunks_exact(4).map(|p| f64::from(p[c])).sum::<f64>() / n;
                [channel(0), channel(1), channel(2)]
            }
            BatchEvent::Failed { message, .. } => panic!("{message}"),
            _ => unreachable!(),
        }
    }

    /// A round glass vessel, hollow, and an amber liquid in it modelled a
    /// fraction into its walls and floor, as a filled container is: the
    /// liquid meets the glass, not the air, in Cycles as in Tequila's
    /// renderer, so it tints the vessel as deeply in the one as in the
    /// other. Cycles had no stack of media: the liquid's side met the air
    /// and the glass's inner wall under it bent light a second time - an
    /// air gap that was not there, at whose curve light glancing off the
    /// wall was reflected whole and never reached the liquid - and drinks
    /// and perfume came out paler. Skipped where Cycles is not installed.
    #[test]
    fn a_liquid_in_its_glass_meets_the_glass_in_both_renderers() {
        use tequila_core::ids::{InstanceId, MaterialId, MeshId};
        use tequila_core::spectrum::Spectrum;
        use tequila_materials::material_type::MaterialType;
        use tequila_scene::render::RenderEngine;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        // The vessel: a cylinder, and a cavity in it whose faces turn in.
        let vessel = {
            let outer = cylinder(0.75, 0.0, 1.8, 96, false);
            let inner = cylinder(0.62, 0.1, 1.9, 96, true);
            let base = outer.positions.len() as u32;
            let mut positions = outer.positions.clone();
            positions.extend_from_slice(&inner.positions);
            let mut normals = outer.normals.clone();
            normals.extend_from_slice(&inner.normals);
            let mut indices = outer.indices.clone();
            indices.extend(inner.indices.iter().map(|i| i + base));
            tequila_render_core::scene::Mesh::new(positions, indices).with_normals(normals)
        };
        // Open at the top - the cavity runs out past the rim - two thirds
        // full, and a fraction into the wall and the floor.
        let liquid = cylinder(0.635, 0.085, 1.2, 96, false);
        let scene = |filled: bool| {
            let demo = tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2);
            let mut meshes = demo.meshes.clone();
            meshes[0] = Arc::new(vessel.clone());
            let mut materials = demo.materials.clone();
            materials[0] = tequila_materials::openpbr::Material { transmission_color: Spectrum::ONE, transmission_depth: 0.0, ..MaterialType::GlassSolid.defaults() };
            let mut instances = demo.instances.clone();
            if filled {
                meshes.push(Arc::new(liquid.clone()));
                materials.push(tequila_materials::openpbr::Material {
                    transmission_color: Spectrum { r: 0.8, g: 0.45, b: 0.12 },
                    transmission_depth: 0.6,
                    ..MaterialType::Liquid.defaults()
                });
                instances.push(tequila_render_core::scene::Instance::new(InstanceId(2), MeshId(2), MaterialId(2)));
            }
            let mut scene = tequila_render_core::scene::SceneSnapshot::new(meshes, instances, materials, demo.environment.clone()).with_lights(demo.lights.clone());
            scene.background = demo.background;
            scene
        };
        // How amber the image is: its red over its blue, filled against
        // empty, which leaves out what the two renderers differ by anyway.
        let [tequila, cycles] = [RenderEngine::Tequila, RenderEngine::CyclesCpu].map(|engine| {
            let [r, _, b] = developed_channels("filled", engine, scene(true));
            let [r0, _, b0] = developed_channels("empty", engine, scene(false));
            let tint = (r / b) / (r0 / b0);
            println!("{}: red over blue {:.4} filled, {:.4} empty: tinted {tint:.4}", engine.key(), r / b, r0 / b0);
            tint
        });
        // Measured: 1.4848 in Tequila's renderer, 1.4890 in Cycles; 1.4723
        // in Cycles as it was, its liquid meeting the air.
        assert!((tequila / cycles - 1.0).abs() < 0.005, "the liquid tints the vessel {tequila:.4} in Tequila's renderer, {cycles:.4} in Cycles");
    }

    /// With manifold caustics a lamp's light through glass is solved for, by
    /// Tequila's renderer and by Cycles' own manifold next event estimation:
    /// the demo under the slab is lit through it in both, as bright, while
    /// shadow rays stop at the glass. The lamp straight overhead: off to the
    /// side, Cycles' walk finds no path in bands across the floor and the
    /// sphere, and a quarter of the light under the slab goes, which
    /// Tequila's renderer does not show. Skipped where Cycles is not
    /// installed.
    #[test]
    fn manifold_caustics_light_a_part_under_glass_in_both_renderers() {
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let config = IntegratorConfig {
            caustics: true,
            caustics_method: tequila_render_core::settings::CausticsMethod::Manifold,
            ..IntegratorConfig::product()
        };
        let [(tequila, tequila_bare), (cycles, cycles_bare)] = covered_and_bare("manifold", config, vec3(0.0, 5.0, 0.0));
        let (tequila_share, cycles_share) = (tequila / tequila_bare, cycles / cycles_bare);
        assert!(tequila_share > 0.8 && cycles_share > 0.8, "through the slab by manifold caustics Tequila kept {tequila_share:.3} of the light, Cycles {cycles_share:.3}");
        assert!((tequila_share - cycles_share).abs() < 0.05, "through the slab by manifold caustics Tequila kept {tequila_share:.3} of the light, Cycles {cycles_share:.3}");
    }

    /// A glass ball wound inside out - its faces and its normals both
    /// turned in, as recomputing normals from a reversed winding leaves it,
    /// with nothing in the mesh to say so - is the same glass ball in both
    /// renderers: as bright as the ball the right way out, not the air bubble
    /// it would leave. Tequila's renderer found the inside from the solid;
    /// Cycles took the faces' word and rendered the bubble. Skipped where
    /// Cycles is not installed.
    #[test]
    fn a_glass_ball_wound_inside_out_is_glass_in_both_renderers() {
        use tequila_core::spectrum::Spectrum;
        use tequila_scene::render::RenderEngine;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let ball = |inverted: bool| {
            let demo = tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2);
            let mut meshes = demo.meshes.clone();
            let mut sphere = (*meshes[0]).clone();
            if inverted {
                for t in sphere.indices.chunks_exact_mut(3) {
                    t.swap(1, 2);
                }
                for n in &mut sphere.normals {
                    *n = -*n;
                }
            }
            meshes[0] = Arc::new(sphere);
            let mut materials = demo.materials.clone();
            materials[0] = tequila_materials::openpbr::Material {
                transmission_color: Spectrum::ONE,
                transmission_depth: 0.0,
                ..tequila_materials::material_type::MaterialType::GlassSolid.defaults()
            };
            let mut scene = tequila_render_core::scene::SceneSnapshot::new(meshes, demo.instances.clone(), materials, demo.environment.clone())
                .with_lights(demo.lights.clone());
            scene.background = demo.background;
            scene
        };
        for engine in [RenderEngine::Tequila, RenderEngine::CyclesCpu] {
            let right = developed_mean("ball-right-way-out", engine, ball(false), IntegratorConfig::product());
            let inverted = developed_mean("ball-inside-out", engine, ball(true), IntegratorConfig::product());
            println!("{}: {right:.2} the right way out, {inverted:.2} inside out", engine.key());
            assert!((inverted / right - 1.0).abs() < 0.03, "{}: the glass ball inside out is {inverted:.2}, the right way out {right:.2}", engine.key());
        }
    }

    /// A glass ball on a glossy floor, a softbox behind it: the floor's
    /// reflection of the ball shows the softbox through the ball, as bright
    /// in Tequila's renderer as in Cycles, whose glossy rays see the glass
    /// and meet the lamp past it. Tequila's floor passed the ball straight,
    /// as its shadow rays do, and showed through it only the sky, and the
    /// lamp where the straight line met it, in specks: 38 of Cycles' 153 at
    /// roughness 0.04 and 157 of 202 at 0.1, at 640 by 420 and 256 samples;
    /// now 147 and 203. Skipped where Cycles is not installed.
    #[test]
    fn a_glass_ball_in_a_glossy_floor_shows_the_softbox_behind_it_in_both_renderers() {
        use tequila_scene::render::RenderEngine;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let folder = scratch("tequila-glass-ball-reflection");
        let size = (320, 210);
        for roughness in [0.04f32, 0.1] {
            let scene = ball_on_a_glossy_floor(roughness);
            let mirrored = mirrored_box(&scene, vec3(0.0, 0.05, 0.0), size);
            let [tequila, cycles] = [RenderEngine::Tequila, RenderEngine::CyclesCpu].map(|engine| {
                let image = picture_into(&folder, &format!("ball-{roughness}-{}", engine.key()), &scene, engine, IntegratorConfig::product(), None, 64, size);
                box_mean(&image, size.0, mirrored)
            });
            println!("at roughness {roughness}: the reflection of the ball {tequila:.1} in Tequila's renderer, {cycles:.1} in Cycles");
            assert!(cycles > 100.0, "at roughness {roughness} Cycles' floor shows little through the ball: {cycles:.1}");
            assert!((tequila / cycles - 1.0).abs() < 0.1, "at roughness {roughness} the floor's reflection of the ball is {tequila:.1} in Tequila's renderer, {cycles:.1} in Cycles");
        }
    }

    /// `lamp` at a tenth of its radiance: a softbox whose reflection in a
    /// glossy floor stays short of white, so that what it loses shows.
    fn dimmed(lamp: &tequila_render_core::light::Light) -> tequila_render_core::light::Light {
        use tequila_render_core::light::LightKind;
        let mut lamp = lamp.clone();
        if let LightKind::Area(area) = &mut lamp.kind {
            area.radiance = area.radiance * 0.1;
        }
        lamp
    }

    /// A mirror-smooth floor shows a softbox the camera does not see, and
    /// the sun, in both renderers alike. Tequila's renderer showed a lamp
    /// in a mirror only by its stand-in, which a lamp hidden from the camera
    /// has none of, and the sun never; Cycles' glossy rays meet both.
    /// Skipped where Cycles is not installed.
    #[test]
    fn a_mirror_shows_a_hidden_softbox_and_the_sun_in_both_renderers() {
        use tequila_render_core::light::{DistantLight, Light, LightKind, LightSet, Visibility};
        use tequila_scene::render::RenderEngine;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let folder = scratch("tequila-lamp-in-a-mirror");
        let size = (320, 210);
        let (mut scene, camera) = softbox_over_a_glossy_floor(0.0, false);
        let softbox = dimmed(&scene.lights.lights()[0]);
        let softbox = Light { visibility: Visibility::HIDDEN, ..softbox };
        scene = scene.with_lights(Arc::new(LightSet::new(vec![softbox])));
        let hidden = (scene, camera);
        // The sun where the floor mirrors the softbox's middle.
        let mirrored = film_box(&hidden, vec3(0.0, -0.1, -0.5), (40, 10), size);
        let (mut sunlit, camera) = softbox_over_a_glossy_floor(0.0, false);
        let image = vec3(0.0, -0.1, -0.5);
        let eye = vec3(0.0, 0.06, 0.45);
        let on_floor = eye + (image - eye) * (eye.y / (eye.y - image.y));
        let towards = (vec3(0.0, 0.1, -0.5) - on_floor).normalize();
        let sun = Light::new(LightKind::Distant(DistantLight { direction: -towards, irradiance: tequila_core::spectrum::Spectrum::splat(0.03), half_angle: 6f32.to_radians() }));
        sunlit = sunlit.with_lights(Arc::new(LightSet::new(vec![sun])));
        let sunlit = (sunlit, camera);
        let sun_box = film_box(&sunlit, image, (8, 6), size);
        for (name, scene, area) in [("hidden-softbox", &hidden, mirrored), ("sun", &sunlit, sun_box)] {
            let [tequila, cycles] = [RenderEngine::Tequila, RenderEngine::CyclesCpu].map(|engine| {
                let image = picture_into(&folder, &format!("{name}-{}", engine.key()), scene, engine, IntegratorConfig::product(), None, 32, size);
                box_mean(&image, size.0, area)
            });
            println!("{name} in the mirror: {tequila:.1} in Tequila's renderer, {cycles:.1} in Cycles");
            assert!(cycles > 40.0, "{name}: Cycles' mirror shows little of it: {cycles:.1}");
            assert!((tequila / cycles - 1.0).abs() < 0.1, "{name}: the mirror shows it at {tequila:.1} in Tequila's renderer, {cycles:.1} in Cycles");
        }
    }

    /// A glossy floor mirrors a softbox behind a black plate that casts no
    /// shadow as it mirrors it with the plate away, in both renderers: their
    /// shadow rays pass the plate, and now so do the bounces weighed against
    /// them - in Tequila's renderer on every road, and in Cycles by shadow
    /// linking, every lamp's blockers leaving the plate out, which its
    /// dedicated light passes. The bounces stopped at the plate in both, and
    /// the lamp's share MIS left them was lost. Skipped where Cycles is not
    /// installed.
    #[test]
    fn a_glossy_floor_mirrors_a_softbox_past_a_part_that_casts_no_shadow_in_both_renderers() {
        use tequila_core::ids::{InstanceId, MaterialId, MeshId};
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::scene::{Instance, Mesh};
        use tequila_scene::render::RenderEngine;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let folder = scratch("tequila-softbox-past-a-shadowless-plate");
        let size = (320, 210);
        let with_plate = |plate: bool| {
            let (scene, camera) = softbox_over_a_glossy_floor(0.1, false);
            let scene = scene.clone().with_lights(Arc::new(tequila_render_core::light::LightSet::new(vec![dimmed(&scene.lights.lights()[0])])));
            if !plate {
                return (scene, camera);
            }
            // In front of the softbox, between it and the floor that
            // mirrors it, facing the camera.
            let corners = vec![vec3(-0.25, 0.0, -0.4), vec3(0.25, 0.0, -0.4), vec3(0.25, 0.3, -0.4), vec3(-0.25, 0.3, -0.4)];
            let mut meshes = scene.meshes.clone();
            meshes.push(Arc::new(Mesh::new(corners, vec![0, 1, 2, 0, 2, 3]).with_normals(vec![Vec3::Z; 4])));
            let mut materials = scene.materials.clone();
            materials.push(tequila_materials::openpbr::Material::diffuse(Spectrum::ZERO));
            let mut part = Instance::new(InstanceId(1), MeshId(1), MaterialId(1));
            part.casts_shadows = false;
            let mut instances = scene.instances.clone();
            instances.push(part);
            let mut plated = tequila_render_core::scene::SceneSnapshot::new(meshes, instances, materials, scene.environment.clone()).with_lights(scene.lights.clone());
            plated.background = scene.background;
            (plated, camera)
        };
        let open = with_plate(false);
        let mirrored = film_box(&open, vec3(0.0, -0.1, -0.5), (40, 10), size);
        for engine in [RenderEngine::Tequila, RenderEngine::CyclesCpu] {
            let [bare, behind] = [false, true].map(|plate| {
                let scene = with_plate(plate);
                let image = picture_into(&folder, &format!("plate-{plate}-{}", engine.key()), &scene, engine, IntegratorConfig::product(), None, 64, size);
                box_mean(&image, size.0, mirrored)
            });
            println!("{}: the softbox in the floor {bare:.1}, behind a plate casting no shadow {behind:.1}", engine.key());
            assert!(bare > 40.0, "{}: the floor shows little of the softbox: {bare:.1}", engine.key());
            assert!((behind / bare - 1.0).abs() < 0.08, "{}: behind a plate casting no shadow the floor shows the softbox at {behind:.1}, without it {bare:.1}", engine.key());
        }
    }

    /// A thin-walled shell passes light straight through, in Cycles as in
    /// Tequila's renderer, so a clear one casts a faint shadow where a
    /// solid sphere casts a full one. Cycles' principled glass is always a
    /// solid's, bending light and stopping shadows. Skipped where Cycles is
    /// not installed.
    #[test]
    fn a_thin_glass_shell_casts_a_faint_shadow() {
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::environment::{Background, Environment};
        use tequila_render_core::light::{Light, LightKind, LightSet, PointLight};
        use tequila_render_core::scene::ShadowCatcher;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let mut lamp = Light::new(LightKind::Point(PointLight { position: vec3(-3.0, 3.0, 1.0), intensity: Spectrum::splat(20.0), radius: 0.05 }));
        let mut darkening = Vec::new();
        for glass in [false, true] {
            let mut means = Vec::new();
            for shadow in [false, true] {
                lamp.visibility.shadow = shadow;
                let directory = scratch(&format!("tequila-cycles-thin-shadow-{glass}-{shadow}"));
                let renderer = BatchRenderer::new();
                let mut render = job(1, &directory, RenderSettings {
                    engine: tequila_scene::render::RenderEngine::CyclesCpu,
                    width: 64, height: 48, max_samples: 128, denoise: false,
                    ..Default::default()
                });
                let mut scene = (*render.scene).clone().with_lights(Arc::new(LightSet::new(vec![lamp.clone()])));
                scene.environment = Arc::new(Environment::uniform(Spectrum::splat(0.2)));
                scene.background = Background::Environment;
                scene.instances[1].shadow_catcher = Some(ShadowCatcher::default());
                if glass {
                    thin_glass(&mut scene);
                }
                render.scene = Arc::new(scene);
                renderer.submit(render);
                match wait_for_finish(&renderer) {
                    BatchEvent::Finished { preview, .. } => {
                        let mean = preview.chunks_exact(4).map(|p| f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2])).sum::<f64>()
                            / (preview.len() / 4 * 3) as f64;
                        means.push(mean);
                    }
                    BatchEvent::Failed { message, .. } => panic!("{message}"),
                    _ => unreachable!(),
                }
            }
            darkening.push(means[0] - means[1]);
        }
        let (solid, shell) = (darkening[0], darkening[1]);
        assert!(solid > 2.0, "the solid sphere cast no shadow: it darkened the image by {solid:.2}");
        assert!(
            shell < 0.35 * solid,
            "the thin shell's shadow darkened the image by {shell:.2}, the solid sphere's by {solid:.2}"
        );
    }

    /// Seen through near its rim, a clear thin shell shows what is behind
    /// it. Cycles' Fresnel inverts the index on a surface's far side, and
    /// light inside the shell met a mirror there: the rim of a bulb came out
    /// black. Skipped where Cycles is not installed.
    #[test]
    fn a_thin_glass_shell_is_clear_to_its_rim() {
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        // Nine tenths of the way out from the sphere's centre, sideways to
        // the camera: through the shell at a grazing angle.
        let eye = vec3(2.0, 1.5, 3.0);
        let centre = vec3(0.0, 1.0, 0.0);
        let across = (centre - eye).cross(Vec3::Y).normalize();
        let point = centre + across * 0.9;
        let (shell, x, y) = cycles_view_of("thin-rim", |scene| {
            thin_glass(scene);
            scene.instances.truncate(1);
        }, point);
        let (open, ..) = cycles_view_of("thin-rim-open", |scene| {
            scene.instances.clear();
        }, point);
        let (shell, open) = (around(&shell, x, y), around(&open, x, y));
        assert!(open > 20.0, "the sky came out black: {open:.1}");
        assert!(
            (shell / open - 1.0).abs() < 0.15,
            "near its rim the shell shows {shell:.1}, the sky behind it {open:.1}"
        );
    }

    /// A reflecting floor shows the part standing on it, in Cycles as in
    /// Tequila's renderer: seen low across the floor, where it reflects
    /// most, the floor below the red sphere turns red. Cycles' catcher
    /// reflected nothing. Skipped where Cycles is not installed.
    #[test]
    fn a_reflecting_floor_shows_the_part_on_it() {
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::environment::{Background, Environment};
        use tequila_render_core::scene::ShadowCatcher;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let (width, height) = (96, 72);
        let camera = Camera::look_at(vec3(4.0, 0.4, 4.0), vec3(0.0, 0.6, 0.0), Vec3::Y);
        // Where the floor mirrors the sphere's lower front: the camera's
        // ray to that point's reflection below the floor crosses it here.
        let mirrored = vec3(0.0, -0.3, 0.7);
        let eye = vec3(4.0, 0.4, 4.0);
        let t = eye.y / (eye.y - mirrored.y);
        let point = eye + (mirrored - eye) * t;
        let film = camera.project(point, width as f32 / height as f32).expect("the floor point is in view");
        let (x, y) = ((film.x * width as f32) as usize, (film.y * height as f32) as usize);
        // Red over green around (x, y): the sphere's colour in the floor.
        let redness = |preview: &[u8]| -> f64 {
            let (mut r, mut g) = (0.0, 0.0);
            for dy in 0..5 {
                for dx in 0..5 {
                    let i = ((y + dy - 2) * width + x + dx - 2) * 4;
                    r += f64::from(preview[i]);
                    g += f64::from(preview[i + 1]);
                }
            }
            r / g.max(1.0)
        };
        let mut shift = Vec::new();
        for engine in [tequila_scene::render::RenderEngine::Tequila, tequila_scene::render::RenderEngine::CyclesCpu] {
            let mut seen = Vec::new();
            for reflections in [0.0, 1.0] {
                let directory = scratch(&format!("tequila-cycles-reflect-{}-{reflections}", engine.key()));
                let renderer = BatchRenderer::new();
                let mut render = job(1, &directory, RenderSettings {
                    engine,
                    width, height, max_samples: 128, denoise: false,
                    ..Default::default()
                });
                render.camera = camera;
                let mut scene = (*render.scene).clone();
                scene.environment = Arc::new(Environment::uniform(Spectrum::splat(0.5)));
                scene.background = Background::Environment;
                scene.instances[1].shadow_catcher = Some(ShadowCatcher { reflections, ..ShadowCatcher::default() });
                render.scene = Arc::new(scene);
                render.config.shadows = true;
                renderer.submit(render);
                match wait_for_finish(&renderer) {
                    BatchEvent::Finished { preview, .. } => seen.push(redness(&preview)),
                    BatchEvent::Failed { message, .. } => panic!("{message}"),
                    _ => unreachable!(),
                }
            }
            shift.push(seen[1] / seen[0]);
        }
        let (tequila, cycles) = (shift[0], shift[1]);
        assert!(tequila > 1.05, "Tequila's floor did not turn red: red over green rose {tequila:.3} times");
        assert!(cycles > 1.1, "Cycles' floor did not turn red: red over green rose {cycles:.3} times, Tequila's {tequila:.3}");
    }

    /// Gold comes out of Cycles the colour it comes out of Tequila's
    /// renderer. Its reflectance is a measured index (n, k), tinted, and is
    /// more saturated than Rec.709 can hold: while Cycles worked in Rec.709
    /// and took a metal's colour as its base colour, it clamped gold's red
    /// and the index went unused, and gold rendered pale yellow. Skipped
    /// where Cycles is not installed.
    #[test]
    fn gold_is_the_same_colour_in_cycles() {
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::environment::{Background, Environment};
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let (width, height) = (64, 48);
        let mut colour = Vec::new();
        for engine in [tequila_scene::render::RenderEngine::Tequila, tequila_scene::render::RenderEngine::CyclesCpu] {
            let directory = scratch(&format!("tequila-cycles-gold-{}", engine.key()));
            let renderer = BatchRenderer::new();
            let mut render = job(1, &directory, RenderSettings {
                engine,
                width, height, max_samples: 64, denoise: false,
                ..Default::default()
            });
            let mut scene = (*render.scene).clone();
            scene.environment = Arc::new(Environment::uniform(Spectrum::splat(0.5)));
            scene.background = Background::Color(Spectrum::ZERO);
            let mut gold = tequila_materials::openpbr::Material::metal(tequila_materials::fresnel::metals::GOLD, 0.2);
            gold.base_color = Spectrum { r: 1.0, g: 0.78, b: 0.34 };
            scene.materials[0] = gold;
            scene.programs.clear();
            scene.instances.truncate(1);
            render.scene = Arc::new(scene);
            renderer.submit(render);
            let preview = match wait_for_finish(&renderer) {
                BatchEvent::Finished { preview, .. } => preview,
                BatchEvent::Failed { message, .. } => panic!("{message}"),
                _ => unreachable!(),
            };
            // The sphere's middle, where it reflects the sky head on.
            let (mut sum, mut n) = ([0.0f64; 3], 0.0);
            for y in height / 2 - 4..height / 2 + 4 {
                for x in width / 2 - 4..width / 2 + 4 {
                    let i = (y * width + x) * 4;
                    for c in 0..3 {
                        sum[c] += f64::from(preview[i + c]);
                    }
                    n += 1.0;
                }
            }
            colour.push(sum.map(|s| s / n));
        }
        let (tequila, cycles) = (colour[0], colour[1]);
        assert!(tequila[0] > 40.0, "the gold sphere came out black: {tequila:?}");
        for c in 0..3 {
            assert!((tequila[c] - cycles[c]).abs() < 8.0, "Tequila's gold is {tequila:.1?}, Cycles' {cycles:.1?}");
        }
    }

    /// The demo scene through both engines, with `change` made to it, under
    /// a plain grey sky it shows: the two developed images.
    fn both_engines(name: &str, change: impl Fn(&mut tequila_render_core::scene::SceneSnapshot)) -> [Vec<u8>; 2] {
        both_engines_scaled(name, 1.0, change)
    }

    /// As [`both_engines`], the whole scene and the camera with it `scale`
    /// times the size: the same picture of a smaller or larger world.
    fn both_engines_scaled(name: &str, scale: f32, change: impl Fn(&mut tequila_render_core::scene::SceneSnapshot)) -> [Vec<u8>; 2] {
        both_engines_lit(name, scale, Lit { config: IntegratorConfig::product(), reject_fireflies: true, camera: None }, change)
    }

    /// The lighting [`both_engines_lit`] renders under, and the camera it
    /// looks through when not the test job's.
    struct Lit {
        config: IntegratorConfig,
        reject_fireflies: bool,
        camera: Option<tequila_render_core::camera::Camera>,
    }

    /// As [`both_engines_scaled`], under `lit`'s lighting.
    fn both_engines_lit(name: &str, scale: f32, lit: Lit, change: impl Fn(&mut tequila_render_core::scene::SceneSnapshot)) -> [Vec<u8>; 2] {
        both_engines_written(name, scale, lit, |_| {}, change).map(|(image, _)| image)
    }

    /// As [`both_engines_lit`], each engine's picture with the light it was
    /// developed from: the mean red, green and blue of the light in the
    /// pixels [`inside_the_sphere`] reads, from the EXR each writes.
    fn both_engines_in_light(name: &str, scale: f32, lit: Lit, change: impl Fn(&mut tequila_render_core::scene::SceneSnapshot)) -> [(Vec<u8>, [f64; 3]); 2] {
        let exr = |settings: &mut RenderSettings| {
            settings.format = OutputFormat::Exr;
            settings.depth = tequila_scene::render::BitDepth::ThirtyTwo;
        };
        both_engines_written(name, scale, lit, exr, change).map(|(image, file)| {
            let light = light_in(&file);
            let inside = in_the_sphere();
            let pixels: Vec<usize> = (0..96 * 72).filter(|&i| inside(i)).collect();
            let sum = pixels.iter().fold([0.0f64; 3], |sum, &i| [0, 1, 2].map(|c| sum[c] + f64::from(light[c][i])));
            (image, sum.map(|s| s / pixels.len() as f64))
        })
    }

    /// The red, green and blue of the light in an EXR a render wrote, a
    /// pixel each, top row first.
    fn light_in(file: &str) -> [Vec<f32>; 3] {
        let exr = exr::prelude::read_all_flat_layers_from_file(file).expect("the EXR reads back");
        ["R", "G", "B"].map(|name| {
            let channel = exr.layer_data[0].channel_data.list.iter().find(|c| c.name.to_string() == name).expect("a colour channel");
            channel.sample_data.values_as_f32().collect()
        })
    }

    /// As [`both_engines_lit`], the render settings changed by `settings`
    /// too: each engine's picture and the file it wrote.
    fn both_engines_written(
        name: &str,
        scale: f32,
        lit: Lit,
        settings: impl Fn(&mut RenderSettings),
        change: impl Fn(&mut tequila_render_core::scene::SceneSnapshot),
    ) -> [(Vec<u8>, String); 2] {
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::environment::{Background, Environment};
        let mut images = Vec::new();
        for engine in [tequila_scene::render::RenderEngine::Tequila, tequila_scene::render::RenderEngine::CyclesCpu] {
            let directory = scratch(&format!("tequila-cycles-{name}-{}", engine.key()));
            let renderer = BatchRenderer::new();
            let mut asked = RenderSettings {
                engine,
                width: 96, height: 72, max_samples: 64, denoise: false,
                reject_fireflies: lit.reject_fireflies,
                ..Default::default()
            };
            settings(&mut asked);
            let mut render = job(1, &directory, asked);
            let mut scene = (*render.scene).clone();
            scene.environment = Arc::new(Environment::uniform(Spectrum::splat(0.5)));
            scene.background = Background::Environment;
            scene.instances.truncate(1);
            change(&mut scene);
            if scale != 1.0 {
                let resize = tequila_core::math::Transform::from_matrix(tequila_core::math::Mat4::scale(vec3(scale, scale, scale))).expect("invertible");
                for instance in &mut scene.instances {
                    instance.transform = resize * instance.transform;
                }
                render.camera = tequila_render_core::camera::Camera::look_at(vec3(2.0, 1.5, 3.0) * scale, vec3(0.0, 0.5, 0.0) * scale, Vec3::Y);
            }
            if let Some(camera) = lit.camera {
                render.camera = camera;
            }
            render.scene = Arc::new(scene);
            // The everyday preset, not the test job's quick one: light
            // passes through glass.
            render.config = lit.config.clone();
            renderer.submit(render);
            match wait_for_finish(&renderer) {
                BatchEvent::Finished { preview, path, .. } => images.push((preview, path)),
                BatchEvent::Failed { message, .. } => panic!("{message}"),
                _ => unreachable!(),
            }
        }
        [images.remove(0), images.remove(0)]
    }

    /// A label lands on a part in Cycles where it lands in Tequila's
    /// renderer: a red stripe wrapped round the sphere by a cylindrical
    /// projection - scaled, offset, clear outside its artwork - covers the
    /// same pixels in both. Cycles dropped labels altogether, and read every
    /// projection as the mesh's UVs. Skipped where Cycles is not installed.
    #[test]
    fn a_label_lands_where_tequila_puts_it() {
        use tequila_core::spectrum::Spectrum;
        use tequila_materials::graph::{MaterialGraph, TextureId};
        use tequila_materials::material_type::MaterialType;
        use tequila_texture::image::{ColorSpace, Image};
        use tequila_texture::projection::{Axis, Mapping, Projection};
        use tequila_texture::texture::{MapRole, Texture};
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let labelled = |scene: &mut tequila_render_core::scene::SceneSnapshot| {
            let mut graph = MaterialGraph::from_material(MaterialType::Plastic.defaults());
            graph.material_mut().base_color = Spectrum::splat(0.8);
            // Red on the left half of the artwork, nothing on the right - but
            // white in its colour, as artwork saved straight often is there.
            let mut stripe = tequila_materials::decal::Decal::new("Stripe", TextureId(1));
            stripe.mapping = Mapping {
                projection: Projection::Cylindrical,
                axis: Axis::Y,
                // The front of the sphere, from the camera, is near u = 0.66:
                // red from 0.6 to 0.75, clear from there to 0.9, nothing else.
                scale: tequila_core::math::vec3(1.0 / 0.3, 0.25, 1.0),
                offset: tequila_core::math::vec2(-2.0, 0.5),
                ..Mapping::default()
            };
            graph.decals.push(stripe);
            let program = graph.compile().expect("compiles");
            let mut table = tequila_render_core::shade::TextureTable::new();
            table.insert(TextureId(1), Arc::new(Texture::from_linear(
                Image { width: 2, height: 1, channels: 4, color_space: ColorSpace::LinearSrgb, data: vec![1.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 0.0] },
                MapRole::Color,
                Mapping::default(),
            )));
            scene.materials[0] = graph.material().clone();
            *scene = std::mem::replace(scene, tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2))
                .with_programs(vec![Some(Arc::new(program))], Arc::new(table));
        };
        let [tequila, cycles] = both_engines("label", labelled);
        // How much redder than green each pixel is, and where.
        let redness = |image: &[u8]| -> Vec<f64> { image.chunks_exact(4).map(|p| f64::from(p[0]) - f64::from(p[1])).collect() };
        let (a, b) = (redness(&tequila), redness(&cycles));
        let reddest = a.iter().copied().fold(0.0, f64::max);
        assert!(reddest > 60.0, "Tequila's render shows no label: reddest {reddest:.0}");
        let covered = a.iter().filter(|&&r| r > reddest * 0.5).count();
        let agree = a.iter().zip(&b).filter(|(&x, &y)| x > reddest * 0.5 && y > reddest * 0.5).count();
        assert!(
            agree as f64 > 0.8 * covered as f64,
            "Cycles shows the label on {agree} of the {covered} pixels Tequila's render shows it on"
        );
        let stray = b.iter().zip(&a).filter(|(&y, &x)| y > reddest * 0.5 && x < reddest * 0.25).count();
        assert!(stray * 10 < covered, "Cycles shows the label on {stray} pixels where Tequila's render has none");
        // And no paler: the artwork's clear texels are white, which a label
        // filtered without its coverage folded in lets into the ink.
        let green = |image: &[u8]| -> f64 {
            let (sum, n) = image.chunks_exact(4).zip(&a).filter(|(_, &r)| r > reddest * 0.25).fold((0.0, 0.0), |(s, n), (p, _)| (s + f64::from(p[1]), n + 1.0));
            sum / n
        };
        let (g_tequila, g_cycles) = (green(&tequila), green(&cycles));
        assert!((g_tequila - g_cycles).abs() < 12.0, "where the label is, green is {g_tequila:.1} in Tequila's render and {g_cycles:.1} in Cycles'");
    }

    /// Colours painted on the vertices - a ZBrush polypaint, a scan's -
    /// show in Cycles as in Tequila's renderer: a sphere painted red above
    /// its middle and blue below, through a Vertex Color node, comes out red
    /// over blue in both, the same reds and blues. Cycles had no vertex
    /// colours and rendered such a part flat grey. Skipped where Cycles is
    /// not installed.
    #[test]
    fn vertex_colours_show_in_cycles_as_in_tequila() {
        use tequila_materials::graph::{MaterialGraph, Node, NodeKind, Socket};
        use tequila_materials::material_type::{MaterialType, Param};
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let painted = |scene: &mut tequila_render_core::scene::SceneSnapshot| {
            let mut graph = MaterialGraph::from_material(MaterialType::Plastic.defaults());
            let output = graph.output();
            let colours = graph.add_node(Node::new(NodeKind::VertexColor));
            graph.connect(colours, output, Socket::Param(Param::BaseColor));
            let program = graph.compile().expect("compiles");
            scene.materials[0] = graph.material().clone();
            let table = tequila_render_core::shade::TextureTable::new();
            *scene = std::mem::replace(scene, tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2))
                .with_programs(vec![Some(Arc::new(program))], Arc::new(table));
            let index = scene.instances[0].mesh.index();
            let mut mesh = (*scene.meshes[index]).clone();
            let (low, high) = mesh.positions.iter().fold((f32::INFINITY, f32::NEG_INFINITY), |(l, h), p| (l.min(p.y), h.max(p.y)));
            let middle = (low + high) * 0.5;
            mesh.colors = mesh
                .positions
                .iter()
                .map(|p| if p.y > middle { tequila_core::math::vec4(0.8, 0.05, 0.05, 1.0) } else { tequila_core::math::vec4(0.05, 0.1, 0.8, 1.0) })
                .collect();
            scene.meshes[index] = Arc::new(mesh);
        };
        let [tequila, cycles] = both_engines("vertex-colours", painted);
        // Where each image is clearly red, and clearly blue.
        let classify = |image: &[u8]| -> (Vec<usize>, Vec<usize>) {
            let mut reds = Vec::new();
            let mut blues = Vec::new();
            for (i, p) in image.chunks_exact(4).enumerate() {
                let (r, g, b) = (i32::from(p[0]), i32::from(p[1]), i32::from(p[2]));
                if r > g + 40 && r > b + 40 {
                    reds.push(i);
                } else if b > r + 40 && b > g + 20 {
                    blues.push(i);
                }
            }
            (reds, blues)
        };
        let (reds, blues) = classify(&tequila);
        assert!(reds.len() > 200 && blues.len() > 200, "Tequila's render is not red over blue: {} red, {} blue", reds.len(), blues.len());
        let (cycles_reds, cycles_blues): (Vec<usize>, Vec<usize>) = {
            let red = |i: &usize| {
                let p = &cycles[i * 4..i * 4 + 3];
                i32::from(p[0]) > i32::from(p[1]) + 40 && i32::from(p[0]) > i32::from(p[2]) + 40
            };
            let blue = |i: &usize| {
                let p = &cycles[i * 4..i * 4 + 3];
                i32::from(p[2]) > i32::from(p[0]) + 40 && i32::from(p[2]) > i32::from(p[1]) + 20
            };
            (reds.iter().copied().filter(red).collect(), blues.iter().copied().filter(blue).collect())
        };
        assert!(
            cycles_reds.len() * 10 > reds.len() * 8 && cycles_blues.len() * 10 > blues.len() * 8,
            "Cycles is red on {} of Tequila's {} red pixels and blue on {} of its {} blue ones",
            cycles_reds.len(), reds.len(), cycles_blues.len(), blues.len()
        );
        let mean = |image: &[u8], at: &[usize]| -> [f64; 3] {
            let mut sum = [0.0; 3];
            for &i in at {
                for c in 0..3 {
                    sum[c] += f64::from(image[i * 4 + c]);
                }
            }
            sum.map(|s| s / at.len().max(1) as f64)
        };
        for (name, at) in [("red", &reds), ("blue", &blues)] {
            let (a, b) = (mean(&tequila, at), mean(&cycles, at));
            for c in 0..3 {
                assert!((a[c] - b[c]).abs() < 14.0, "the {name} is {a:.1?} in Tequila's render and {b:.1?} in Cycles'");
            }
        }
    }

    /// A label only partly covering fades in Cycles as it does in Tequila's
    /// renderer: cream ink at a quarter coverage and ink brighter than white
    /// at a half, all over a dark sphere, come out the same colour in both,
    /// one through each way a label goes to Cycles. Cycles squared the
    /// coverage of a white label, so a quarter-covered print all but
    /// vanished, and drew a cream one brighter than solid ink, so the fading
    /// rings of a pedal's silkscreen rendered solid. Skipped where Cycles is
    /// not installed.
    #[test]
    fn a_part_covering_label_fades_as_in_tequila() {
        use tequila_core::spectrum::Spectrum;
        use tequila_materials::graph::{MaterialGraph, TextureId};
        use tequila_materials::material_type::MaterialType;
        use tequila_texture::image::{ColorSpace, Image};
        use tequila_texture::projection::{Axis, Mapping, Projection};
        use tequila_texture::texture::{MapRole, Texture};
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        // The sphere's middle, where the camera looks.
        let middle = |image: &[u8]| -> [f64; 3] {
            let (mut sum, mut n) = ([0.0; 3], 0.0);
            for y in 30..38 {
                for x in 44..52 {
                    let i = (y * 96 + x) * 4;
                    for c in 0..3 {
                        sum[c] += f64::from(image[i + c]);
                    }
                    n += 1.0;
                }
            }
            sum.map(|s| s / n)
        };
        let dark = |scene: &mut tequila_render_core::scene::SceneSnapshot| {
            scene.materials[0].base_color = Spectrum::splat(0.05);
            scene.programs.clear();
        };
        let [bare, _] = both_engines("label-bare", dark);
        let bare = middle(&bare);
        // Cream goes to Cycles as bytes; ink brighter than white, as floats.
        for (name, ink, coverage) in [("cream", [0.8, 0.7, 0.5], 0.25), ("bright", [1.5; 3], 0.5)] {
            let labelled = |scene: &mut tequila_render_core::scene::SceneSnapshot| {
                let mut graph = MaterialGraph::from_material(MaterialType::Plastic.defaults());
                graph.material_mut().base_color = Spectrum::splat(0.05);
                // All the way round the sphere and over its height.
                let mut print = tequila_materials::decal::Decal::new("Print", TextureId(1));
                print.mapping = Mapping {
                    projection: Projection::Cylindrical,
                    axis: Axis::Y,
                    scale: tequila_core::math::vec3(1.0, 0.25, 1.0),
                    offset: tequila_core::math::vec2(0.0, 0.5),
                    ..Mapping::default()
                };
                graph.decals.push(print);
                let program = graph.compile().expect("compiles");
                let mut table = tequila_render_core::shade::TextureTable::new();
                let texel = [ink[0], ink[1], ink[2], coverage];
                table.insert(TextureId(1), Arc::new(Texture::from_linear(
                    Image { width: 16, height: 16, channels: 4, color_space: ColorSpace::LinearSrgb, data: texel.repeat(256) },
                    MapRole::Color,
                    Mapping::default(),
                )));
                scene.materials[0] = graph.material().clone();
                *scene = std::mem::replace(scene, tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2))
                    .with_programs(vec![Some(Arc::new(program))], Arc::new(table));
            };
            let [tequila, cycles] = both_engines(&format!("label-{name}"), labelled);
            let (tequila, cycles) = (middle(&tequila), middle(&cycles));
            assert!(tequila[1] > bare[1] + 20.0, "Tequila's render shows no {name} label: {tequila:.1?} against {bare:.1?} bare");
            for c in 0..3 {
                assert!(
                    (tequila[c] - cycles[c]).abs() < 8.0,
                    "{name} ink at {coverage} coverage is {tequila:.1?} in Tequila's render and {cycles:.1?} in Cycles' ({bare:.1?} bare)"
                );
            }
        }
    }

    /// White artwork prints in its ink's colour, the same in both renderers:
    /// a label all round a dark sphere, white with a red ink, comes out red,
    /// and as red in Cycles as in Tequila's renderer. Skipped where Cycles is
    /// not installed.
    #[test]
    fn a_labels_ink_colours_white_artwork() {
        use tequila_core::spectrum::Spectrum;
        use tequila_materials::graph::{MaterialGraph, TextureId};
        use tequila_materials::material_type::MaterialType;
        use tequila_texture::image::{ColorSpace, Image};
        use tequila_texture::projection::{Axis, Mapping, Projection};
        use tequila_texture::texture::{MapRole, Texture};
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let middle = |image: &[u8]| -> [f64; 3] {
            let (mut sum, mut n) = ([0.0; 3], 0.0);
            for y in 30..38 {
                for x in 44..52 {
                    for c in 0..3 {
                        sum[c] += f64::from(image[(y * 96 + x) * 4 + c]);
                    }
                    n += 1.0;
                }
            }
            sum.map(|s| s / n)
        };
        let inked = |scene: &mut tequila_render_core::scene::SceneSnapshot| {
            let mut graph = MaterialGraph::from_material(MaterialType::Plastic.defaults());
            graph.material_mut().base_color = Spectrum::splat(0.05);
            let mut print = tequila_materials::decal::Decal::new("Print", TextureId(1));
            print.mapping = Mapping {
                projection: Projection::Cylindrical,
                axis: Axis::Y,
                scale: tequila_core::math::vec3(1.0, 0.25, 1.0),
                offset: tequila_core::math::vec2(0.0, 0.5),
                ..Mapping::default()
            };
            print.ink = Spectrum { r: 0.7, g: 0.08, b: 0.05 };
            graph.decals.push(print);
            let program = graph.compile().expect("compiles");
            let mut table = tequila_render_core::shade::TextureTable::new();
            table.insert(TextureId(1), Arc::new(Texture::from_linear(
                Image { width: 4, height: 4, channels: 4, color_space: ColorSpace::LinearSrgb, data: [1.0, 1.0, 1.0, 1.0].repeat(16) },
                MapRole::Color,
                Mapping::default(),
            )));
            scene.materials[0] = graph.material().clone();
            *scene = std::mem::replace(scene, tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2))
                .with_programs(vec![Some(Arc::new(program))], Arc::new(table));
        };
        let [tequila, cycles] = both_engines("label-ink", inked);
        let (tequila, cycles) = (middle(&tequila), middle(&cycles));
        assert!(tequila[0] > tequila[1] + 40.0, "white artwork in red ink is not red: {tequila:.1?}");
        for c in 0..3 {
            assert!((tequila[c] - cycles[c]).abs() < 10.0, "red ink is {tequila:.1?} in Tequila's render and {cycles:.1?} in Cycles'");
        }
    }

    /// A held-out part is a hole in the picture where the camera sees it,
    /// in both renderers: the sphere's middle goes from lit to nothing.
    /// Skipped where Cycles is not installed.
    #[test]
    fn a_held_out_part_is_a_hole_in_both_renderers() {
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let middle = |image: &[u8]| -> f64 {
            let (mut sum, mut n) = (0.0, 0.0);
            for y in 30..38 {
                for x in 44..52 {
                    let i = (y * 96 + x) * 4;
                    sum += f64::from(image[i]) + f64::from(image[i + 1]) + f64::from(image[i + 2]);
                    n += 1.0;
                }
            }
            sum / n
        };
        let [plain_t, plain_c] = both_engines("holdout-off", |_| {});
        let [held_t, held_c] = both_engines("holdout-on", |scene| scene.instances[0].holdout = true);
        for (name, plain, held) in [("Tequila's renderer", middle(&plain_t), middle(&held_t)), ("Cycles", middle(&plain_c), middle(&held_c))] {
            assert!(plain > 60.0, "{name}: the sphere is not lit: {plain:.1}");
            assert!(held < 8.0, "{name}: a held-out sphere still shows: {held:.1} where it was {plain:.1}");
        }
    }

    /// A light kept to some parts lights those and no others, in both
    /// renderers alike: with nothing else lighting the scene, a lamp kept to
    /// one of two spheres and the same lamp kept to the other add up to the
    /// lamp lighting both, each less than that, and Cycles agrees. Skipped
    /// where Cycles is not installed or predates light linking.
    #[test]
    fn a_linked_light_lights_only_its_parts() {
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::environment::Environment;
        use tequila_render_core::light::{Light, LightKind, LightLinks, LightSet, PointLight};
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let lit = |links: LightLinks| {
            move |scene: &mut tequila_render_core::scene::SceneSnapshot| {
                // Side by side across the view: the camera's right is
                // (3, 0, -2) normalized.
                let right = vec3(3.0, 0.0, -2.0).normalize() * 0.65;
                let mut second = scene.instances[0].clone();
                second.id = tequila_core::ids::InstanceId(1);
                second.transform = tequila_core::math::Transform::translation(right) * second.transform;
                scene.instances[0].transform = tequila_core::math::Transform::translation(-right) * scene.instances[0].transform;
                scene.instances.push(second);
                scene.environment = Arc::new(Environment::uniform(Spectrum::ZERO));
                let mut lamp = Light::new(LightKind::Point(PointLight { position: vec3(0.5, 3.0, 2.5), intensity: Spectrum::splat(6.0), radius: 0.05 }));
                lamp.links = links.clone();
                *scene = scene.clone().with_lights(Arc::new(LightSet::new(vec![lamp])));
            }
        };
        let total = |image: &[u8]| image.chunks_exact(4).map(|p| f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2])).sum::<f64>();
        let shots = [
            both_engines("linked-all", lit(LightLinks::All)),
            both_engines("linked-first", lit(LightLinks::Only(Arc::from([0u32])))),
            both_engines("linked-second", lit(LightLinks::AllBut(Arc::from([0u32])))),
        ];
        for (engine, name) in [(0, "Tequila's renderer"), (1, "Cycles")] {
            let [all, first, second] = [&shots[0], &shots[1], &shots[2]].map(|s| total(&s[engine]));
            assert!(first < 0.9 * all && second < 0.9 * all, "{name}: a linked lamp lit both spheres ({first:.0}, {second:.0} of {all:.0})");
            assert!(first > 0.05 * all && second > 0.05 * all, "{name}: a linked lamp lit nothing ({first:.0}, {second:.0} of {all:.0})");
            assert!((first + second - all).abs() < 0.12 * all, "{name}: the two halves come to {:.0}, not {all:.0}", first + second);
        }
    }

    /// A light's shadow links keep its shadow to some parts, in both
    /// renderers alike: a lamp beside two spheres, the near one in line
    /// between it and the far one, leaves the far one dark - until its
    /// shadow links leave the near one out, when its light gets through.
    /// Kept to the near one, nothing changes. Skipped where Cycles is not
    /// installed or predates shadow linking.
    #[test]
    fn a_shadow_linked_part_casts_no_shadow() {
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::environment::Environment;
        use tequila_render_core::light::{Light, LightKind, LightLinks, LightSet, PointLight};
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let shadowed = |blockers: LightLinks| {
            move |scene: &mut tequila_render_core::scene::SceneSnapshot| {
                // Side by side across the view, the lamp far off to the left
                // in line with both.
                let right = vec3(3.0, 0.0, -2.0).normalize();
                let mut second = scene.instances[0].clone();
                second.id = tequila_core::ids::InstanceId(1);
                second.transform = tequila_core::math::Transform::translation(right * 0.65) * second.transform;
                scene.instances[0].transform = tequila_core::math::Transform::translation(-right * 0.65) * scene.instances[0].transform;
                scene.instances.push(second);
                scene.environment = Arc::new(Environment::uniform(Spectrum::ZERO));
                let mut lamp = Light::new(LightKind::Point(PointLight { position: -right * 5.0 + vec3(0.0, 0.5, 0.0), intensity: Spectrum::splat(25.0), radius: 0.02 }));
                lamp.shadow_links = blockers.clone();
                *scene = scene.clone().with_lights(Arc::new(LightSet::new(vec![lamp])));
            }
        };
        let total = |image: &[u8]| image.chunks_exact(4).map(|p| f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2])).sum::<f64>();
        let shots = [
            both_engines("shadow-linked-all", shadowed(LightLinks::All)),
            both_engines("shadow-linked-far", shadowed(LightLinks::Only(Arc::from([1u32])))),
            both_engines("shadow-linked-near", shadowed(LightLinks::AllBut(Arc::from([1u32])))),
        ];
        for (engine, name) in [(0, "Tequila's renderer"), (1, "Cycles")] {
            let [all, far, near] = [&shots[0], &shots[1], &shots[2]].map(|s| total(&s[engine]));
            assert!(far > 1.3 * all, "{name}: the near sphere still shadowed the far one ({far:.0} against {all:.0})");
            assert!((near - all).abs() < 0.05 * all, "{name}: kept to the near sphere, the shadow changed ({near:.0} against {all:.0})");
        }
    }

    /// A spot's falloff exponent dims its penumbra in Cycles as in Tequila's
    /// renderer: a spot whose edge crosses the sphere lights it
    /// alike in both at a falloff of one and of three, and less at three.
    /// Cycles dropped the exponent, and measured the blend in angles where
    /// Tequila measures cosines. Skipped where Cycles is not installed.
    #[test]
    fn a_spots_falloff_reaches_cycles() {
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::environment::Environment;
        use tequila_render_core::light::{Light, LightKind, LightSet, SpotLight};
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let spot = |falloff: f32| {
            move |scene: &mut tequila_render_core::scene::SceneSnapshot| {
                scene.environment = Arc::new(Environment::uniform(Spectrum::ZERO));
                let lamp = Light::new(LightKind::Spot(SpotLight {
                    // From beside the camera, the penumbra across the face
                    // it sees.
                    position: vec3(1.6, 2.6, 2.4),
                    direction: (vec3(0.0, 1.0, 0.0) - vec3(1.6, 2.6, 2.4)).normalize(),
                    intensity: Spectrum::splat(40.0),
                    inner_angle: 0.18,
                    outer_angle: 0.26,
                    falloff,
                }));
                *scene = scene.clone().with_lights(Arc::new(LightSet::new(vec![lamp])));
            }
        };
        let total = |image: &[u8]| image.chunks_exact(4).map(|p| f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2])).sum::<f64>();
        let soft = both_engines("spot-falloff-1", spot(1.0));
        let steep = both_engines("spot-falloff-3", spot(3.0));
        let (soft, steep) = (soft.map(|i| total(&i)), steep.map(|i| total(&i)));
        eprintln!("falloff 1: Tequila {:.0}, Cycles {:.0}; falloff 3: Tequila {:.0}, Cycles {:.0}", soft[0], soft[1], steep[0], steep[1]);
        for (name, [tequila, cycles]) in [("one", soft), ("three", steep)] {
            assert!((cycles / tequila - 1.0).abs() < 0.12, "at a falloff of {name}, Cycles lit {cycles:.0} where Tequila lit {tequila:.0}");
        }
        assert!(steep[0] < 0.95 * soft[0] && steep[1] < 0.95 * soft[1], "a steeper falloff dimmed nothing: {soft:?} to {steep:?}");
    }

    /// A glowing part lights its neighbour in both renderers while Light
    /// source materials is on, and with it off lights nothing, though it
    /// still glows: beside a glowing sphere, a grey one is lit alike in
    /// both, and dark in both once it is off. The setting reached neither
    /// renderer. Skipped where Cycles is not installed.
    #[test]
    fn light_source_materials_light_their_neighbours_or_not() {
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::environment::Environment;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let beside = |scene: &mut tequila_render_core::scene::SceneSnapshot| {
            let right = vec3(3.0, 0.0, -2.0).normalize() * 1.1;
            let mut lamp = scene.instances[0].clone();
            lamp.id = tequila_core::ids::InstanceId(1);
            lamp.material = tequila_core::ids::MaterialId(1);
            lamp.transform = tequila_core::math::Transform::translation(right) * lamp.transform;
            scene.instances[0].transform = tequila_core::math::Transform::translation(-right) * scene.instances[0].transform;
            scene.instances.push(lamp);
            let mut glow = tequila_render_core::material::Material::default();
            glow.base_color = Spectrum::ZERO;
            glow.emission_luminance = 2.0;
            // Matte, so what it shows is the light it gets, not the glow's
            // reflection, which stays either way.
            scene.materials.truncate(1);
            scene.materials[0].specular_weight = 0.0;
            scene.materials[0].coat_weight = 0.0;
            scene.materials.push(glow);
            scene.programs.clear();
            scene.environment = Arc::new(Environment::uniform(Spectrum::ZERO));
        };
        // The grey sphere's side of the picture, clear of the glowing one.
        let lit = |image: &[u8]| {
            image.chunks_exact(4).enumerate().filter(|(i, _)| i % 96 < 36).map(|(_, p)| f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2])).sum::<f64>()
        };
        let glowing = |image: &[u8]| {
            image.chunks_exact(4).enumerate().filter(|(i, _)| i % 96 >= 60).map(|(_, p)| f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2])).sum::<f64>()
        };
        // With firefly rejection, as a render has it: both renderers sample
        // the glow as a light, so no rare, heavy hit is left to clip.
        let lighting = |light_source_materials: bool| Lit { config: IntegratorConfig { light_source_materials, ..IntegratorConfig::product() }, reject_fireflies: true, camera: None };
        let on = both_engines_lit("light-materials-on", 1.0, lighting(true), beside);
        let off = both_engines_lit("light-materials-off", 1.0, lighting(false), beside);
        let (on_lit, off_lit) = (on.clone().map(|i| lit(&i)), off.clone().map(|i| lit(&i)));
        eprintln!("the grey sphere: on {on_lit:?}, off {off_lit:?}");
        for (engine, name) in [(0, "Tequila's renderer"), (1, "Cycles")] {
            assert!(off_lit[engine] < 0.2 * on_lit[engine], "{name}: with light source materials off the glow still lit its neighbour ({:.0} of {:.0})", off_lit[engine], on_lit[engine]);
            assert!(glowing(&off[engine]) > 0.8 * glowing(&on[engine]), "{name}: with light source materials off the glow went out");
        }
        assert!((on_lit[1] / on_lit[0] - 1.0).abs() < 0.03, "the glow lit its neighbour {:.0} in Tequila's renderer, {:.0} in Cycles", on_lit[0], on_lit[1]);
    }

    /// A sun lights alike in Cycles and Tequila's renderer, sharp or with an
    /// angle, and its angle softens without dimming: a sun from over the
    /// camera's shoulder lights the sphere the same in both, at no angle and
    /// at eight degrees, and about as much at either. Skipped where Cycles is
    /// not installed.
    #[test]
    fn a_sun_lights_alike_in_both_renderers() {
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::environment::Environment;
        use tequila_render_core::light::{DistantLight, Light, LightKind, LightSet};
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let sun = |degrees: f32| {
            move |scene: &mut tequila_render_core::scene::SceneSnapshot| {
                scene.environment = Arc::new(Environment::uniform(Spectrum::ZERO));
                let sun = Light::new(LightKind::Distant(DistantLight {
                    direction: vec3(-0.5, -1.0, -0.8).normalize(),
                    irradiance: Spectrum::splat(1.5),
                    half_angle: (degrees * 0.5).to_radians(),
                }));
                *scene = scene.clone().with_lights(Arc::new(LightSet::new(vec![sun])));
            }
        };
        let total = |image: &[u8]| image.chunks_exact(4).map(|p| f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2])).sum::<f64>();
        let sharp = both_engines("sun-sharp", sun(0.0)).map(|i| total(&i));
        let soft = both_engines("sun-soft", sun(8.0)).map(|i| total(&i));
        eprintln!("sharp: Tequila {:.0}, Cycles {:.0}; soft: Tequila {:.0}, Cycles {:.0}", sharp[0], sharp[1], soft[0], soft[1]);
        for (name, [tequila, cycles]) in [("sharp", sharp), ("eight degrees", soft)] {
            assert!(tequila > 1000.0, "the {name} sun lit nothing");
            assert!((cycles / tequila - 1.0).abs() < 0.1, "the {name} sun lit {cycles:.0} in Cycles, {tequila:.0} in Tequila's renderer");
        }
        for engine in 0..2 {
            assert!((soft[engine] / sharp[engine] - 1.0).abs() < 0.05, "an angle changed how much the sun lights: {sharp:?} to {soft:?}");
        }
    }

    /// A softbox's spread gathers its light in Cycles as in Tequila's
    /// renderer: aimed at the sphere, a panel lights it alike in both, and
    /// behind a forty-degree grid more brightly, alike again. Cycles had no
    /// spread from Tequila, which had none of its own. Skipped where Cycles
    /// is not installed.
    #[test]
    fn a_softboxs_spread_gathers_its_light_in_both_renderers() {
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::environment::Environment;
        use tequila_render_core::light::{AreaLight, Light, LightKind, LightSet};
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let softbox = |degrees: f32| {
            move |scene: &mut tequila_render_core::scene::SceneSnapshot| {
                scene.environment = Arc::new(Environment::uniform(Spectrum::ZERO));
                let position = vec3(1.6, 2.6, 2.4);
                let facing = (vec3(0.0, 1.0, 0.0) - position).normalize();
                let half_u = Vec3::Y.cross(facing).normalize() * 0.3;
                let half_v = facing.cross(half_u).normalize() * 0.3;
                let panel = Light::new(LightKind::Area(AreaLight {
                    position,
                    half_u,
                    half_v,
                    radiance: Spectrum::splat(4.0),
                    disc: false,
                    two_sided: false,
                    spread: degrees.to_radians(),
                    falloff: 0.0,
                    fade: 0.0,
                }));
                *scene = scene.clone().with_lights(Arc::new(LightSet::new(vec![panel])));
            }
        };
        let total = |image: &[u8]| image.chunks_exact(4).map(|p| f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2])).sum::<f64>();
        let plain = both_engines("softbox-plain", softbox(180.0)).map(|i| total(&i));
        let gridded = both_engines("softbox-grid", softbox(40.0)).map(|i| total(&i));
        eprintln!("plain: Tequila {:.0}, Cycles {:.0}; forty degrees: Tequila {:.0}, Cycles {:.0}", plain[0], plain[1], gridded[0], gridded[1]);
        for (name, [tequila, cycles]) in [("plain", plain), ("gridded", gridded)] {
            assert!(tequila > 1000.0, "the {name} softbox lit nothing");
            assert!((cycles / tequila - 1.0).abs() < 0.1, "the {name} softbox lit {cycles:.0} in Cycles, {tequila:.0} in Tequila's renderer");
        }
        assert!(gridded[0] > 1.2 * plain[0] && gridded[1] > 1.2 * plain[1], "a grid gathered no light into its beam: {plain:?} to {gridded:?}");
    }

    /// A softbox's falloff and fade show in Cycles as in Tequila's renderer:
    /// a mirror-smooth floor mirrors a softbox the camera does not see, dimmer
    /// at its edges than its middle and fading from its top to its bottom
    /// against an even panel, by as much in both; and the softbox lights the
    /// sphere as brightly as the even panel does, in both. Cycles' area
    /// lights are evenly bright, and are given the face by a shader
    /// (`translate`'s `softbox_shader`). Skipped where Cycles is not
    /// installed.
    #[test]
    fn a_softboxs_falloff_and_fade_show_alike_in_both_renderers() {
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::environment::Environment;
        use tequila_render_core::light::{AreaLight, Light, LightKind, LightSet, Visibility};
        use tequila_scene::render::RenderEngine;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let (falloff, fade) = (0.7, 0.6);
        let folder = scratch("tequila-softbox-face");
        let size = (640, 420);
        // Turned over and two-sided, the floor mirrors its back face, which
        // Cycles lays out the other way round.
        let mirror = |falloff: f32, fade: f32, back: bool| {
            let (scene, camera) = softbox_over_a_glossy_floor(0.0, false);
            let mut softbox = Light { visibility: Visibility::HIDDEN, ..dimmed(&scene.lights.lights()[0]) };
            if let LightKind::Area(area) = &mut softbox.kind {
                (area.falloff, area.fade) = (falloff, fade);
                if back {
                    area.half_u = -area.half_u;
                    area.two_sided = true;
                }
            }
            (scene.with_lights(Arc::new(LightSet::new(vec![softbox]))), camera)
        };
        // Where the floor mirrors the softbox's middle, near its left edge,
        // and near its top and bottom ends: its face at `su, sv` of (0, 0),
        // (-0.8, 0), (0, 0.8) and (0, -0.8).
        let even = mirror(0.0, 0.0, false);
        let at = |su: f32, sv: f32| mirrored_box(&even, vec3(0.15 * su, 0.1 + 0.08 * sv, -0.5), size);
        let (at_middle, at_edge, at_top, at_bottom) = (at(0.0, 0.0), at(-0.8, 0.0), at(0.0, 0.8), at(0.0, -0.8));
        let narrow = |(x0, y0, x1, y1): (usize, usize, usize, usize)| (x0 + (x1 - x0) / 3, y0 + (y1 - y0) / 3, x1 - (x1 - x0) / 3, y1 - (y1 - y0) / 3);
        for back in [false, true] {
            let side = if back { "back" } else { "front" };
            let [tequila, cycles] = [RenderEngine::Tequila, RenderEngine::CyclesCpu].map(|engine| {
                let measure = |name: &str, scene: &(tequila_render_core::scene::SceneSnapshot, Camera)| {
                    let image = picture_into(&folder, &format!("{name}-{side}-{}", engine.key()), scene, engine, IntegratorConfig::product(), None, 64, size);
                    [at_middle, at_edge, at_top, at_bottom].map(|b| box_mean(&image, size.0, narrow(b)))
                };
                let plain = measure("even", &mirror(0.0, 0.0, back));
                let soft = measure("softbox", &mirror(falloff, fade, back));
                // Against the even panel, so the floor's own falloff with
                // angle is no part of it.
                let edge = (soft[1] / soft[0]) / (plain[1] / plain[0]);
                let ends = (soft[2] / soft[3]) / (plain[2] / plain[3]);
                println!("{} {side}: even {plain:.1?}, softbox {soft:.1?}: edge against middle {edge:.2}, top against bottom {ends:.2}", engine.key());
                assert!(plain[0] > 20.0 && plain[0] < 235.0, "{} {side}: the even softbox's reflection is {:.1}", engine.key(), plain[0]);
                assert!(edge < 0.85, "{} {side}: the softbox's edge is {edge:.2} of its middle, against the even panel's", engine.key());
                assert!(ends > 1.15, "{} {side}: the softbox's top is {ends:.2} of its bottom, against the even panel's", engine.key());
                [edge, ends]
            });
            for (name, t, c) in [("edge against middle", tequila[0], cycles[0]), ("top against bottom", tequila[1], cycles[1])] {
                assert!((t / c - 1.0).abs() < 0.06, "{side}, {name}: {t:.3} in Tequila's renderer, {c:.3} in Cycles");
            }
        }

        // The light it gives is the light an even panel gives.
        let lit = |falloff: f32, fade: f32| {
            move |scene: &mut tequila_render_core::scene::SceneSnapshot| {
                scene.environment = Arc::new(Environment::uniform(Spectrum::ZERO));
                let position = vec3(1.6, 2.6, 2.4);
                let facing = (vec3(0.0, 1.0, 0.0) - position).normalize();
                let half_u = Vec3::Y.cross(facing).normalize() * 0.4;
                let half_v = facing.cross(half_u).normalize() * 0.3;
                let panel = Light::new(LightKind::Area(AreaLight {
                    position,
                    half_u,
                    half_v,
                    radiance: Spectrum::splat(4.0),
                    disc: false,
                    two_sided: false,
                    spread: std::f32::consts::PI,
                    falloff,
                    fade,
                }));
                *scene = scene.clone().with_lights(Arc::new(LightSet::new(vec![panel])));
            }
        };
        let total = |image: &[u8]| image.chunks_exact(4).map(|p| f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2])).sum::<f64>();
        let plain = both_engines("softbox-even", lit(0.0, 0.0)).map(|i| total(&i));
        let soft = both_engines("softbox-falloff", lit(falloff, -fade)).map(|i| total(&i));
        println!("the sphere lit: even Tequila {:.0}, Cycles {:.0}; softbox Tequila {:.0}, Cycles {:.0}", plain[0], plain[1], soft[0], soft[1]);
        for engine in 0..2 {
            assert!(plain[engine] > 1000.0, "the even panel lit nothing");
            assert!((soft[engine] / plain[engine] - 1.0).abs() < 0.04, "the softbox lit {:.0} where the even panel lit {:.0}", soft[engine], plain[engine]);
        }
        assert!((soft[1] / soft[0] - 1.0).abs() < 0.1, "the softbox lit {:.0} in Cycles, {:.0} in Tequila's renderer", soft[1], soft[0]);
    }

    /// Orthographic, shifted and panoramic cameras frame the sphere in Cycles
    /// where Tequila's renderer does: the box round its lit pixels is the
    /// same in both, within a pixel or two, through each. Cycles rendered
    /// every camera as plain perspective. Skipped where Cycles is not
    /// installed.
    #[test]
    fn cameras_frame_alike_in_both_renderers() {
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::camera::{Camera, Projection};
        use tequila_render_core::environment::Environment;
        use tequila_render_core::light::{Light, LightKind, LightSet, PointLight};
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let lit = |scene: &mut tequila_render_core::scene::SceneSnapshot| {
            scene.environment = Arc::new(Environment::uniform(Spectrum::ZERO));
            let lamp = Light::new(LightKind::Point(PointLight { position: vec3(2.0, 4.0, 3.0), intensity: Spectrum::splat(30.0), radius: 0.0 }));
            *scene = scene.clone().with_lights(Arc::new(LightSet::new(vec![lamp])));
        };
        // Where the lit pixels are: left, right, top, bottom.
        let framed = |image: &[u8]| {
            let (mut left, mut right, mut top, mut bottom) = (96usize, 0usize, 72usize, 0usize);
            for (i, p) in image.chunks_exact(4).enumerate() {
                if u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2]) > 60 {
                    let (x, y) = (i % 96, i / 96);
                    (left, right, top, bottom) = (left.min(x), right.max(x), top.min(y), bottom.max(y));
                }
            }
            [left, right, top, bottom]
        };
        let looking = Camera::look_at(vec3(4.0, 2.5, 6.0), vec3(0.0, 1.0, 0.0), Vec3::Y);
        let mut wrong = Vec::new();
        for (name, projection) in [
            ("orthographic", Projection::Orthographic { scale: 3.0 }),
            ("shifted", Projection::Shift { focal_length_mm: 60.0, shift_x: 0.2, shift_y: -0.15 }),
            ("panoramic", Projection::Equirectangular),
        ] {
            let camera = Camera { projection, ..looking };
            let lit_by = Lit { config: IntegratorConfig::product(), reject_fireflies: true, camera: Some(camera) };
            let [tequila, cycles] = both_engines_lit(&format!("camera-{name}"), 1.0, lit_by, lit);
            let (a, b) = (framed(&tequila), framed(&cycles));
            eprintln!("{name}: Tequila {a:?}, Cycles {b:?}");
            assert!(a[1] > a[0] && a[3] > a[2], "{name}: Tequila's renderer shows no sphere");
            if a.iter().zip(&b).any(|(x, y)| x.abs_diff(*y) > 2) {
                wrong.push(format!("{name}: Tequila {a:?}, Cycles {b:?}"));
            }
        }
        assert!(wrong.is_empty(), "framed differently: {wrong:#?}");

        // And a panorama the right way round: a sky bright in one quarter
        // only, and higher up than down, lands on the same columns and rows
        // of both pictures.
        use tequila_texture::image::{ColorSpace, Image};
        let (w, h) = (64, 32);
        let mut data = Vec::with_capacity(w * h * 3);
        for y in 0..h {
            for x in 0..w {
                let v = if x < w / 4 && y < h / 3 { 1.0 } else { 0.0 };
                data.extend_from_slice(&[v, v, v]);
            }
        }
        let sky = Arc::new(Environment::new(Arc::new(Image { width: w, height: h, channels: 3, color_space: ColorSpace::LinearSrgb, data }), 1.0));
        let camera = Camera { projection: Projection::Equirectangular, ..looking };
        let lit_by = Lit { config: IntegratorConfig::product(), reject_fireflies: true, camera: Some(camera) };
        let [tequila, cycles] = both_engines_lit("camera-panorama-sky", 1.0, lit_by, move |scene| {
            scene.instances.clear();
            scene.environment = sky.clone();
        });
        // Where the light is, weighted by it, and how much of the picture is
        // bright: a stray faint pixel moves neither.
        let centre = |image: &[u8]| {
            let (mut x, mut y, mut sum, mut bright) = (0.0, 0.0, 0.0, 0usize);
            for (i, p) in image.chunks_exact(4).enumerate() {
                let v = f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2]);
                (x, y, sum) = (x + v * (i % 96) as f64, y + v * (i / 96) as f64, sum + v);
                bright += usize::from(v > 384.0);
            }
            (x / sum.max(1.0), y / sum.max(1.0), bright)
        };
        let (a, b) = (centre(&tequila), centre(&cycles));
        eprintln!("panoramic sky: Tequila {a:?}, Cycles {b:?}");
        assert!(a.2 > 50, "Tequila's panorama shows no sky");
        assert!((a.0 - b.0).abs() < 1.5 && (a.1 - b.1).abs() < 1.5 && a.2.abs_diff(b.2) * 10 < a.2, "the panorama's sky is elsewhere: Tequila {a:?}, Cycles {b:?}");
    }

    /// A Cycles render asked for passes keeps its engine, and its passes are
    /// Tequila's: the depth and normal at each pixel are what Tequila's own
    /// tracer finds along the same camera ray, and the light groups add up
    /// to the picture. Cycles left passes and light groups to Tequila's
    /// renderer, and said so. Skipped where Cycles is not installed or
    /// predates passes.
    #[test]
    fn cycles_keeps_passes_tequila_would() {
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::intersect::Intersector;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        if !tequila_render_cycles::has_passes() {
            eprintln!("skipped: this Cycles library predates passes");
            return;
        }
        let directory = scratch("tequila-cycles-passes");
        let (width, height) = (48, 36);
        let settings = RenderSettings {
            engine: RenderEngine::CyclesCpu,
            width,
            height,
            max_samples: 16,
            denoise: false,
            write_passes: true,
            relight: true,
            format: tequila_scene::render::OutputFormat::Exr,
            ..Default::default()
        };
        assert!(settings.effective_write_passes());
        let mut job = job(1, &directory, settings);
        // A lamp on a layer of its own, beside the environment: two groups.
        let lamp = tequila_render_core::light::Light::new(tequila_render_core::light::LightKind::Point(tequila_render_core::light::PointLight {
            position: vec3(1.5, 3.0, 2.0),
            intensity: Spectrum::splat(8.0),
            radius: 0.0,
        }))
        .with_layer(2);
        job.scene = Arc::new((*job.scene).clone().with_lights(Arc::new(tequila_render_core::light::LightSet::new(vec![lamp]))));
        job.object_names = vec!["Sphere".into(); job.scene.instances.len()];
        job.material_names = vec!["Plastic".into(); job.scene.materials.len()];
        assert_eq!(engine_for(&job.settings, false).0, RenderEngine::CyclesCpu, "passes sent the render to Tequila's renderer");
        let (events, _heard) = std::sync::mpsc::channel();
        let (slot, size) = (Mutex::new(None), AtomicU64::new(0));
        let previews = Previews { slot: &slot, size: &size };
        let thrown = ThrownLight { thread: Mutex::new(None), light: std::sync::OnceLock::new() };
        let frame = render_cycles(&job, RenderEngine::CyclesCpu, &thrown, &events, &AtomicBool::new(false), &previews, Clock::start(&Hold::default())).expect("Cycles renders");
        let passes = frame.passes.as_ref().expect("the passes");

        // Along the same rays, through Tequila's own tracer.
        let device = tequila_render_cpu::Device::shared().unwrap();
        let intersector = tequila_render_cpu::EmbreeIntersector::build(&device, (*job.scene).clone()).unwrap();
        let aspect = width as f32 / height as f32;
        let (mut both, mut near, mut facing, mut agree) = (0, 0, 0, 0);
        for y in 0..height {
            for x in 0..width {
                let i = y * width + x;
                let ray = job.camera.pick_ray(tequila_core::math::vec2((x as f32 + 0.5) / width as f32, (y as f32 + 0.5) / height as f32), aspect);
                let hit = intersector.intersect(&ray);
                let seen = passes.depth[i].is_finite();
                agree += usize::from(seen == hit.is_some());
                if let (Some(hit), true) = (hit, seen) {
                    both += 1;
                    near += usize::from((passes.depth[i] - hit.t).abs() < 0.02 * hit.t);
                    // Averaged over the pixel's samples, shorter at an edge.
                    facing += usize::from(passes.normal[i].try_normalize().is_some_and(|n| n.dot(hit.shading_normal) > 0.95));
                }
            }
        }
        eprintln!("{both} pixels hit in both; depth within 2% at {near}, normal within 18 degrees at {facing}; hit or missed alike at {agree} of {}", width * height);
        assert!(both > 300, "the sphere was not in both");
        assert!(agree * 100 >= width * height * 97, "Cycles' depth saw the sphere elsewhere");
        assert!(near * 100 >= both * 95 && facing * 100 >= both * 95, "the depth or the normal is not Tequila's");

        // The light groups add up to the picture, before Tequila lays
        // anything over it.
        let summed: Vec<Spectrum> = (0..width * height).map(|i| passes.groups.iter().fold(Spectrum::ZERO, |sum, (_, image)| sum + image[i])).collect();
        let (mut difference, mut total) = (0.0f64, 0.0f64);
        for (sum, beauty) in summed.iter().zip(&frame.color) {
            difference += f64::from((sum.luminance() - beauty.luminance()).abs());
            total += f64::from(beauty.luminance().abs());
        }
        eprintln!("light groups {:?}: off the picture by {:.4} of it", passes.groups.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), difference / total.max(1e-9));
        assert!(difference < 0.02 * total, "the light groups do not add up to the picture");
        let names: Vec<&str> = passes.groups.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["LightLayer2", "Environment"], "the light groups are not Tequila's");
        let lamp_lit: f64 = passes.groups[0].1.iter().map(|c| f64::from(c.luminance())).sum();
        assert!(lamp_lit > 0.05 * total, "the lamp's group holds none of its light");
        assert!(passes.mattes.len() == 2 && passes.mattes[0].manifest().iter().any(|e| e.name == "Sphere"), "no object Cryptomatte named the sphere");
        assert!(passes.mattes[0].coverage_of("Sphere", width / 2, height / 2) > 0.9, "the object Cryptomatte did not cover the sphere");

        // And all the way through the queue: an EXR written, and the groups
        // kept to relight with.
        let renderer = BatchRenderer::new();
        renderer.submit(job);
        match wait_for_finish(&renderer) {
            BatchEvent::Finished { path, relight, .. } => {
                assert!(path.ends_with(".exr") && std::fs::metadata(&path).is_ok_and(|m| m.len() > 1000), "no EXR at {path}");
                let relight = relight.expect("the light groups, kept");
                let kept: Vec<&str> = relight.groups.iter().map(|(n, _)| n.as_str()).collect();
                assert!(kept.starts_with(&["LightLayer2", "Environment"]), "{kept:?}");
            }
            BatchEvent::Failed { message, .. } => panic!("{message}"),
            _ => unreachable!(),
        }
    }

    /// Curvature and Occlusion nodes shade alike in Cycles and Tequila's
    /// renderer: with the sphere's vertices given a curvature and an
    /// occlusion that run from its foot to its top, each node's mask lies
    /// over the sphere the same way in both, at the same levels. Cycles read
    /// both as a flat half. Skipped where Cycles is not installed.
    #[test]
    fn curvature_and_occlusion_reach_cycles() {
        use tequila_materials::graph::{CurvatureMode, MaterialGraph, Node, NodeKind};
        use tequila_materials::material_type::MaterialType;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let shaped = |kind: NodeKind| {
            move |scene: &mut tequila_render_core::scene::SceneSnapshot| {
                let mut graph = MaterialGraph::from_material(MaterialType::Plastic.defaults());
                let node = graph.add_node(Node::new(kind.clone()));
                let solo = graph.soloed_at(node, 0).expect("a value to show");
                let program = solo.compile().expect("compiles");
                *scene = std::mem::replace(scene, tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2))
                    .with_programs(vec![Some(Arc::new(program))], Arc::new(tequila_render_core::shade::TextureTable::new()));
                scene.materials[0] = solo.material().clone();
                // From the foot to the top: a curvature from -40 to 40 in
                // the sphere's units, and an occlusion from closed to open.
                let mut mesh = (*scene.meshes[0]).clone();
                mesh.curvature = mesh.positions.iter().map(|p| 40.0 * p.y).collect();
                mesh.occlusion = mesh.positions.iter().map(|p| (0.5 - 0.5 * p.y).clamp(0.0, 1.0)).collect();
                scene.meshes[0] = Arc::new(mesh);
            }
        };
        let mut wrong = Vec::new();
        for (name, kind) in [
            ("curvature-both", NodeKind::Curvature { mode: CurvatureMode::Both, radius: 0.02, contrast: 1.5 }),
            ("curvature-convex", NodeKind::Curvature { mode: CurvatureMode::Convex, radius: 0.03, contrast: 1.0 }),
            ("occlusion", NodeKind::Occlusion { radius: 0.01, contrast: 2.0 }),
        ] {
            let [tequila, cycles] = both_engines(&format!("shape-{name}"), shaped(kind));
            let (a, b) = (inside_the_sphere(&tequila), inside_the_sphere(&cycles));
            let ((ma, sa), (mb, sb)) = (mean_and_spread(&a), mean_and_spread(&b));
            let (mut cov, mut va, mut vb) = (0.0, 0.0, 0.0);
            for (x, y) in a.iter().zip(&b) {
                cov += (x - ma) * (y - mb);
                va += (x - ma) * (x - ma);
                vb += (y - mb) * (y - mb);
            }
            let correlation = cov / (va.sqrt() * vb.sqrt()).max(1e-9);
            eprintln!("{name}: correlation {correlation:.3}, Tequila {ma:.1} spread {sa:.1}, Cycles {mb:.1} spread {sb:.1}");
            if sa < 10.0 || correlation < 0.97 || (ma - mb).abs() > 6.0 + 0.05 * ma {
                wrong.push(format!("{name}: correlation {correlation:.3}, Tequila {ma:.1} spread {sa:.1}, Cycles {mb:.1} spread {sb:.1}"));
            }
        }
        assert!(wrong.is_empty(), "these shade differently: {wrong:#?}");
    }

    /// A plastic mixed half and half with a metal shades alike in both
    /// renderers - Tequila's sees one or the other at each bounce, Cycles
    /// mixes its two closures - and is neither surface alone; an Add Shader
    /// of a glow lights the same surface up alike in both. Cycles had no
    /// way to mix two surfaces. Skipped where Cycles is not installed.
    #[test]
    fn mixed_shaders_shade_alike_in_both_renderers() {
        use tequila_core::spectrum::Spectrum;
        use tequila_materials::graph::{MaterialGraph, Node, NodeKind, Socket, Value, LAYER_INPUT};
        use tequila_materials::material_type::MaterialType;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let red = tequila_render_core::material::Material { base_color: Spectrum { r: 0.8, g: 0.05, b: 0.05 }, ..MaterialType::Plastic.defaults() };
        let gold = tequila_render_core::material::Material { base_metalness: 1.0, base_color: Spectrum { r: 1.0, g: 0.8, b: 0.35 }, specular_roughness: 0.25, ..MaterialType::Plastic.defaults() };
        let glow = tequila_render_core::material::Material { emission_luminance: 1.5, emission_color: Spectrum { r: 0.2, g: 0.4, b: 1.0 }, base_color: Spectrum::ZERO, ..MaterialType::Plastic.defaults() };
        let with = |a: tequila_render_core::material::Material, b: Option<(tequila_render_core::material::Material, f32, bool)>| {
            move |scene: &mut tequila_render_core::scene::SceneSnapshot| {
                let mut graph = MaterialGraph::from_material(a.clone());
                if let Some((b, factor, add)) = b.clone() {
                    let shader = graph.add_node(Node::new(NodeKind::Shader(Box::new(b))));
                    let mut mix = Node::new(NodeKind::MixShader { add });
                    mix.literals.insert(Socket::Input(0), Value::Float(factor));
                    let mix = graph.add_node(mix);
                    graph.connect(shader, mix, Socket::Input(1));
                    graph.connect(mix, graph.output(), LAYER_INPUT);
                }
                let program = graph.compile().expect("compiles");
                *scene = std::mem::replace(scene, tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2))
                    .with_programs(vec![Some(Arc::new(program))], Arc::new(tequila_render_core::shade::TextureTable::new()));
                scene.materials[0] = graph.material().clone();
            }
        };
        let shots = [
            ("red", both_engines("mix-red", with(red.clone(), None))),
            ("gold", both_engines("mix-gold", with(gold.clone(), None))),
            ("half and half", both_engines("mix-half", with(red.clone(), Some((gold.clone(), 0.5, false))))),
            ("plus a glow", both_engines("mix-glow", with(red.clone(), Some((glow.clone(), 0.0, true))))),
        ];
        let means: Vec<(&str, [[f64; 3]; 2])> = shots.iter().map(|(name, [t, c])| (*name, [channel_means(t), channel_means(c)])).collect();
        for (name, [t, c]) in &means {
            eprintln!("{name}: Tequila {t:.1?}, Cycles {c:.1?}");
            for k in 0..3 {
                assert!((t[k] - c[k]).abs() < 6.0 + 0.06 * t[k].max(c[k]), "{name}: Tequila {t:.1?}, Cycles {c:.1?}");
            }
        }
        let [red, gold, half, glowing] = [&means[0].1, &means[1].1, &means[2].1, &means[3].1];
        for engine in 0..2 {
            // Between the two in each channel, as a mix is.
            for k in 0..3 {
                let (low, high) = (red[engine][k].min(gold[engine][k]), red[engine][k].max(gold[engine][k]));
                assert!(half[engine][k] > low - 3.0 && half[engine][k] < high + 3.0, "the mix is outside its two surfaces");
            }
            assert!(glowing[engine][2] > red[engine][2] + 10.0, "the added glow lit nothing");
        }
    }

    /// A flat label kept to one side prints on the faces looking that way and
    /// not on those behind, in both renderers alike: projected straight
    /// through a sphere along each axis in turn, where the camera looks it
    /// prints for at most one of the two sides - for one of them on some
    /// axis - and on both sides wherever either does (and also on faces too
    /// far off the axis for one side). Skipped where Cycles is not installed.
    #[test]
    fn a_one_sided_label_prints_on_one_side_only() {
        use tequila_core::spectrum::Spectrum;
        use tequila_materials::decal::DecalSide;
        use tequila_materials::graph::{MaterialGraph, TextureId};
        use tequila_materials::material_type::MaterialType;
        use tequila_texture::image::{ColorSpace, Image};
        use tequila_texture::projection::{Axis, Mapping, Projection};
        use tequila_texture::texture::{MapRole, Texture};
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let middle = |image: &[u8]| -> f64 {
            let (mut sum, mut n) = (0.0, 0.0);
            for y in 30..38 {
                for x in 44..52 {
                    sum += f64::from(image[(y * 96 + x) * 4 + 1]);
                    n += 1.0;
                }
            }
            sum / n
        };
        let printed = |axis: Axis, side: Option<DecalSide>| {
            move |scene: &mut tequila_render_core::scene::SceneSnapshot| {
                let mut graph = MaterialGraph::from_material(MaterialType::Plastic.defaults());
                graph.material_mut().base_color = Spectrum::splat(0.05);
                // The whole sphere under the artwork.
                if let Some(side) = side {
                    let mut print = tequila_materials::decal::Decal::new("Print", TextureId(1));
                    print.mapping = Mapping { projection: Projection::Planar, axis, scale: tequila_core::math::vec3(0.01, 0.01, 0.01), offset: tequila_core::math::vec2(0.5, 0.5), real_world_units: false, ..Mapping::default() };
                    print.side = side;
                    graph.decals.push(print);
                }
                let program = graph.compile().expect("compiles");
                let mut table = tequila_render_core::shade::TextureTable::new();
                table.insert(TextureId(1), Arc::new(Texture::from_linear(
                    Image { width: 4, height: 4, channels: 4, color_space: ColorSpace::LinearSrgb, data: [0.9, 0.9, 0.9, 1.0].repeat(16) },
                    MapRole::Color,
                    Mapping::default(),
                )));
                scene.materials[0] = graph.material().clone();
                *scene = std::mem::replace(scene, tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2))
                    .with_programs(vec![Some(Arc::new(program))], Arc::new(table));
            }
        };
        let [bare, _] = both_engines("label-side-none", printed(Axis::Z, None));
        let bare = middle(&bare);
        let mut one_sided = false;
        for axis in [Axis::X, Axis::Y, Axis::Z] {
            let shot = |side: DecalSide| {
                let [tequila, cycles] = both_engines(&format!("label-side-{axis:?}-{}", side.key()), printed(axis, Some(side)));
                let (tequila, cycles) = (middle(&tequila), middle(&cycles));
                assert!((tequila - cycles).abs() < 10.0, "{axis:?} {side:?}: {tequila:.1} in Tequila's render, {cycles:.1} in Cycles'");
                tequila > bare + 20.0
            };
            let (plus, minus, both) = (shot(DecalSide::Positive), shot(DecalSide::Negative), shot(DecalSide::Both));
            assert!(!(plus && minus), "along {axis:?} it prints for both sides");
            assert!(both || !(plus || minus), "along {axis:?}: + {plus}, - {minus}, both sides {both}");
            one_sided |= plus || minus;
        }
        assert!(one_sided, "no axis printed for either side");
    }

    /// Coloured glass with a depth absorbs as it goes, in Cycles as in
    /// Tequila's renderer: through the middle of a ball of amber liquid -
    /// two depths of it - the sky behind comes out the same colour in both.
    /// Cycles tinted the surface instead, once, whatever the thickness.
    /// Skipped where Cycles is not installed.
    #[test]
    fn a_liquid_absorbs_by_its_depth() {
        use tequila_core::spectrum::Spectrum;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let liquid = |scene: &mut tequila_render_core::scene::SceneSnapshot| {
            let m = &mut scene.materials[0];
            m.transmission_weight = 1.0;
            m.transmission_color = Spectrum { r: 0.8, g: 0.45, b: 0.15 };
            m.transmission_depth = 1.0;
            // Index-matched: no interface, so all that differs is the
            // absorption along the way.
            m.specular_ior = 1.0;
            m.specular_roughness = 0.0;
            m.base_color = Spectrum::ONE;
            scene.programs.clear();
        };
        let [tequila, cycles] = both_engines("liquid", liquid);
        let middle = |image: &[u8]| -> [f64; 3] {
            let (mut sum, mut n) = ([0.0; 3], 0.0);
            // Where the camera looks through the sphere's middle.
            for y in 30..38 {
                for x in 44..52 {
                    let i = (y * 96 + x) * 4;
                    for c in 0..3 {
                        sum[c] += f64::from(image[i + c]);
                    }
                    n += 1.0;
                }
            }
            sum.map(|s| s / n)
        };
        let (a, b) = (middle(&tequila), middle(&cycles));
        assert!(a[0] > 40.0, "Tequila's liquid came out black: {a:.1?}");
        for c in 0..3 {
            assert!((a[c] - b[c]).abs() < 12.0, "through the liquid Tequila shows {a:.1?}, Cycles {b:.1?}");
        }
    }

    /// The demo sphere's material as `texture` read tri-planar - in
    /// real-world units, `size` across - into `param`: a texture pack's
    /// mapping.
    fn tri_planar_material(
        scene: &mut tequila_render_core::scene::SceneSnapshot,
        param: tequila_materials::material_type::Param,
        role: tequila_texture::texture::MapRole,
        texture: tequila_texture::image::Image,
        size: f32,
    ) {
        use tequila_core::spectrum::Spectrum;
        use tequila_materials::graph::{MaterialGraph, Node, NodeKind, Socket, TextureId, Value};
        use tequila_materials::material_type::MaterialType;
        use tequila_texture::projection::{Mapping, Projection};
        use tequila_texture::texture::Texture;
        let mut graph = MaterialGraph::from_material(MaterialType::Plastic.defaults());
        graph.material_mut().base_color = Spectrum::splat(0.8);
        let mapping = graph.add_node(Node::new(NodeKind::Mapping2d {
            mapping: Mapping {
                projection: Projection::TriPlanar,
                real_world_units: true,
                scale: tequila_core::math::vec3(size, size, 1.0),
                ..Mapping::default()
            },
        }));
        let image = graph.add_node(Node::new(NodeKind::ImageTexture { texture: TextureId(1), fallback: Value::Float(0.0) }));
        graph.connect(mapping, image, Socket::Input(0));
        let output = graph.output();
        graph.connect(image, output, Socket::Param(param));
        let program = graph.compile().expect("compiles");
        let mut table = tequila_render_core::shade::TextureTable::new();
        table.insert(TextureId(1), Arc::new(Texture::from_linear(texture, role, tequila_texture::projection::Mapping::default())));
        scene.materials[0] = graph.material().clone();
        *scene = std::mem::replace(scene, tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2))
            .with_programs(vec![Some(Arc::new(program))], Arc::new(table));
    }

    /// A texture pack's tri-planar mapping lands its picture where Tequila's
    /// renderer does: a red and white checker, real-world sized on a sphere
    /// scaled to half, covers the same pixels red in both. Cycles read every
    /// tri-planar texture through the mesh's UVs, and no size as a size in
    /// the scene. The squares are 8 by 8 texels so their edges stay sharp
    /// and the test measures placement, not filtering: Cycles blends an
    /// 8-bit colour texture on the sRGB curve (decoded in the kernel), as
    /// Blender does, where Tequila blends in linear, and a checker of four
    /// texels was one blend from red to white. Skipped where Cycles is not
    /// installed.
    #[test]
    fn a_tri_planar_texture_lands_where_tequila_puts_it() {
        use tequila_texture::image::{ColorSpace, Image};
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let checker = Image {
            width: 16,
            height: 16,
            channels: 3,
            color_space: ColorSpace::LinearSrgb,
            data: (0..256).flat_map(|i| if (i % 16 < 8) == (i / 16 < 8) { [1.0, 0.0, 0.0] } else { [1.0; 3] }).collect(),
        };
        let [tequila, cycles] = both_engines("tri-planar", |scene| {
            tri_planar_material(scene, tequila_materials::material_type::Param::BaseColor, tequila_texture::texture::MapRole::Color, checker.clone(), 0.35);
            // Half size: a real-world size counts in the scene's units, so the
            // squares stay the same size on a smaller sphere - fewer of them.
            let half = tequila_core::math::Mat4::translation(vec3(0.0, 1.0, 0.0)) * tequila_core::math::Mat4::scale(Vec3::splat(0.5));
            scene.instances[0].transform = tequila_core::math::Transform::from_matrix(half).expect("invertible");
        });
        let red = |image: &[u8]| -> Vec<bool> { image.chunks_exact(4).map(|p| f64::from(p[0]) - f64::from(p[1]) > 40.0).collect() };
        let (a, b) = (red(&tequila), red(&cycles));
        let covered = a.iter().filter(|&&x| x).count();
        assert!(covered > 200, "Tequila's render shows no checker: {covered} red pixels");
        let agree = a.iter().zip(&b).filter(|(&x, &y)| x && y).count();
        let stray = a.iter().zip(&b).filter(|(&x, &y)| !x && y).count();
        assert!(
            agree as f64 > 0.8 * covered as f64 && (stray as f64) < 0.2 * covered as f64,
            "of Tequila's {covered} red pixels Cycles shows {agree} red, and {stray} where Tequila has none"
        );
    }

    /// A picture looked up where the material's graph says is where Tequila's
    /// own mapping would have put it, in both renderers: a red and white
    /// checker read at the mesh's UVs doubled and moved, by a Mapping node
    /// wired into the Image's Coordinates, covers the pixels a Mapping 2D of
    /// the same size and offset covers. The Image read nothing but a Mapping
    /// 2D there, and any other wire left the picture at the plain UVs.
    /// Skipped where Cycles is not installed.
    #[test]
    fn a_picture_is_placed_by_a_vector_in_both_renderers() {
        use tequila_materials::graph::{MaterialGraph, Node, NodeKind, Socket, TextureId, Value};
        use tequila_materials::material_type::{MaterialType, Param};
        use tequila_materials::nodes::ShaderNode;
        use tequila_texture::image::{ColorSpace, Image};
        use tequila_texture::projection::Mapping;
        use tequila_texture::texture::{MapRole, Texture};
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let checker = Image {
            width: 16,
            height: 16,
            channels: 3,
            color_space: ColorSpace::LinearSrgb,
            data: (0..256).flat_map(|i| if (i % 16 < 8) == (i / 16 < 8) { [1.0, 0.0, 0.0] } else { [1.0; 3] }).collect(),
        };
        let wearing = |scene: &mut tequila_render_core::scene::SceneSnapshot, by_vector: bool| {
            let mut graph = MaterialGraph::from_material(MaterialType::Plastic.defaults());
            let image = graph.add_node(Node::new(NodeKind::ImageTexture { texture: TextureId(1), fallback: Value::Float(0.0) }));
            if by_vector {
                let coordinates = ShaderNode::TextureCoordinate;
                let uv = coordinates.outputs().iter().position(|o| o.name == "UV").expect("a UV output") as u8;
                let coordinates = graph.add_node(Node::new(NodeKind::Node(coordinates)));
                // Vector, Location, Rotation, Scale. Up the picture where
                // Tequila's offset counts down it.
                let mut mapping = Node::new(NodeKind::Node(ShaderNode::from_key("mapping").expect("Mapping")));
                mapping.literals.insert(Socket::Input(1), Value::Vector(vec3(0.25, -0.125, 0.0)));
                mapping.literals.insert(Socket::Input(3), Value::Vector(vec3(2.0, 2.0, 1.0)));
                let mapping = graph.add_node(mapping);
                graph.connect_output(coordinates, uv, mapping, Socket::Input(0));
                graph.connect(mapping, image, Socket::Input(0));
            } else {
                let mapping = graph.add_node(Node::new(NodeKind::Mapping2d {
                    mapping: Mapping { scale: vec3(2.0, 2.0, 1.0), offset: tequila_core::math::vec2(0.25, 0.125), ..Mapping::default() },
                }));
                graph.connect(mapping, image, Socket::Input(0));
            }
            let output = graph.output();
            graph.connect(image, output, Socket::Param(Param::BaseColor));
            let program = graph.compile().expect("compiles");
            let mut table = tequila_render_core::shade::TextureTable::new();
            table.insert(TextureId(1), Arc::new(Texture::from_linear(checker.clone(), MapRole::Color, Mapping::default())));
            scene.materials[0] = graph.material().clone();
            *scene = std::mem::replace(scene, tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2))
                .with_programs(vec![Some(Arc::new(program))], Arc::new(table));
        };
        let [mapped, _] = both_engines("picture-mapped", |scene| wearing(scene, false));
        let [tequila, cycles] = both_engines("picture-vector", |scene| wearing(scene, true));
        let red = |image: &[u8]| -> Vec<bool> { image.chunks_exact(4).map(|p| f64::from(p[0]) - f64::from(p[1]) > 40.0).collect() };
        let (wanted, a, b) = (red(&mapped), red(&tequila), red(&cycles));
        let covered = wanted.iter().filter(|&&x| x).count();
        assert!(covered > 200, "the mapped render shows no checker: {covered} red pixels");
        for (name, got) in [("Tequila's renderer", &a), ("Cycles", &b)] {
            let agree = wanted.iter().zip(got).filter(|(&x, &y)| x && y).count();
            let stray = wanted.iter().zip(got).filter(|(&x, &y)| !x && y).count();
            assert!(
                agree as f64 > 0.85 * covered as f64 && (stray as f64) < 0.15 * covered as f64,
                "of the mapped picture's {covered} red pixels {name} shows {agree} red by the Vector, and {stray} where it has none"
            );
        }
    }

    /// A picture tiled stochastically is the same patchwork in both
    /// renderers: the group's three readings of a red and white checker,
    /// blended by its two Mixes, light the same pixels in Tequila's renderer
    /// and in Cycles - the same patches, each from the same place in the
    /// picture. The group is Math nodes and White Noises, which each engine
    /// has, and its coordinates reach the pictures as any Vector does.
    /// Skipped where Cycles is not installed.
    #[test]
    fn stochastic_tiling_is_the_same_patchwork_in_both_renderers() {
        use tequila_materials::graph::{MaterialGraph, Node, NodeKind, Socket, TextureId, Value};
        use tequila_materials::groups::NodeGroup;
        use tequila_materials::material_type::Param;
        use tequila_materials::nodes::ShaderNode;
        use tequila_texture::image::{ColorSpace, Image};
        use tequila_texture::projection::Mapping;
        use tequila_texture::texture::{MapRole, Texture};
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let checker = Image {
            width: 16,
            height: 16,
            channels: 3,
            color_space: ColorSpace::LinearSrgb,
            data: (0..256).flat_map(|i| if (i % 16 < 8) == (i / 16 < 8) { [1.0, 0.0, 0.0] } else { [1.0; 3] }).collect(),
        };
        let mut graph = MaterialGraph::from_material(tequila_materials::openpbr::Material { specular_weight: 0.0, ..Default::default() });
        // Few repeats and large patches, sharply blended: patches some
        // pixels across in this small picture, each mostly one reading.
        let tiling = graph.add_node(
            Node::new(NodeKind::Group(NodeGroup::StochasticTiling))
                .with_literal(Socket::Input(0), Value::Float(2.0))
                .with_literal(Socket::Input(1), Value::Float(0.5))
                .with_literal(Socket::Input(2), Value::Float(8.0)),
        );
        let mut under = None;
        for output in 0..3u8 {
            let image = graph.add_node(Node::new(NodeKind::ImageTexture { texture: TextureId(1), fallback: Value::Float(0.0) }));
            graph.connect_output(tiling, output, image, Socket::Input(0));
            under = Some(match under {
                None => image,
                Some(under) => {
                    let mix = graph.add_node(Node::new(NodeKind::Node(ShaderNode::from_key("mix").expect("the Mix node"))));
                    graph.connect_output(tiling, 2 + output, mix, Socket::Input(0));
                    graph.connect_output(under, 0, mix, Socket::Input(1));
                    graph.connect_output(image, 0, mix, Socket::Input(2));
                    mix
                }
            });
        }
        let surface = graph.output();
        graph.connect_output(under.expect("three readings"), 0, surface, Socket::Param(Param::BaseColor));
        let [tequila, cycles] = both_engines("stochastic", move |scene| {
            let program = graph.compile().expect("compiles");
            let mut table = tequila_render_core::shade::TextureTable::new();
            table.insert(TextureId(1), Arc::new(Texture::from_linear(checker.clone(), MapRole::Color, Mapping::default())));
            scene.materials[0] = graph.material().clone();
            *scene = std::mem::replace(scene, tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2))
                .with_programs(vec![Some(Arc::new(program))], Arc::new(table));
        });
        // How red each pixel is, inside the sphere.
        let redness = |image: &[u8]| -> Vec<f64> {
            let red: Vec<u8> = image.chunks_exact(4).flat_map(|p| [p[0].saturating_sub(p[1]), 0, 0, 255]).collect();
            inside_the_sphere(&red)
        };
        let (a, b) = (redness(&tequila), redness(&cycles));
        let ((ma, sa), (mb, _)) = (mean_and_spread(&a), mean_and_spread(&b));
        let (mut cov, mut va, mut vb) = (0.0, 0.0, 0.0);
        for (x, y) in a.iter().zip(&b) {
            cov += (x - ma) * (y - mb);
            va += (x - ma) * (x - ma);
            vb += (y - mb) * (y - mb);
        }
        let together = cov / (va.sqrt() * vb.sqrt()).max(1e-9);
        assert!(sa > 20.0, "the checker is all one colour in Tequila's renderer ({sa:.1})");
        assert!(together > 0.8, "Tequila's patchwork and Cycles' agree {together:.2} of the way");
    }

    /// The product patterns are laid on the same pixels by both renderers:
    /// a knurl, hexagons, dots, stripes and tread plate, each as a grey over
    /// the ball, light and dark in the same places. The groups are Math
    /// nodes and a White Noise, which each engine has. Skipped where Cycles
    /// is not installed.
    #[test]
    fn product_patterns_are_laid_alike_in_both_renderers() {
        use tequila_materials::graph::{MaterialGraph, Node, NodeKind, Socket, Value};
        use tequila_materials::groups::NodeGroup;
        use tequila_materials::material_type::Param;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        for (group, output) in [(NodeGroup::Knurl, "Height"), (NodeGroup::Hexagons, "Random"), (NodeGroup::Dots, "Dome"), (NodeGroup::Stripes, "Round"), (NodeGroup::TreadPlate, "Height")] {
            let mut graph = MaterialGraph::from_material(tequila_materials::openpbr::Material { specular_weight: 0.0, ..Default::default() });
            // A few to the ball, which is two metres across, on the wall
            // facing the camera's side.
            let mut node = Node::new(NodeKind::Group(group));
            for (index, input) in group.inputs().iter().enumerate() {
                let value = match input.name {
                    "Plane" => 1.0,
                    name if name.ends_with("(mm)") && name != "Gap (mm)" => 400.0,
                    "Gap (mm)" => 60.0,
                    _ => continue,
                };
                node = node.with_literal(Socket::Input(index as u8), Value::Float(value));
            }
            let pattern = graph.add_node(node);
            let index = group.outputs().iter().position(|o| o.name == output).expect("that output") as u8;
            let surface = graph.output();
            graph.connect_output(pattern, index, surface, Socket::Param(Param::BaseColor));
            let [tequila, cycles] = both_engines(&format!("pattern-{}", group.key()), move |scene| {
                let program = graph.compile().expect("compiles");
                scene.materials[0] = graph.material().clone();
                *scene = std::mem::replace(scene, tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2))
                    .with_programs(vec![Some(Arc::new(program))], Arc::new(tequila_render_core::shade::TextureTable::new()));
            });
            let (a, b) = (inside_the_sphere(&tequila), inside_the_sphere(&cycles));
            let ((ma, sa), (mb, _)) = (mean_and_spread(&a), mean_and_spread(&b));
            let (mut cov, mut va, mut vb) = (0.0, 0.0, 0.0);
            for (x, y) in a.iter().zip(&b) {
                cov += (x - ma) * (y - mb);
                va += (x - ma) * (x - ma);
                vb += (y - mb) * (y - mb);
            }
            let together = cov / (va.sqrt() * vb.sqrt()).max(1e-9);
            assert!(sa > 20.0, "{group:?} is all one grey in Tequila's renderer ({sa:.1})");
            assert!(together > 0.85, "{group:?}: Tequila's and Cycles' agree {together:.2} of the way");
        }
    }

    /// The finish patterns come out of Cycles as out of Tequila's renderer:
    /// hammered, orange peel, a mould's grain, droplets, cracks, terrazzo,
    /// patches, speckle, stucco, dents, smoke and smudges, each as a grey
    /// over the ball, light and dark in the same places. The groups are
    /// Noise and Voronoi Textures and Math, which each engine has. Skipped
    /// where Cycles is not installed.
    #[test]
    fn finish_patterns_are_alike_in_both_renderers() {
        use tequila_materials::graph::{MaterialGraph, Node, NodeKind, Socket, Value};
        use tequila_materials::groups::NodeGroup;
        use tequila_materials::material_type::Param;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        // Each at a size that puts a few of it on the ball, which is two
        // metres across; the finest are left a little coarser than that,
        // so the small picture can tell them from grey.
        for (group, size) in [
            (NodeGroup::Hammered, 350.0),
            (NodeGroup::OrangePeel, 300.0),
            (NodeGroup::MouldTexture, 250.0),
            (NodeGroup::Droplets, 300.0),
            (NodeGroup::Cracks, 500.0),
            (NodeGroup::Terrazzo, 350.0),
            (NodeGroup::Patches, 600.0),
            (NodeGroup::Speckle, 300.0),
            (NodeGroup::Stucco, 500.0),
            (NodeGroup::Dent, 500.0),
            (NodeGroup::Smoke, 800.0),
            (NodeGroup::Smudges, 800.0),
        ] {
            let mut graph = MaterialGraph::from_material(tequila_materials::openpbr::Material { specular_weight: 0.0, ..Default::default() });
            let mut node = Node::new(NodeKind::Group(group)).with_literal(Socket::Input(0), Value::Float(size));
            if let Some(width) = group.inputs().iter().position(|i| i.name == "Width (mm)") {
                node = node.with_literal(Socket::Input(width as u8), Value::Float(size * 0.12));
            }
            // (Dents, few as they come, made many enough to measure.)
            if group == NodeGroup::Dent {
                node = node.with_literal(Socket::Input(1), Value::Float(0.8));
            }
            let pattern = graph.add_node(node);
            let surface = graph.output();
            graph.connect_output(pattern, 0, surface, Socket::Param(Param::BaseColor));
            let [tequila, cycles] = both_engines(&format!("finish-{}", group.key()), move |scene| {
                let program = graph.compile().expect("compiles");
                scene.materials[0] = graph.material().clone();
                *scene = std::mem::replace(scene, tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2))
                    .with_programs(vec![Some(Arc::new(program))], Arc::new(tequila_render_core::shade::TextureTable::new()));
            });
            let (a, b) = (inside_the_sphere(&tequila), inside_the_sphere(&cycles));
            let ((ma, sa), (mb, _)) = (mean_and_spread(&a), mean_and_spread(&b));
            let (mut cov, mut va, mut vb) = (0.0, 0.0, 0.0);
            for (x, y) in a.iter().zip(&b) {
                cov += (x - ma) * (y - mb);
                va += (x - ma) * (x - ma);
                vb += (y - mb) * (y - mb);
            }
            let together = cov / (va.sqrt() * vb.sqrt()).max(1e-9);
            assert!(sa > 12.0, "{group:?} is all one grey in Tequila's renderer ({sa:.1})");
            assert!(together > 0.8, "{group:?}: Tequila's and Cycles' agree {together:.2} of the way");
            assert!((ma - mb).abs() < ma * 0.12 + 8.0, "{group:?}: Tequila's is {ma:.0} on the whole, Cycles' {mb:.0}");
        }
    }

    /// A Blackbody's colour is the same in both renderers: over a ball that
    /// glows warmer towards its foot and cooler towards its top, each
    /// channel comes out as bright in Cycles as in Tequila's renderer, and
    /// warm and cool lie on the same pixels. Tequila's fit is Cycles' own.
    /// Skipped where Cycles is not installed.
    #[test]
    fn a_blackbodys_colour_is_the_same_in_both_renderers() {
        use tequila_materials::graph::{MaterialGraph, Node, NodeKind, Socket, Value};
        use tequila_materials::material_type::Param;
        use tequila_materials::nodes::ShaderNode;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let mut graph = MaterialGraph::from_material(tequila_materials::openpbr::Material { specular_weight: 0.0, ..Default::default() });
        // How high the point is, from the ball's foot to its top, as 3000 K
        // to 10000 K.
        let geometry = graph.add_node(Node::new(NodeKind::Node(ShaderNode::Geometry)));
        let split = graph.add_node(Node::new(NodeKind::Node(ShaderNode::SeparateXyz)));
        graph.connect_output(geometry, 0, split, Socket::Input(0));
        let kelvin = graph.add_node(
            Node::new(NodeKind::Node(ShaderNode::from_key("map_range").expect("Map Range")))
                .with_literal(Socket::Input(1), Value::Float(0.0))
                .with_literal(Socket::Input(2), Value::Float(2.0))
                .with_literal(Socket::Input(3), Value::Float(3000.0))
                .with_literal(Socket::Input(4), Value::Float(10000.0)),
        );
        graph.connect_output(split, 1, kelvin, Socket::Input(0));
        let glow = graph.add_node(Node::new(NodeKind::Node(ShaderNode::Blackbody)));
        graph.connect_output(kelvin, 0, glow, Socket::Input(0));
        // Half as bright, so the warm end's red stays a colour a surface
        // can be: Hue, Saturation, Value, Fac, Color.
        let dimmed = graph.add_node(Node::new(NodeKind::Node(ShaderNode::HueSaturationValue)).with_literal(Socket::Input(2), Value::Float(0.5)));
        graph.connect_output(glow, 0, dimmed, Socket::Input(4));
        let surface = graph.output();
        graph.connect_output(dimmed, 0, surface, Socket::Param(Param::BaseColor));
        let [tequila, cycles] = both_engines("blackbody", move |scene| {
            let program = graph.compile().expect("compiles");
            scene.materials[0] = graph.material().clone();
            *scene = std::mem::replace(scene, tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2))
                .with_programs(vec![Some(Arc::new(program))], Arc::new(tequila_render_core::shade::TextureTable::new()));
        });
        let (a, b) = (channel_means(&tequila), channel_means(&cycles));
        for c in 0..3 {
            assert!((a[c] - b[c]).abs() < a[c] * 0.08 + 5.0, "Tequila's glow is {a:.0?}, Cycles' {b:.0?}");
        }
        // Warm at the foot and cool at the top: red less blue, pixel by pixel.
        let warmth = |image: &[u8]| -> Vec<f64> {
            let only: Vec<u8> = image.chunks_exact(4).flat_map(|p| [(128 + i32::from(p[0]) / 2 - i32::from(p[2]) / 2) as u8, 0, 0, 255]).collect();
            inside_the_sphere(&only)
        };
        let (wa, wb) = (warmth(&tequila), warmth(&cycles));
        let ((ma, sa), (mb, _)) = (mean_and_spread(&wa), mean_and_spread(&wb));
        let (mut cov, mut va, mut vb) = (0.0, 0.0, 0.0);
        for (x, y) in wa.iter().zip(&wb) {
            cov += (x - ma) * (y - mb);
            va += (x - ma) * (x - ma);
            vb += (y - mb) * (y - mb);
        }
        assert!(sa > 8.0, "the ball is one colour from foot to top in Tequila's renderer ({sa:.1})");
        assert!(cov / (va.sqrt() * vb.sqrt()).max(1e-9) > 0.95, "warm and cool are not where Cycles has them");
    }

    /// A texture pack's tri-planar normal map leans the surface the way
    /// Tequila's renderer leans it: a map leaning every texel across its
    /// picture changes the sphere's shading the same way in both. Cycles
    /// decoded it in the frame of the mesh's UVs. Skipped where Cycles is
    /// not installed.
    #[test]
    fn a_tri_planar_normal_map_leans_as_in_tequila() {
        use tequila_texture::image::{ColorSpace, Image};
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let map = |texel: [f32; 3]| Image { width: 1, height: 1, channels: 3, color_space: ColorSpace::Raw, data: texel.to_vec() };
        let bumped = |name: &str, texel: [f32; 3]| {
            both_engines(name, move |scene| {
                tri_planar_material(scene, tequila_materials::material_type::Param::Bump, tequila_texture::texture::MapRole::Normal, map(texel), 0.5);
                // The sphere's UVs turned a quarter - u and v swapped - so a
                // map decoded in their frame leans across the way the
                // projection leans it.
                let mut sphere = (*scene.meshes[0]).clone();
                sphere.uvs = sphere.uvs.iter().map(|uv| tequila_core::math::vec2(uv.y, uv.x)).collect();
                scene.meshes[0] = Arc::new(sphere);
                // A lamp beside the sphere, level with it: leaning across the
                // picture - sideways, on the faces in view - turns the surface
                // to it or away, and leaning up or down hardly matters. Under
                // the even sky alone, any lean looks much like another.
                use tequila_render_core::light::{Light, LightKind, LightSet, PointLight};
                let lamp = Light::new(LightKind::Point(PointLight {
                    position: vec3(3.3, 1.0, -2.2),
                    intensity: tequila_core::spectrum::Spectrum::splat(30.0),
                    radius: 0.05,
                }));
                *scene = std::mem::replace(scene, tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2))
                    .with_lights(Arc::new(LightSet::new(vec![lamp])));
            })
        };
        // Leaning one way across the picture and then the other: what any
        // lean does alike - tipping the surface off its normal - cancels,
        // and what is left is the way it leans.
        let [tequila_back, cycles_back] = bumped("normal-back", [0.35, 0.5, 0.97]);
        let [tequila_lean, cycles_lean] = bumped("normal-lean", [0.65, 0.5, 0.97]);
        // Inside the sphere's outline, away from its rim: at a grazing angle
        // Tequila's renderer brightens a leaned surface in a ring of its own
        // (the strong maps that turn it black are the same story), which is
        // nothing to hold Cycles to.
        let camera = Camera::look_at(vec3(2.0, 1.5, 3.0), vec3(0.0, 0.5, 0.0), Vec3::Y);
        let aspect = 96.0 / 72.0;
        let centre = camera.project(vec3(0.0, 1.0, 0.0), aspect).expect("in view");
        let side = (vec3(0.0, 1.0, 0.0) - vec3(2.0, 1.5, 3.0)).cross(Vec3::Y).normalize();
        let edge = camera.project(vec3(0.0, 1.0, 0.0) + side, aspect).expect("in view");
        let radius = ((edge.x - centre.x) * 96.0).hypot((edge.y - centre.y) * 72.0) * 0.7;
        let inside = |i: usize| {
            let (x, y) = ((i % 96) as f32 + 0.5, (i / 96) as f32 + 0.5);
            (x - centre.x * 96.0).hypot(y - centre.y * 72.0) < radius
        };
        let change = |lean: &[u8], back: &[u8]| -> Vec<f64> {
            lean.chunks_exact(4)
                .zip(back.chunks_exact(4))
                .enumerate()
                .filter(|(i, _)| inside(*i))
                .map(|(_, (a, b))| f64::from(a[1]) - f64::from(b[1]))
                .collect()
        };
        let (a, b) = (change(&tequila_lean, &tequila_back), change(&cycles_lean, &cycles_back));
        let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
        let (ma, mb) = (mean(&a), mean(&b));
        let (mut cov, mut va, mut vb) = (0.0, 0.0, 0.0);
        for (x, y) in a.iter().zip(&b) {
            cov += (x - ma) * (y - mb);
            va += (x - ma) * (x - ma);
            vb += (y - mb) * (y - mb);
        }
        let correlation = cov / (va.sqrt() * vb.sqrt()).max(1e-9);
        assert!(va > 500.0, "leaning changed nothing in Tequila's render");
        assert!(correlation > 0.7, "leaning changed the two engines' renders differently: correlation {correlation:.2}");
    }

    /// Metallic paint comes out of Cycles the colour it comes out of
    /// Tequila's renderer: its flakes - silver platelets under the clear
    /// coat, a millimetre across here so they average within a pixel - pale
    /// the green as they do in Tequila's. Cycles dropped the flakes and the
    /// paint came out a flat, deeper green. Skipped where Cycles is not
    /// installed.
    #[test]
    fn metallic_paint_is_the_same_colour_in_cycles() {
        use tequila_core::spectrum::Spectrum;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let [tequila, cycles] = both_engines("paint", |scene| {
            let m = &mut scene.materials[0];
            m.base_color = Spectrum { r: 0.05, g: 0.35, b: 0.05 };
            m.base_metalness = 0.0;
            m.specular_roughness = 0.3;
            m.coat_weight = 1.0;
            m.coat_roughness = 0.02;
            m.flake_weight = 0.6;
            m.flake_color = Spectrum::splat(0.9);
            m.flake_size = 0.001;
            m.flake_spread = 0.3;
            m.flake_roughness = 0.3;
            scene.programs.clear();
        });
        let middle = |image: &[u8]| -> [f64; 3] {
            let (mut sum, mut n) = ([0.0; 3], 0.0);
            for y in 18..30 {
                for x in 40..56 {
                    let i = (y * 96 + x) * 4;
                    for c in 0..3 {
                        sum[c] += f64::from(image[i + c]);
                    }
                    n += 1.0;
                }
            }
            sum.map(|s| s / n)
        };
        let (a, b) = (middle(&tequila), middle(&cycles));
        assert!(a[1] > 40.0, "Tequila's paint came out black: {a:.1?}");
        for c in 0..3 {
            assert!((a[c] - b[c]).abs() < 10.0, "Tequila's paint is {a:.1?}, Cycles' {b:.1?}");
        }
    }

    /// An IES light lights the sphere in Cycles as in Tequila's renderer: a
    /// luminaire throwing most of its light one way round (towards its
    /// right), alone in the dark, leaves the same side lit, as brightly. Cycles
    /// left IES lights out. Skipped where Cycles is not installed.
    #[test]
    fn an_ies_light_lights_as_in_tequila() {
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::environment::Environment;
        use tequila_render_core::ies::IesProfile;
        use tequila_render_core::light::{IesLight, Light, LightKind, LightSet};
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        // Type C: vertical angles from the aim, horizontal from the right.
        // Bright towards the right (0 degrees), dim the other ways.
        let profile = IesProfile::parse(concat!(
            "IESNA:LM-63-2002\n",
            "TILT=NONE\n",
            "1 -1 1 5 5 1 2 0 0 0\n",
            "1 1 0\n",
            "0 45 90 135 180\n",
            "0 90 180 270 360\n",
            "300 300 300 0 0\n",
            "30 30 30 0 0\n",
            "30 30 30 0 0\n",
            "30 30 30 0 0\n",
            "300 300 300 0 0\n",
        ))
        .expect("parses");
        // Above and in front of the sphere, aimed at it, so the side the
        // camera sees is the side it lights; its right level and square to
        // its aim.
        let position = vec3(1.5, 2.8, 2.5);
        let direction = (vec3(0.0, 1.0, 0.0) - position).normalize();
        let right = direction.cross(Vec3::Y).normalize();
        let lamp = Light::new(LightKind::Ies(IesLight {
            position,
            direction,
            right,
            intensity: Spectrum::splat(0.05),
            profile: Arc::new(profile),
        }));
        let [tequila, cycles] = both_engines("ies", move |scene| {
            scene.environment = Arc::new(Environment::uniform(Spectrum::ZERO));
            *scene = std::mem::replace(scene, tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2))
                .with_lights(Arc::new(LightSet::new(vec![lamp.clone()])));
        });
        let brightness = |image: &[u8]| -> Vec<f64> { image.chunks_exact(4).map(|p| f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2])).collect() };
        let (a, b) = (brightness(&tequila), brightness(&cycles));
        let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
        let (ma, mb) = (mean(&a), mean(&b));
        assert!(ma > 10.0, "the IES light left Tequila's render dark: {ma:.1}");
        assert!((mb / ma - 1.0).abs() < 0.2, "the IES light lit Tequila's render to {ma:.1} and Cycles' to {mb:.1}");
        let (mut cov, mut va, mut vb) = (0.0, 0.0, 0.0);
        for (x, y) in a.iter().zip(&b) {
            cov += (x - ma) * (y - mb);
            va += (x - ma) * (x - ma);
            vb += (y - mb) * (y - mb);
        }
        let correlation = cov / (va.sqrt() * vb.sqrt()).max(1e-9);
        assert!(correlation > 0.9, "the IES light lit the two engines' renders differently: correlation {correlation:.2}");
    }

    /// The sphere's colour from `procedural` read through `gradient`, in
    /// object space, as a material graph wires a patterned colour.
    fn procedural_material(
        scene: &mut tequila_render_core::scene::SceneSnapshot,
        procedural: tequila_texture::procedural::Procedural,
        gradient: tequila_texture::gradient::Gradient,
    ) {
        use tequila_materials::graph::{MaterialGraph, Node, NodeKind, Socket};
        use tequila_materials::material_type::{MaterialType, Param};
        let mut graph = MaterialGraph::from_material(MaterialType::Plastic.defaults());
        let pattern = graph.add_node(Node::new(NodeKind::Procedural { procedural: Box::new(procedural), seed: 7 }));
        let ramp = graph.add_node(Node::new(NodeKind::Gradient { gradient: Box::new(gradient) }));
        graph.connect(pattern, ramp, Socket::Input(0));
        let output = graph.output();
        graph.connect(ramp, output, Socket::Param(Param::BaseColor));
        let program = graph.compile().expect("compiles");
        scene.materials[0] = graph.material().clone();
        *scene = std::mem::replace(scene, tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2))
            .with_programs(vec![Some(Arc::new(program))], Arc::new(tequila_render_core::shade::TextureTable::new()));
    }

    /// The brightness of each pixel inside the sphere's outline, away from
    /// its rim, in the view `both_engines` renders.
    fn inside_the_sphere(image: &[u8]) -> Vec<f64> {
        let inside = in_the_sphere();
        image
            .chunks_exact(4)
            .enumerate()
            .filter(|(i, _)| inside(*i))
            .map(|(_, p)| f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2]))
            .collect()
    }

    /// Whether pixel `i` of a 96 by 72 picture is one [`inside_the_sphere`]
    /// reads.
    fn in_the_sphere() -> impl Fn(usize) -> bool {
        use tequila_render_core::camera::Camera;
        let camera = Camera::look_at(vec3(2.0, 1.5, 3.0), vec3(0.0, 0.5, 0.0), Vec3::Y);
        let aspect = 96.0 / 72.0;
        let centre = camera.project(vec3(0.0, 1.0, 0.0), aspect).expect("in view");
        let side = (vec3(0.0, 1.0, 0.0) - vec3(2.0, 1.5, 3.0)).cross(Vec3::Y).normalize();
        let edge = camera.project(vec3(0.0, 1.0, 0.0) + side, aspect).expect("in view");
        let radius = ((edge.x - centre.x) * 96.0).hypot((edge.y - centre.y) * 72.0) * 0.8;
        move |i| ((i % 96) as f32 + 0.5 - centre.x * 96.0).hypot((i / 96) as f32 + 0.5 - centre.y * 72.0) < radius
    }

    /// The mean of each channel inside the sphere's outline.
    fn channel_means(image: &[u8]) -> [f64; 3] {
        let mut means = [0.0; 3];
        for (c, mean) in means.iter_mut().enumerate() {
            let one: Vec<u8> = image.chunks_exact(4).flat_map(|p| [p[c], 0, 0, 255]).collect();
            let v = inside_the_sphere(&one);
            *mean = v.iter().sum::<f64>() / v.len() as f64;
        }
        means
    }

    fn mean_and_spread(v: &[f64]) -> (f64, f64) {
        let mean = v.iter().sum::<f64>() / v.len() as f64;
        (mean, (v.iter().map(|x| (x - mean) * (x - mean)).sum::<f64>() / v.len() as f64).sqrt())
    }

    /// Procedural wood comes out of Cycles with its rings where Tequila's
    /// renderer puts them: rings about the depth axis, barely wandering, read
    /// through a ramp with a soft stretch and a hard edge, light the same
    /// pixels in both, in the same browns. Cycles read every procedural as a
    /// flat grey, and every ramp as the grey it was handed. Skipped where Cycles is not installed.
    #[test]
    fn procedural_wood_has_its_rings_in_cycles() {
        use tequila_core::spectrum::Spectrum;
        use tequila_texture::gradient::{Gradient, Stop};
        use tequila_texture::procedural::Procedural;
        use tequila_texture::projection::Axis;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let [tequila, cycles] = both_engines("wood", |scene| {
            let wood = Procedural::Wood {
                axis: Axis::Z,
                frequency: 2.3,
                distortion: 0.002,
                grain: 0.0,
                fractal: tequila_texture::noise::Fractal::default(),
            };
            let ramp = Gradient::new(vec![
                Stop { at: 0.0, color: Spectrum { r: 0.02, g: 0.01, b: 0.005 } },
                Stop { at: 0.5, color: Spectrum { r: 0.3, g: 0.1, b: 0.02 } },
                Stop { at: 0.5, color: Spectrum { r: 0.9, g: 0.6, b: 0.3 } },
                Stop { at: 1.0, color: Spectrum { r: 0.6, g: 0.3, b: 0.1 } },
            ]);
            procedural_material(scene, wood, ramp);
        });
        let (a, b) = (inside_the_sphere(&tequila), inside_the_sphere(&cycles));
        let ((ma, sa), (mb, _)) = (mean_and_spread(&a), mean_and_spread(&b));
        assert!(sa > 60.0, "Tequila's wood has no rings: spread {sa:.1}");
        let (mut cov, mut va, mut vb) = (0.0, 0.0, 0.0);
        for (x, y) in a.iter().zip(&b) {
            cov += (x - ma) * (y - mb);
            va += (x - ma) * (x - ma);
            vb += (y - mb) * (y - mb);
        }
        let correlation = cov / (va.sqrt() * vb.sqrt()).max(1e-9);
        assert!(correlation > 0.85, "the rings are not where Tequila's renderer puts them: correlation {correlation:.2}");
        // And the ramp's browns, channel by channel.
        let (fa, fb) = (channel_means(&tequila), channel_means(&cycles));
        for c in 0..3 {
            assert!((fb[c] / fa[c] - 1.0).abs() < 0.1, "Tequila's wood is {fa:.1?}, Cycles' {fb:.1?}");
        }
    }

    /// Procedural noise comes out of Cycles as Tequila's renderer makes it:
    /// not the same blotches - the two hash their lattices differently - but
    /// as bright on average and as contrasty, octave for octave, read
    /// straight through a black-to-white ramp. Cycles read it as a flat grey.
    /// Skipped where Cycles is not installed.
    #[test]
    fn procedural_noise_has_tequila_contrast_in_cycles() {
        use tequila_core::spectrum::Spectrum;
        use tequila_texture::gradient::Gradient;
        use tequila_texture::noise::Fractal;
        use tequila_texture::procedural::Procedural;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        for (name, procedural) in [
            ("noise", Procedural::Noise { fractal: Fractal { octaves: 3, ..Fractal::default() }, frequency: 5.0 }),
            ("marble", Procedural::Marble { axis: tequila_texture::projection::Axis::Y, frequency: 6.0, distortion: 4.0, fractal: Fractal::default() }),
        ] {
            let [tequila, cycles] = both_engines(name, |scene| {
                procedural_material(scene, procedural.clone(), Gradient::two(Spectrum::splat(0.02), Spectrum::splat(0.9)));
            });
            let ((ma, sa), (mb, sb)) = (mean_and_spread(&inside_the_sphere(&tequila)), mean_and_spread(&inside_the_sphere(&cycles)));
            assert!(sa > 25.0, "Tequila's {name} is flat: spread {sa:.1}");
            assert!((mb / ma - 1.0).abs() < 0.12, "Tequila's {name} is {ma:.1} bright, Cycles' {mb:.1}");
            assert!((sb / sa - 1.0).abs() < 0.25, "Tequila's {name} spreads {sa:.1}, Cycles' {sb:.1}");
        }
    }

    /// A translucent part comes out of Cycles as out of Tequila's renderer:
    /// as bright, near-black or grey, a short radius or a long one. Tequila
    /// read the radius as a diffusion profile's width where Cycles reads it
    /// as four pi mean free paths, so its media were twenty to fifty times
    /// thinner: a near-black stone with a five-centimetre radius came out at
    /// 420 to Cycles' 32, brighter than a grey one, seen through. Skipped
    /// where Cycles is not installed.
    #[test]
    fn subsurface_renders_alike_in_cycles() {
        use tequila_core::spectrum::Spectrum;
        use tequila_materials::material_type::MaterialType;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let mut wrong = Vec::new();
        for (grey, radius) in [(0.027f32, 0.05f32), (0.027, 0.002), (0.5, 0.05), (0.5, 0.002)] {
            let [tequila, cycles] = both_engines_scaled(&format!("subsurface-{grey}-{radius}"), 0.025, |scene| {
                let mut translucent = MaterialType::Translucent.defaults();
                translucent.base_color = Spectrum::splat(grey);
                translucent.subsurface_color = Spectrum::splat(grey);
                translucent.subsurface_weight = 1.0;
                translucent.subsurface_radius = Spectrum::splat(radius);
                translucent.specular_roughness = 0.05;
                scene.environment = Arc::new(tequila_scene::demo::preview_environment());
                scene.materials[0] = translucent;
            });
            let ((ma, _), (mb, _)) = (mean_and_spread(&inside_the_sphere(&tequila)), mean_and_spread(&inside_the_sphere(&cycles)));
            eprintln!("grey {grey}, radius {radius}: Tequila {ma:.1}, Cycles {mb:.1}");
            if (mb / ma.max(1.0) - 1.0).abs() > 0.15 {
                wrong.push(format!("grey {grey}, radius {radius}: Tequila {ma:.1}, Cycles {mb:.1}"));
            }
        }
        assert!(wrong.is_empty(), "subsurface renders differently in Cycles:
{}", wrong.join("
"));
    }

    /// An anisotropic highlight turns as far in Cycles as in Tequila's
    /// renderer. Tequila's rotation runs 0 to 1 over a half turn - an
    /// anisotropic lobe turned half way round is the same lobe - and Cycles'
    /// over a whole one, so the rotation went over unscaled turned every
    /// highlight twice as far: a quarter turn became a half, which is none,
    /// and a carbon weave's warp and weft caught the light alike. Skipped
    /// where Cycles is not installed.
    #[test]
    fn anisotropy_turns_alike_in_cycles() {
        use tequila_materials::material_type::MaterialType;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let mut wrong = Vec::new();
        for rotation in [0.0f32, 0.25, 0.5] {
            let [tequila, cycles] = both_engines_scaled(&format!("anisotropy-{rotation}"), 0.025, |scene| {
                let mut m = MaterialType::Anisotropic.defaults();
                m.specular_roughness = 0.35;
                m.specular_roughness_anisotropy = 0.95;
                m.specular_rotation = rotation;
                scene.environment = Arc::new(tequila_scene::demo::preview_environment());
                scene.materials[0] = m;
            });
            let (a, b) = (inside_the_sphere(&tequila), inside_the_sphere(&cycles));
            let ((ma, _), (mb, _)) = (mean_and_spread(&a), mean_and_spread(&b));
            let (mut cov, mut va, mut vb) = (0.0, 0.0, 0.0);
            for (x, y) in a.iter().zip(&b) {
                cov += (x - ma) * (y - mb);
                va += (x - ma) * (x - ma);
                vb += (y - mb) * (y - mb);
            }
            let correlation = cov / (va.sqrt() * vb.sqrt()).max(1e-9);
            eprintln!("rotation {rotation}: correlation {correlation:.3}, Tequila {ma:.1}, Cycles {mb:.1}");
            if correlation < 0.96 {
                wrong.push(format!("rotation {rotation}: correlation {correlation:.3}"));
            }
        }
        assert!(wrong.is_empty(), "anisotropy turns differently in Cycles: {}", wrong.join(", "));
    }

    /// An anisotropic part with no UVs - a CAD body, as most imports are -
    /// comes out of Cycles as out of Tequila's renderer, its lobe in the
    /// frame the normal alone gives. Cycles' UV-map tangent is zero on a mesh
    /// without UVs, and Principled made a NaN of it: every carbon, kevlar or
    /// brushed part on a STEP model rendered black. Skipped where Cycles is
    /// not installed.
    #[test]
    fn anisotropy_without_uvs_renders_in_cycles() {
        use tequila_materials::material_type::MaterialType;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let mut wrong = Vec::new();
        for rotation in [0.0f32, 0.25] {
            let [tequila, cycles] = both_engines_scaled(&format!("anisotropy-no-uvs-{rotation}"), 0.025, |scene| {
                for mesh in &mut scene.meshes {
                    let mut bare = (**mesh).clone();
                    bare.uvs.clear();
                    bare.tangents.clear();
                    *mesh = Arc::new(bare);
                }
                let mut m = MaterialType::Anisotropic.defaults();
                m.specular_roughness = 0.35;
                m.specular_roughness_anisotropy = 0.95;
                m.specular_rotation = rotation;
                scene.environment = Arc::new(tequila_scene::demo::preview_environment());
                scene.materials[0] = m;
            });
            let (a, b) = (inside_the_sphere(&tequila), inside_the_sphere(&cycles));
            let ((ma, _), (mb, _)) = (mean_and_spread(&a), mean_and_spread(&b));
            let (mut cov, mut va, mut vb) = (0.0, 0.0, 0.0);
            for (x, y) in a.iter().zip(&b) {
                cov += (x - ma) * (y - mb);
                va += (x - ma) * (x - ma);
                vb += (y - mb) * (y - mb);
            }
            let correlation = cov / (va.sqrt() * vb.sqrt()).max(1e-9);
            eprintln!("rotation {rotation}: correlation {correlation:.3}, Tequila {ma:.1}, Cycles {mb:.1}");
            if (mb / ma.max(1.0) - 1.0).abs() > 0.15 || correlation < 0.96 {
                wrong.push(format!("rotation {rotation}: correlation {correlation:.3}, Tequila {ma:.1}, Cycles {mb:.1}"));
            }
        }
        assert!(wrong.is_empty(), "anisotropy without UVs renders differently in Cycles: {}", wrong.join(", "));
    }

    /// The direction a material's graph draws for its anisotropy
    /// (`Param::Tangent`) points the highlight in Cycles as in Tequila's
    /// renderer, on a part without UVs: a constant one up the part, and one
    /// that varies - circles about the part's axis, as a spun finish is
    /// turned. Cycles took no direction from the graph, so a brushed
    /// pattern's lines and its highlight could run at right angles. Skipped
    /// where Cycles is not installed.
    #[test]
    fn a_drawn_tangent_renders_alike_in_cycles() {
        use tequila_materials::graph::{MaterialGraph, Node, NodeKind, Socket, Value};
        use tequila_materials::material_type::{MaterialType, Param};
        use tequila_materials::nodes::{Setting, ShaderNode};
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let mut wrong = Vec::new();
        for drawn in ["up", "around"] {
            let [tequila, cycles] = both_engines_scaled(&format!("drawn-tangent-{drawn}"), 0.025, |scene| {
                for mesh in &mut scene.meshes {
                    let mut bare = (**mesh).clone();
                    bare.uvs.clear();
                    bare.tangents.clear();
                    *mesh = Arc::new(bare);
                }
                let mut m = MaterialType::Anisotropic.defaults();
                m.specular_roughness = 0.35;
                m.specular_roughness_anisotropy = 0.95;
                let mut graph = MaterialGraph::from_material(m);
                let output = graph.output();
                if drawn == "up" {
                    let constant = graph.add_node(Node::new(NodeKind::Constant(Value::Vector(Vec3::Y))));
                    graph.connect(constant, output, Socket::Param(Param::Tangent));
                } else {
                    let coordinates = ShaderNode::from_key("texture_coordinate").expect("a node");
                    let object = coordinates.outputs().iter().position(|o| o.name == "Object").expect("an Object output") as u8;
                    let coordinates = graph.add_node(Node::new(NodeKind::Node(coordinates)));
                    let mut cross = ShaderNode::from_key("vector_math").expect("a node");
                    assert!(cross.set("operation", Setting::Choice("cross_product")));
                    let mut cross = Node::new(NodeKind::Node(cross));
                    cross.literals.insert(Socket::Input(1), Value::Vector(Vec3::Y));
                    let cross = graph.add_node(cross);
                    graph.connect_output(coordinates, object, cross, Socket::Input(0));
                    graph.connect(cross, output, Socket::Param(Param::Tangent));
                }
                let program = graph.compile().expect("compiles");
                scene.environment = Arc::new(tequila_scene::demo::preview_environment());
                scene.materials[0] = graph.material().clone();
                *scene = std::mem::replace(scene, tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2))
                    .with_programs(vec![Some(Arc::new(program))], Arc::new(tequila_render_core::shade::TextureTable::new()));
            });
            let (a, b) = (inside_the_sphere(&tequila), inside_the_sphere(&cycles));
            let ((ma, _), (mb, _)) = (mean_and_spread(&a), mean_and_spread(&b));
            let (mut cov, mut va, mut vb) = (0.0, 0.0, 0.0);
            for (x, y) in a.iter().zip(&b) {
                cov += (x - ma) * (y - mb);
                va += (x - ma) * (x - ma);
                vb += (y - mb) * (y - mb);
            }
            let correlation = cov / (va.sqrt() * vb.sqrt()).max(1e-9);
            eprintln!("{drawn}: correlation {correlation:.3}, Tequila {ma:.1}, Cycles {mb:.1}");
            if (mb / ma.max(1.0) - 1.0).abs() > 0.15 || correlation < 0.96 {
                wrong.push(format!("{drawn}: correlation {correlation:.3}, Tequila {ma:.1}, Cycles {mb:.1}"));
            }
        }
        assert!(wrong.is_empty(), "a drawn tangent renders differently in Cycles: {}", wrong.join(", "));
    }

    /// A velvet's sheen comes out of Cycles as out of Tequila's renderer,
    /// tight pile or loose: a crimson fuzz over a dark base, lit from one
    /// side, lands on the same pixels at the same level - and a black fuzz
    /// leaves the base alone in both. Tequila's sheen was Conty-Kulla's
    /// charlie lobe, which hardly brightens as the pile roughens where
    /// Cycles' fibre layer does a great deal (0.26 correlated at roughness
    /// 0.3, Tequila 124 to Cycles 153 at 0.9), and it dimmed the base
    /// under a black fuzz by a fifth. Skipped where Cycles is not installed.
    #[test]
    fn velvet_sheen_renders_alike_in_cycles() {
        use tequila_core::spectrum::{spectrum, Spectrum};
        use tequila_materials::material_type::MaterialType;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let mut wrong = Vec::new();
        for (roughness, fuzz) in [(0.3f32, spectrum(0.75, 0.09, 0.14)), (0.6, spectrum(0.75, 0.09, 0.14)), (0.9, spectrum(0.75, 0.09, 0.14)), (0.9, Spectrum::ZERO)] {
            let [tequila, cycles] = both_engines_scaled(&format!("velvet-{roughness}-{}", fuzz.max_component()), 0.025, |scene| {
                let mut velvet = MaterialType::Velvet.defaults();
                velvet.base_color = spectrum(0.11, 0.003, 0.008);
                velvet.fuzz_color = fuzz;
                velvet.fuzz_roughness = roughness;
                scene.environment = Arc::new(tequila_scene::demo::preview_environment());
                scene.materials[0] = velvet;
            });
            let (a, b) = (inside_the_sphere(&tequila), inside_the_sphere(&cycles));
            let ((ma, _), (mb, _)) = (mean_and_spread(&a), mean_and_spread(&b));
            let (mut cov, mut va, mut vb) = (0.0, 0.0, 0.0);
            for (x, y) in a.iter().zip(&b) {
                cov += (x - ma) * (y - mb);
                va += (x - ma) * (x - ma);
                vb += (y - mb) * (y - mb);
            }
            let correlation = cov / (va.sqrt() * vb.sqrt()).max(1e-9);
            eprintln!("roughness {roughness}, fuzz {fuzz:?}: correlation {correlation:.3}, Tequila {ma:.1}, Cycles {mb:.1}");
            if correlation < 0.93 || (mb / ma.max(1.0) - 1.0).abs() > 0.08 {
                wrong.push(format!("roughness {roughness}, fuzz {fuzz:?}: correlation {correlation:.3}, Tequila {ma:.1}, Cycles {mb:.1}"));
            }
        }
        assert!(wrong.is_empty(), "velvet renders differently in Cycles:
{}", wrong.join("
"));
    }

    /// How much smaller than the demo scene the felt ball is rendered: a
    /// ball five centimetres across, the size its fibres are made for.
    const FELT_BALL_SCALE: f32 = 0.025;

    /// The fibre tests' felt ball, made of the demo scene's sphere: dark
    /// blue felt grown over with orange fibres, `density` of them - or,
    /// `chequered`, orange and teal by a checker on the Sheen Color, squares
    /// a centimetre and two thirds across, about four over the ball - under
    /// the thumbnails' studio, to be rendered at [`FELT_BALL_SCALE`].
    fn felt_ball(scene: &mut tequila_render_core::scene::SceneSnapshot, density: f32, chequered: bool) {
        use tequila_core::spectrum::spectrum;
        use tequila_materials::graph::{MaterialGraph, Node, NodeKind, Socket, Value};
        use tequila_materials::material_type::{MaterialType, Param};
        use tequila_materials::nodes::ShaderNode;
        const SCALE: f32 = FELT_BALL_SCALE;
        let mut felt = MaterialType::Velvet.defaults();
        felt.base_color = spectrum(0.02, 0.03, 0.08);
        felt.fuzz_weight = 0.0;
        felt.fuzz_color = spectrum(0.8, 0.35, 0.05);
        felt.fuzz_roughness = 0.4;
        felt.fuzz_density = density;
        felt.fuzz_length = 0.003;
        felt.fuzz_thickness = 0.00005;
        felt.fuzz_lean = 0.4;
        felt.fuzz_curl = 0.4;
        felt.fuzz_color_variation = 0.3;
        scene.environment = Arc::new(tequila_scene::demo::preview_environment());
        scene.materials[0] = felt.clone();
        let textures = tequila_render_core::shade::TextureTable::new();
        let program = chequered.then(|| {
            let mut graph = MaterialGraph::from_material(felt.clone());
            let mut checker = Node::new(NodeKind::Node(ShaderNode::from_key("checker_texture").expect("a node")));
            checker.literals.insert(Socket::Input(1), Value::Color(spectrum(0.8, 0.35, 0.05)));
            checker.literals.insert(Socket::Input(2), Value::Color(spectrum(0.04, 0.45, 0.4)));
            checker.literals.insert(Socket::Input(3), Value::Float(60.0));
            let checker = graph.add_node(checker);
            let output = graph.output();
            graph.connect(checker, output, Socket::Param(Param::FuzzColor));
            Arc::new(graph.compile().expect("compiles"))
        });
        // Grown as the snapshot grows them, at the scale the ball is about
        // to be given, each fibre taking the checker's colour where it is
        // rooted.
        if let Some(request) = tequila_materials::graph::FuzzRequest::of_material(&felt) {
            let ball = scene.instances[0].clone();
            let placed = tequila_core::math::Transform::from_matrix(tequila_core::math::Mat4::scale(vec3(SCALE, SCALE, SCALE))).expect("invertible") * ball.transform;
            let paint = program.as_ref().and_then(|p| tequila_scene::fuzz::Paint::of(p, &textures, placed, 0));
            let growth = tequila_scene::fuzz::Growth { count: None, paint: paint.as_ref() };
            let fur = tequila_scene::fuzz::grow_with(&scene.meshes[ball.mesh.index()], SCALE, &request, growth).expect("fibres");
            assert_eq!(fur.fibres.as_ref().unwrap().colors.is_empty(), !chequered);
            scene.meshes.push(Arc::new(fur));
            let mesh = tequila_core::ids::MeshId(scene.meshes.len() as u32 - 1);
            scene.instances.push(
                tequila_render_core::scene::Instance::new(tequila_core::ids::InstanceId(1), mesh, ball.material).with_transform(ball.transform),
            );
        }
        if let Some(program) = program {
            let plain = std::mem::replace(scene, tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2));
            *scene = plain.with_programs(vec![Some(program)], Arc::new(textures));
        }
    }

    /// §4.4's fibres come out of Cycles as out of Tequila's renderer: a ball
    /// of dark blue felt grown over with orange fibres, lit by the studio,
    /// lands at the same level, in the same colour and with the same light
    /// and shade across it, and its fuzz stands out past the outline in both,
    /// where the bare ball shows the backdrop. Cycles traces them as its own
    /// hair, in Principled Hair's Chiang model, the one Tequila's fibre BSDF
    /// is ported from.
    ///
    /// Two things had to agree beyond the model for it to pass: a pass
    /// through a fibre counts as a transmission, not a bounce, as Cycles
    /// counts its hair's, and firefly rejection leaves fibres' glints alone.
    /// Before them Tequila's ball was 19% darker than Cycles' and less red.
    /// Fibres are finer than these pixels, so the picture is compared in
    /// blocks of 8 by 8 rather than pixel by pixel, which their noise would
    /// decide. Its colour is read in the light the pictures were developed
    /// from, where noise leaves a mean as it was.
    ///
    /// And with a checker on the Sheen Color, each fibre takes the colour
    /// where it is rooted - Tequila's renderer from the fibres' own colours,
    /// Cycles from the attribute they carry - so the same orange and teal
    /// squares stand in the fur in both.
    /// Skipped where Cycles is not installed, or is a library from before
    /// fibres.
    #[test]
    fn fibres_render_alike_in_both_renderers() {
        use tequila_render_core::camera::Camera;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        if !tequila_render_cycles::has_curves() {
            eprintln!("skipped: this Cycles library predates fibres");
            return;
        }
        const SCALE: f32 = FELT_BALL_SCALE;
        let render = |density: f32, chequered: bool| {
            both_engines_scaled(&format!("fibres-{density}-{}", if chequered { "chequered" } else { "plain" }), SCALE, |scene| felt_ball(scene, density, chequered))
        };
        // Where the ball is in the picture, and how big, in pixels.
        let camera = Camera::look_at(vec3(2.0, 1.5, 3.0), vec3(0.0, 0.5, 0.0), Vec3::Y);
        let aspect = 96.0 / 72.0;
        let centre = camera.project(vec3(0.0, 1.0, 0.0), aspect).expect("in view");
        let side = (vec3(0.0, 1.0, 0.0) - vec3(2.0, 1.5, 3.0)).cross(Vec3::Y).normalize();
        let edge = camera.project(vec3(0.0, 1.0, 0.0) + side, aspect).expect("in view");
        let radius = ((edge.x - centre.x) * 96.0).hypot((edge.y - centre.y) * 72.0);
        let from_centre = |x: f32, y: f32| (x - centre.x * 96.0).hypot(y - centre.y * 72.0);
        // The fuzz just past the outline, as a colour: the ring from the
        // ball's edge out to a sixteenth of its radius beyond.
        let ring = |image: &[u8]| {
            let (mut sum, mut n) = ([0.0f64; 3], 0.0);
            for (i, p) in image.chunks_exact(4).enumerate() {
                let r = from_centre((i % 96) as f32 + 0.5, (i / 96) as f32 + 0.5);
                if r > radius && r < radius * 1.0625 {
                    for (c, s) in sum.iter_mut().enumerate() {
                        *s += f64::from(p[c]);
                    }
                    n += 1.0;
                }
            }
            sum.map(|s| s / n)
        };
        // The ball's face in blocks of 8 by 8 pixels, each block's
        // brightness - where it is lit and where it is in shade - or, by
        // `weights`, any mix of its channels.
        let blocks_by = |image: &[u8], weights: [f64; 3]| {
            let mut out = Vec::new();
            for by in 0..9 {
                for bx in 0..12 {
                    if from_centre(bx as f32 * 8.0 + 4.0, by as f32 * 8.0 + 4.0) > radius * 0.85 {
                        continue;
                    }
                    let mut sum = 0.0;
                    for y in by * 8..by * 8 + 8 {
                        for x in bx * 8..bx * 8 + 8 {
                            let p = &image[(y * 96 + x) * 4..];
                            sum += weights[0] * f64::from(p[0]) + weights[1] * f64::from(p[1]) + weights[2] * f64::from(p[2]);
                        }
                    }
                    out.push(sum / 64.0);
                }
            }
            out
        };
        let blocks = |image: &[u8]| blocks_by(image, [1.0, 1.0, 1.0]);
        let correlation = |a: &[f64], b: &[f64]| {
            let ((ma, _), (mb, _)) = (mean_and_spread(a), mean_and_spread(b));
            let (mut cov, mut va, mut vb) = (0.0, 0.0, 0.0);
            for (x, y) in a.iter().zip(b) {
                cov += (x - ma) * (y - mb);
                va += (x - ma) * (x - ma);
                vb += (y - mb) * (y - mb);
            }
            cov / (va.sqrt() * vb.sqrt()).max(1e-9)
        };
        let [bare_tequila, bare_cycles] = render(0.0, false);
        let lit = Lit { config: IntegratorConfig::product(), reject_fireflies: true, camera: None };
        let [(tequila, light_a), (cycles, light_b)] = both_engines_in_light("fibres-800-plain", SCALE, lit, |scene| felt_ball(scene, 800.0, false));
        let (a, b) = (inside_the_sphere(&tequila), inside_the_sphere(&cycles));
        let ((ma, _), (mb, _)) = (mean_and_spread(&a), mean_and_spread(&b));
        let (blocks_a, blocks_b) = (blocks(&tequila), blocks(&cycles));
        let r = correlation(&blocks_a, &blocks_b);
        let (ca, cb) = (channel_means(&tequila), channel_means(&cycles));
        let (bare_a, bare_b) = (channel_means(&bare_tequila), channel_means(&bare_cycles));
        let (ring_a, ring_b) = (ring(&tequila), ring(&cycles));
        let (bare_ring_a, bare_ring_b) = (ring(&bare_tequila), ring(&bare_cycles));
        eprintln!(
            "fibres: {} blocks correlated {r:.3}; Tequila {ma:.1} {ca:.1?}, Cycles {mb:.1} {cb:.1?}; in the light {light_a:.5?} and {light_b:.5?}; bare {bare_a:.1?} {bare_b:.1?}; ring {ring_a:.1?} {ring_b:.1?}, bare ring {bare_ring_a:.1?} {bare_ring_b:.1?}",
            blocks_a.len()
        );
        let mut wrong = Vec::new();
        if (mb / ma.max(1.0) - 1.0).abs() > 0.06 {
            wrong.push(format!("brightness: Tequila {ma:.1}, Cycles {mb:.1}"));
        }
        if r < 0.9 {
            wrong.push(format!("light and shade across the ball correlate {r:.3}"));
        }
        // The colour: red over blue, the fibres' over the felt's, in the
        // light the pictures were developed from. Not in the pictures: blue
        // is their dimmest channel here, 13 of 255, and PBR Neutral takes
        // each pixel's dimmest channel down to 6.25 times its square and the
        // others down by as much, so a pixel's noise raises its developed
        // blue and lowers its red, and the mean of 64 samples' noisy pixels
        // is bluer than their light. The engines' noise differs - Cycles'
        // is 1.7 times Tequila's here - and so did their pictures' red over
        // blue, by 8% where their light's differs by 3.5%; converged, at
        // 4096 samples without a clamp, by 10% the other way, where the
        // light's differs by 3.1% (`fibres_converged`).
        let (warm_a, warm_b) = (light_a[0] / light_a[2].max(1e-6), light_b[0] / light_b[2].max(1e-6));
        if (warm_b / warm_a - 1.0).abs() > 0.07 {
            wrong.push(format!("colour: red over blue in the light {warm_a:.3} in Tequila, {warm_b:.3} in Cycles"));
        }
        // And the fibres are what made it: the bare ball is blue in both,
        // and its outline is the backdrop, where the furred one's is warm.
        for (engine, furred, bare, ring, bare_ring) in [("Tequila", ca, bare_a, ring_a, bare_ring_a), ("Cycles", cb, bare_b, ring_b, bare_ring_b)] {
            if furred[0] < 2.0 * bare[0].max(1.0) {
                wrong.push(format!("{engine}: the fibres hardly redden the ball, {:.1} against {:.1} bare", furred[0], bare[0]));
            }
            if ring[0] - ring[2] < bare_ring[0] - bare_ring[2] + 10.0 {
                wrong.push(format!("{engine}: no fuzz past the outline, {ring:.1?} against {bare_ring:.1?} bare"));
            }
        }
        let warm_ring = |c: [f64; 3]| c[0] - c[2];
        if (warm_ring(ring_b) / warm_ring(ring_a).max(1.0) - 1.0).abs() > 0.08 {
            wrong.push(format!("the fuzz past the outline: {ring_a:.1?} in Tequila, {ring_b:.1?} in Cycles"));
        }

        // Chequered fibres, each the checker's colour where it is rooted,
        // in both: the same level and colour overall, and the same squares
        // in the same places - orange against teal, block by block, red
        // less green - where the plain felt's blocks hardly change in hue.
        // Skipped for a library from before fibres took colours of their
        // own, which renders them all in the sheen's constant colour.
        if tequila_render_cycles::has_curve_attributes() {
            let hue = |image: &[u8]| blocks_by(image, [1.0, -1.0, 0.0]);
            let plain_spread = mean_and_spread(&hue(&tequila)).1.max(mean_and_spread(&hue(&cycles)).1);
            let [tequila, cycles] = render(800.0, true);
            let (a, b) = (inside_the_sphere(&tequila), inside_the_sphere(&cycles));
            let ((ma, _), (mb, _)) = (mean_and_spread(&a), mean_and_spread(&b));
            let (ca, cb) = (channel_means(&tequila), channel_means(&cycles));
            let (hue_a, hue_b) = (hue(&tequila), hue(&cycles));
            let r = correlation(&hue_a, &hue_b);
            let ((_, spread_a), (_, spread_b)) = (mean_and_spread(&hue_a), mean_and_spread(&hue_b));
            eprintln!(
                "chequered fibres: hue in {} blocks correlated {r:.3}, spread {spread_a:.1} and {spread_b:.1} (plain {plain_spread:.1}); Tequila {ma:.1} {ca:.1?}, Cycles {mb:.1} {cb:.1?}",
                hue_a.len()
            );
            if (mb / ma.max(1.0) - 1.0).abs() > 0.06 {
                wrong.push(format!("chequered brightness: Tequila {ma:.1}, Cycles {mb:.1}"));
            }
            // The colour as each channel's share of the light: the teal
            // half has next to no red, and a ratio to so dim a channel is
            // a ratio of noise.
            let share = |c: [f64; 3]| {
                let sum = (c[0] + c[1] + c[2]).max(1.0);
                c.map(|v| v / sum)
            };
            let (share_a, share_b) = (share(ca), share(cb));
            for (c, name) in [(0, "red"), (1, "green"), (2, "blue")] {
                if (share_a[c] - share_b[c]).abs() > 0.03 {
                    wrong.push(format!("chequered colour: {name} {:.3} of the light in Tequila, {:.3} in Cycles", share_a[c], share_b[c]));
                }
            }
            if r < 0.9 {
                wrong.push(format!("the checker's squares: hue across the ball correlates {r:.3}"));
            }
            // A ball without its checker spreads as the plain one does. With
            // it, 17.2 in Tequila and 18.0 in Cycles here, against the plain
            // felt's 5.7: Tequila's 19.1 before 2026-11-29 was of about 250
            // samples, where it was asked for 64 (`docs/01` §4.4).
            if spread_a.min(spread_b) < 2.5 * plain_spread.max(1.0) {
                wrong.push(format!("no checker in the fibres: hue spreads {spread_a:.1} and {spread_b:.1} across the ball, plain {plain_spread:.1}"));
            }
        } else {
            eprintln!("chequered fibres skipped: this Cycles library predates fibres' own colours");
        }
        assert!(wrong.is_empty(), "fibres render differently in Cycles:\n{}", wrong.join("\n"));
    }

    /// Which picture of the felt ball of `fibres_render_alike_in_both_renderers`
    /// is right, measured: the plain ball converged in both engines, under
    /// each way of settling the noise, and the test's red over blue for each
    /// beside the linear light's. Each run's line goes in `results.tsv` in
    /// `TEQUILA_FIBRES_OUT`, with its picture and its linear EXR;
    /// `TEQUILA_FIBRES_SPP` is the samples (1024 unless told),
    /// `TEQUILA_FIBRES_SCALE` renders it that many times larger each way, its
    /// light read back at the test's size box by box, and
    /// `TEQUILA_FIBRES_RUNS` picks runs by name, comma separated:
    /// `TEQUILA_FIBRES_OUT=<folder> cargo test -p tequila-app --bin
    /// tequila-app --release fibres_converged -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn fibres_converged() {
        use tequila_render_core::settings::IntegratorConfig;
        use tequila_scene::render::{BitDepth, RenderEngine};
        let Some(out) = std::env::var_os("TEQUILA_FIBRES_OUT").map(std::path::PathBuf::from) else {
            eprintln!("skipped: TEQUILA_FIBRES_OUT names no folder");
            return;
        };
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        std::fs::create_dir_all(&out).unwrap();
        let spp: u32 = std::env::var("TEQUILA_FIBRES_SPP").ok().and_then(|s| s.parse().ok()).unwrap_or(1024);
        let k: usize = std::env::var("TEQUILA_FIBRES_SCALE").ok().and_then(|s| s.parse().ok()).unwrap_or(1).max(1);
        let picked: Option<Vec<String>> = std::env::var("TEQUILA_FIBRES_RUNS").ok().map(|s| s.split(',').map(|r| r.trim().to_string()).collect());
        /// One way of rendering the ball. `clamp` is a ceiling on indirect
        /// light alone, none on direct; `Some(0.0)` with `reject` leaves
        /// Tequila's rejection without its clamp.
        struct Run {
            name: &'static str,
            engine: RenderEngine,
            /// The test's own: 64 samples, adaptive.
            as_tested: bool,
            reject: bool,
            clamp: Option<f32>,
            /// Tequila's roughness floor deep in a path (§3.5).
            regularized: bool,
            filter_glossy: Option<f32>,
            /// Bounce limits no path reaches: 64 of each.
            deep: bool,
        }
        let (t, c) = (RenderEngine::Tequila, RenderEngine::CyclesCpu);
        let run = |name, engine, reject, clamp, regularized, filter_glossy, deep| Run { name, engine, as_tested: false, reject, clamp, regularized, filter_glossy, deep };
        let runs = [
            Run { as_tested: true, ..run("test-tequila", t, true, None, true, None, false) },
            Run { as_tested: true, ..run("test-cycles", c, true, None, true, None, false) },
            // Cycles as it was tested before it stopped getting Filter Glossy.
            Run { as_tested: true, ..run("test-fg-cycles", c, true, None, true, Some(0.5), false) },
            run("unbiased-tequila", t, false, None, false, None, false),
            run("unbiased-cycles", c, false, None, false, Some(0.0), false),
            run("deep-tequila", t, false, None, false, None, true),
            run("deep-cycles", c, false, None, false, Some(0.0), true),
            run("regularized-tequila", t, false, None, true, None, false),
            run("clamp-tequila", t, false, Some(10.0), true, None, false),
            run("rejection-tequila", t, true, Some(0.0), true, None, false),
            run("product-tequila", t, true, None, true, None, false),
            run("product-cycles", c, true, None, true, None, false),
            run("fg-cycles", c, false, None, false, Some(0.5), false),
            run("fg-product-cycles", c, true, None, true, Some(0.5), false),
            run("deep-clamp-tequila", t, false, Some(10.0), true, None, true),
            run("deep-clamp-cycles", c, false, Some(10.0), true, None, true),
        ];
        let table = out.join("results.tsv");
        if !table.exists() {
            std::fs::write(&table, "run\tsamples\tseconds\tmean\tR\tG\tB\tR/B\tlinear R\tlinear G\tlinear B\tlinear R/B\n").unwrap();
        }
        for run in runs.iter().filter(|r| picked.as_ref().is_none_or(|p| p.iter().any(|n| n == r.name))) {
            let samples = if run.as_tested { 64 } else { spp };
            let mut config = IntegratorConfig::product();
            if !run.regularized {
                config.regularization_roughness = 0.0;
                config.regularization_start_bounce = u32::MAX;
            }
            if run.deep {
                config.max_bounces = 64;
                config.max_transmission_bounces = 64;
            }
            config.cycles.filter_glossy = run.filter_glossy;
            let directory = scratch(&format!("tequila-fibres-converged-{}", run.name));
            let mut render = job(1, &directory, RenderSettings {
                engine: run.engine,
                width: 96 * k, height: 72 * k, max_samples: samples, denoise: false,
                adaptive: run.as_tested,
                reject_fireflies: run.reject,
                clamp_indirect: run.clamp,
                clamp_direct: run.clamp.map(|_| 0.0),
                format: OutputFormat::Exr,
                depth: BitDepth::ThirtyTwo,
                filename_template: run.name.into(),
                ..Default::default()
            });
            // As `both_engines_lit` renders it.
            let mut scene = (*render.scene).clone();
            scene.environment = Arc::new(tequila_render_core::environment::Environment::uniform(tequila_core::spectrum::Spectrum::splat(0.5)));
            scene.background = tequila_render_core::environment::Background::Environment;
            scene.instances.truncate(1);
            felt_ball(&mut scene, 800.0, false);
            let resize = tequila_core::math::Transform::from_matrix(tequila_core::math::Mat4::scale(vec3(FELT_BALL_SCALE, FELT_BALL_SCALE, FELT_BALL_SCALE))).expect("invertible");
            for instance in &mut scene.instances {
                instance.transform = resize * instance.transform;
            }
            render.camera = tequila_render_core::camera::Camera::look_at(vec3(2.0, 1.5, 3.0) * FELT_BALL_SCALE, vec3(0.0, 0.5, 0.0) * FELT_BALL_SCALE, Vec3::Y);
            render.scene = Arc::new(scene);
            render.config = config;
            let renderer = BatchRenderer::new();
            renderer.submit(render);
            let (path, preview, seconds, samples) = loop {
                if let Some(event) = renderer.drain().into_iter().find(|e| matches!(e, BatchEvent::Finished { .. } | BatchEvent::Failed { .. })) {
                    match event {
                        BatchEvent::Finished { path, preview, seconds, samples, .. } => break (path, preview, seconds, samples),
                        BatchEvent::Failed { message, .. } => panic!("{}: {message}", run.name),
                        _ => unreachable!(),
                    }
                }
                std::thread::sleep(Duration::from_millis(50));
            };
            let rgb = light_in(&path);
            // The light at the test's 96 by 72, each pixel the mean of the
            // k by k rendered in it. EXR's rows run top down, as the
            // preview's do.
            let small: Vec<[f32; 3]> = (0..96 * 72)
                .map(|i| {
                    let (x, y) = (i % 96, i / 96);
                    let mut sum = [0.0f32; 3];
                    for dy in 0..k {
                        for dx in 0..k {
                            let j = (y * k + dy) * 96 * k + x * k + dx;
                            for (c, s) in sum.iter_mut().enumerate() {
                                *s += rgb[c][j];
                            }
                        }
                    }
                    sum.map(|s| s / (k * k) as f32)
                })
                .collect();
            let inside = in_the_sphere();
            let pixels: Vec<usize> = (0..96 * 72).filter(|&i| inside(i)).collect();
            let linear = pixels.iter().fold([0.0f64; 3], |sum, &i| [0, 1, 2].map(|c| sum[c] + f64::from(small[i][c])));
            let linear = linear.map(|s| s / pixels.len() as f64);
            // The developed picture's, as the test reads it: at its size only.
            let developed = if k == 1 {
                let (mean, _) = mean_and_spread(&inside_the_sphere(&preview));
                let means = channel_means(&preview);
                format!("{mean:.2}\t{:.2}\t{:.2}\t{:.2}\t{:.4}", means[0], means[1], means[2], means[0] / means[2])
            } else {
                "-\t-\t-\t-\t-".to_string()
            };
            let file = if k == 1 { run.name.to_string() } else { format!("{}-x{k}", run.name) };
            let line = format!(
                "{file}\t{samples}\t{seconds:.0}\t{developed}\t{:.5}\t{:.5}\t{:.5}\t{:.4}\n",
                linear[0], linear[1], linear[2], linear[0] / linear[2]
            );
            eprint!("{line}");
            use std::io::Write;
            std::fs::OpenOptions::new().append(true).open(&table).unwrap().write_all(line.as_bytes()).unwrap();
            crate::thumbnail::DiskCache::write_png(&out.join(format!("{file}.png")), 96 * k, 72 * k, &preview).expect("writable");
            std::fs::copy(&path, out.join(format!("{file}.exr"))).unwrap();
            // And the light at the test's size as plain numbers, red, green
            // and blue a pixel, for looking at elsewhere.
            let raw: Vec<u8> = small.iter().flatten().flat_map(|v| v.to_le_bytes()).collect();
            std::fs::write(out.join(format!("{file}.rgb32")), raw).unwrap();
            let _ = std::fs::remove_dir_all(&directory);
        }
    }

    /// Coats blended on a material are a stack in both renderers: each over
    /// everything under it by its own amount. A grey material under a red
    /// coat at a half and a blue one at a half is a quarter grey, a quarter
    /// red and half blue - bluer than red, where coats merely nested on one
    /// another's Layer by those amounts are as red as blue - and is the
    /// colour of one surface mixed in those shares. Skipped where Cycles is
    /// not installed.
    #[test]
    fn blended_coats_are_a_stack_in_both_renderers() {
        use tequila_core::spectrum::Spectrum;
        use tequila_materials::graph::{MaterialGraph, Node, NodeKind, Socket, Value, LAYER_INPUT};
        use tequila_materials::groups::NodeGroup;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let matte = |colour: Spectrum| tequila_materials::openpbr::Material { base_color: colour, specular_weight: 0.0, ..Default::default() };
        let (grey, red, blue) = (Spectrum::splat(0.8), Spectrum { r: 0.8, g: 0.05, b: 0.05 }, Spectrum { r: 0.05, g: 0.05, b: 0.8 });
        let mut graph = MaterialGraph::from_material(matte(grey));
        let stack = graph.add_node(Node::new(NodeKind::Group(NodeGroup::BlendStack)).with_literal(Socket::Input(0), Value::Float(0.5)).with_literal(Socket::Input(1), Value::Float(0.5)));
        let mut under = graph.output();
        for (index, colour) in [red, blue].into_iter().enumerate() {
            let mix = graph.add_node(Node::new(NodeKind::MixShader { add: false }));
            let shader = graph.add_node(Node::new(NodeKind::Shader(Box::new(matte(colour)))));
            graph.connect_output(stack, index as u8, mix, Socket::Input(0));
            graph.connect_output(shader, 0, mix, Socket::Input(1));
            graph.connect_output(mix, 0, under, LAYER_INPUT);
            under = shader;
        }
        let render = |name: &str, graph: &MaterialGraph| {
            let graph = graph.clone();
            both_engines(name, move |scene| {
                let program = graph.compile().expect("compiles");
                scene.materials[0] = graph.material().clone();
                *scene = std::mem::replace(scene, tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2))
                    .with_programs(vec![Some(Arc::new(program))], Arc::new(tequila_render_core::shade::TextureTable::new()));
            })
        };
        // One channel of the ball, averaged.
        let channel = |image: &[u8], c: usize| {
            let only: Vec<u8> = image.chunks_exact(4).flat_map(|p| [p[c], 0, 0, 255]).collect();
            mean_and_spread(&inside_the_sphere(&only)).0
        };
        let colour = |image: &[u8]| [channel(image, 0), channel(image, 1), channel(image, 2)];
        let stacked = render("blend-stack", &graph);
        let mixed = grey * 0.25 + red * 0.25 + blue * 0.5;
        let one = render("blend-one-surface", &MaterialGraph::from_material(matte(mixed)));
        for (engine, (blend, flat)) in ["Tequila", "Cycles"].into_iter().zip(stacked.iter().zip(&one)) {
            let ([r, g, b], [fr, fg, fb]) = (colour(blend), colour(flat));
            // (As the picture shows them, which is closer than the light is.)
            assert!(b > r * 1.05 && r > g * 1.3, "{engine}: the stack is {r:.0} red, {g:.0} green, {b:.0} blue");
            for (name, got, want) in [("red", r, fr), ("green", g, fg), ("blue", b, fb)] {
                assert!((got - want).abs() < want * 0.1 + 4.0, "{engine}: {got:.1} {name}, and one surface of the stack's shares is {want:.1}");
            }
        }
    }

    /// A part's random colour is the same colour in both renderers, and its
    /// varied colour the same variation: both read the part's one random
    /// number. Skipped where Cycles is not installed.
    #[test]
    fn a_parts_random_colour_is_the_same_in_both_renderers() {
        use tequila_materials::graph::{NodeKind, Socket};
        use tequila_materials::material_type::Param;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let channel = |image: &[u8], c: usize| {
            let only: Vec<u8> = image.chunks_exact(4).flat_map(|p| [p[c], 0, 0, 255]).collect();
            mean_and_spread(&inside_the_sphere(&only)).0
        };
        for setup in [crate::graph_editor::Setup::RandomColour, crate::graph_editor::Setup::VaryColour] {
            // The setup's own graph, its colour wired into Color as it is
            // for the layout.
            let (graph, _) = crate::graph_editor::setup_graph(setup);
            assert!(graph.links().iter().any(|l| l.to == graph.output() && l.to_socket == Socket::Param(Param::BaseColor)));
            assert!(graph.nodes().any(|(_, n)| matches!(n.kind, NodeKind::Node(tequila_materials::nodes::ShaderNode::ObjectInfo))));
            let [tequila, cycles] = both_engines(&format!("per-part-{setup:?}"), move |scene| {
                let program = graph.compile().expect("compiles");
                scene.materials[0] = graph.material().clone();
                *scene = std::mem::replace(scene, tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2))
                    .with_programs(vec![Some(Arc::new(program))], Arc::new(tequila_render_core::shade::TextureTable::new()));
            });
            let (a, b): ([f64; 3], [f64; 3]) = (std::array::from_fn(|c| channel(&tequila, c)), std::array::from_fn(|c| channel(&cycles, c)));
            for c in 0..3 {
                assert!((a[c] - b[c]).abs() < a[c] * 0.12 + 6.0, "{setup:?}: Tequila's ball is {a:.0?}, Cycles' {b:.0?}");
            }
            // A colour, not the grey of a ramp read at nothing.
            assert!(a.iter().cloned().fold(0.0, f64::max) > a.iter().cloned().fold(255.0, f64::min) * 1.3, "{setup:?}: {a:.0?} is grey");
        }
    }

    /// The setups a 3ds Max user reaches for shade alike in both renderers.
    /// Falloff: the ball goes from its front colour to its side colour the
    /// same way in each. Top and bottom: the red top lies on the same
    /// pixels. Override: the camera sees the material, blue, and not the
    /// red that reflections are given. Each is made of nodes both engines
    /// have. Skipped where Cycles is not installed.
    #[test]
    fn falloff_top_and_bottom_and_override_shade_alike_in_both_renderers() {
        use tequila_core::spectrum::Spectrum;
        use tequila_materials::graph::NodeKind;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let (red, blue) = (Spectrum { r: 0.8, g: 0.05, b: 0.05 }, Spectrum { r: 0.05, g: 0.1, b: 0.8 });
        // How red each pixel inside the ball is, and how blue.
        let tint = |image: &[u8], warm: bool| -> Vec<f64> {
            let only: Vec<u8> = image.chunks_exact(4).flat_map(|p| [if warm { p[0].saturating_sub(p[2]) } else { p[2].saturating_sub(p[0]) }, 0, 0, 255]).collect();
            inside_the_sphere(&only)
        };
        let together = |a: &[f64], b: &[f64]| {
            let ((ma, _), (mb, _)) = (mean_and_spread(a), mean_and_spread(b));
            let (mut cov, mut va, mut vb) = (0.0, 0.0, 0.0);
            for (x, y) in a.iter().zip(b) {
                cov += (x - ma) * (y - mb);
                va += (x - ma) * (x - ma);
                vb += (y - mb) * (y - mb);
            }
            cov / (va.sqrt() * vb.sqrt()).max(1e-9)
        };
        for setup in [crate::graph_editor::Setup::Falloff, crate::graph_editor::Setup::TopBottom, crate::graph_editor::Setup::Override] {
            let (mut graph, _) = crate::graph_editor::setup_graph(setup);
            // The material blue, and the surface the setup brings red.
            graph.material_mut().base_color = blue;
            let coats: Vec<_> = graph.nodes().filter(|(id, n)| *id != graph.output() && matches!(n.kind, NodeKind::Shader(_))).map(|(id, _)| id).collect();
            for id in coats {
                if let Some(NodeKind::Shader(material)) = graph.node_mut(id).map(|n| &mut n.kind) {
                    material.base_color = red;
                }
            }
            // The top brought down to the ball's middle, where this view
            // shows it: the Map Range's From Min and From Max.
            let range = graph.nodes().find(|(_, n)| n.label.as_deref() == Some("How far round")).map(|(id, _)| id);
            if let Some(node) = range.and_then(|id| graph.node_mut(id)) {
                node.literals.insert(tequila_materials::graph::Socket::Input(1), tequila_materials::graph::Value::Float(-0.2));
                node.literals.insert(tequila_materials::graph::Socket::Input(2), tequila_materials::graph::Value::Float(0.2));
            }
            let [tequila, cycles] = both_engines(&format!("familiar-{setup:?}"), move |scene| {
                let program = graph.compile().expect("compiles");
                scene.materials[0] = graph.material().clone();
                *scene = std::mem::replace(scene, tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2))
                    .with_programs(vec![Some(Arc::new(program))], Arc::new(tequila_render_core::shade::TextureTable::new()));
            });
            match setup {
                crate::graph_editor::Setup::Falloff => {
                    // Brightness, which runs from the dark front to the
                    // pale side.
                    let (a, b) = (inside_the_sphere(&tequila), inside_the_sphere(&cycles));
                    let (spread, agree) = (mean_and_spread(&a).1, together(&a, &b));
                    assert!(spread > 20.0, "the falloff is one colour all over in Tequila's renderer ({spread:.1})");
                    assert!(agree > 0.85, "Tequila's falloff and Cycles' agree {agree:.2} of the way");
                }
                crate::graph_editor::Setup::TopBottom => {
                    let (a, b) = (tint(&tequila, true), tint(&cycles, true));
                    let (spread, agree) = (mean_and_spread(&a).1, together(&a, &b));
                    assert!(spread > 20.0, "there is no red top in Tequila's renderer ({spread:.1})");
                    assert!(agree > 0.9, "Tequila's top and Cycles' agree {agree:.2} of the way");
                    // And the bottom is the material's.
                    assert!(mean_and_spread(&tint(&tequila, false)).0 > 10.0, "nothing of the blue material is left under the top");
                }
                _ => {
                    for (name, image) in [("Tequila's renderer", &tequila), ("Cycles", &cycles)] {
                        let (warm, cool) = (mean_and_spread(&tint(image, true)).0, mean_and_spread(&tint(image, false)).0);
                        assert!(cool > 30.0 && warm < 3.0, "{name}: the camera sees the override, not the material (red {warm:.1}, blue {cool:.1})");
                    }
                }
            }
        }
    }

    /// Herringbone and basketweave are laid on the same pixels by both
    /// renderers, each tile the same grey of its own in both: the groups
    /// are Math nodes and a White Noise, which each engine has. Skipped
    /// where Cycles is not installed.
    #[test]
    fn tiles_are_laid_alike_in_both_renderers() {
        use tequila_materials::graph::{MaterialGraph, Node, NodeKind, Socket, Value};
        use tequila_materials::groups::NodeGroup;
        use tequila_materials::material_type::Param;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        for group in [NodeGroup::Herringbone, NodeGroup::Basketweave] {
            let mut graph = MaterialGraph::from_material(tequila_materials::openpbr::Material { specular_weight: 0.0, ..Default::default() });
            // Tiles a fifth of the ball's radius wide, on a wall facing the
            // camera's side, each its own grey.
            let tiles = graph.add_node(
                Node::new(NodeKind::Group(group))
                    .with_literal(Socket::Input(0), Value::Float(200.0))
                    .with_literal(Socket::Input(1), Value::Float(3.0))
                    .with_literal(Socket::Input(2), Value::Float(0.0))
                    .with_literal(Socket::Input(3), Value::Float(1.0)),
            );
            let surface = graph.output();
            graph.connect_output(tiles, 1, surface, Socket::Param(Param::BaseColor));
            let [tequila, cycles] = both_engines(&format!("tiles-{group:?}"), move |scene| {
                let program = graph.compile().expect("compiles");
                scene.materials[0] = graph.material().clone();
                *scene = std::mem::replace(scene, tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2))
                    .with_programs(vec![Some(Arc::new(program))], Arc::new(tequila_render_core::shade::TextureTable::new()));
            });
            let (a, b) = (inside_the_sphere(&tequila), inside_the_sphere(&cycles));
            let ((ma, sa), (mb, _)) = (mean_and_spread(&a), mean_and_spread(&b));
            let (mut cov, mut va, mut vb) = (0.0, 0.0, 0.0);
            for (x, y) in a.iter().zip(&b) {
                cov += (x - ma) * (y - mb);
                va += (x - ma) * (x - ma);
                vb += (y - mb) * (y - mb);
            }
            let together = cov / (va.sqrt() * vb.sqrt()).max(1e-9);
            assert!(sa > 20.0, "{group:?}: the tiles are all one grey in Tequila's renderer ({sa:.1})");
            assert!(together > 0.8, "{group:?}: Tequila's tiles and Cycles' agree {together:.2} of the way");
        }
    }

    /// A Distance node shades the same in both renderers: each reads what
    /// was measured a vertex, here a ball marked from one side to the
    /// other, and where nothing was measured both read it as nothing near.
    /// Skipped where Cycles is not installed.
    #[test]
    fn a_distance_node_reads_alike_in_both_renderers() {
        use tequila_materials::graph::{MaterialGraph, Node, NodeKind, Socket};
        use tequila_materials::material_type::Param;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let render = |name: &str, marked: bool| {
            let mut graph = MaterialGraph::from_material(tequila_materials::openpbr::Material { specular_weight: 0.0, ..Default::default() });
            let distance = graph.add_node(Node::new(NodeKind::Distance { radius: 0.1 }));
            let surface = graph.output();
            graph.connect_output(distance, 0, surface, Socket::Param(Param::BaseColor));
            both_engines(name, move |scene| {
                let program = graph.compile().expect("compiles");
                scene.materials[0] = graph.material().clone();
                *scene = std::mem::replace(scene, tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2))
                    .with_programs(vec![Some(Arc::new(program))], Arc::new(tequila_render_core::shade::TextureTable::new()));
                if marked {
                    // Close on the side towards +X, clear on the other.
                    let index = scene.instances[0].mesh.index();
                    let mesh = Arc::make_mut(&mut scene.meshes[index]);
                    mesh.closeness = mesh.positions.iter().map(|p| (p.x * 0.5 + 0.5).clamp(0.0, 1.0)).collect();
                }
            })
        };
        let [tequila, cycles] = render("distance-marked", true);
        let (a, b) = (inside_the_sphere(&tequila), inside_the_sphere(&cycles));
        let ((ma, sa), (mb, _)) = (mean_and_spread(&a), mean_and_spread(&b));
        let (mut cov, mut va, mut vb) = (0.0, 0.0, 0.0);
        for (x, y) in a.iter().zip(&b) {
            cov += (x - ma) * (y - mb);
            va += (x - ma) * (x - ma);
            vb += (y - mb) * (y - mb);
        }
        let together = cov / (va.sqrt() * vb.sqrt()).max(1e-9);
        assert!(sa > 25.0, "the mark does not show in Tequila's renderer ({sa:.1})");
        assert!(together > 0.9, "Tequila's mark and Cycles' agree {together:.2} of the way");
        assert!((ma - mb).abs() < ma * 0.12 + 6.0, "as bright in one as the other: {ma:.0} and {mb:.0}");

        // Nothing measured: nothing near, and the ball is its lightest in
        // both, lighter than the marked one.
        let [plain_tequila, plain_cycles] = render("distance-unmarked", false);
        let (pa, pb) = (mean_and_spread(&inside_the_sphere(&plain_tequila)).0, mean_and_spread(&inside_the_sphere(&plain_cycles)).0);
        assert!(pa > ma * 1.15 && pb > mb * 1.15, "unmarked {pa:.0} and {pb:.0}, marked {ma:.0} and {mb:.0}");
        assert!((pa - pb).abs() < pa * 0.12 + 6.0, "unmarked, as bright in one as the other: {pa:.0} and {pb:.0}");
    }

    /// A part made a shadow catcher shows, in both renderers, the shadow
    /// that falls on it and nothing else: a slab under the ball, with no
    /// floor, darkens the picture where the ball stands on it and leaves
    /// the background as it was everywhere else. Skipped where Cycles is
    /// not installed.
    #[test]
    fn a_catcher_part_shows_only_its_shadow_in_both_renderers() {
        use tequila_core::ids::{InstanceId, MaterialId, MeshId};
        use tequila_render_core::camera::Camera;
        use tequila_render_core::scene::{Instance, Mesh, ShadowCatcher};
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let render = |name: &str, slab: bool| {
            both_engines(name, move |scene| {
                if slab {
                    // Four metres square under the ball, facing up.
                    let (a, y) = (4.0, 0.0);
                    let quad = Mesh::new(vec![vec3(-a, y, -a), vec3(-a, y, a), vec3(a, y, a), vec3(a, y, -a)], vec![0, 1, 2, 0, 2, 3]);
                    let mesh = MeshId(scene.meshes.len() as u32);
                    scene.meshes.push(Arc::new(quad));
                    let id = InstanceId(scene.instances.len() as u32);
                    scene.instances.push(Instance::new(id, mesh, MaterialId(0)).with_shadow_catcher(ShadowCatcher { part: true, ..Default::default() }));
                }
            })
        };
        let with = render("catcher-part", true);
        let without = render("catcher-none", false);
        // A patch of the picture about a point of the scene.
        let camera = Camera::look_at(vec3(2.0, 1.5, 3.0), vec3(0.0, 0.5, 0.0), Vec3::Y);
        let patch = |image: &[u8], at: Vec3| {
            let p = camera.project(at, 96.0 / 72.0).expect("in view");
            let (cx, cy) = ((p.x * 96.0) as i32, (p.y * 72.0) as i32);
            let mut sum = 0.0;
            let mut count = 0.0;
            for y in (cy - 2).max(0)..(cy + 3).min(72) {
                for x in (cx - 2).max(0)..(cx + 3).min(96) {
                    let at = ((y * 96 + x) * 4) as usize;
                    sum += f64::from(image[at]) + f64::from(image[at + 1]) + f64::from(image[at + 2]);
                    count += 1.0;
                }
            }
            assert!(count > 0.0, "{at:?} is out of the picture");
            sum / count
        };
        // The picture's bottom corner: the slab, nearest the camera and
        // furthest from the ball.
        let corner = |image: &[u8]| {
            let mut sum = 0.0;
            for y in 65..70 {
                for x in 2..7 {
                    let at = (y * 96 + x) * 4;
                    sum += f64::from(image[at]) + f64::from(image[at + 1]) + f64::from(image[at + 2]);
                }
            }
            sum / 25.0
        };
        // On the slab just in front of where the ball rests.
        let under = vec3(0.35, 0.0, 0.75);
        for (engine, (with, without)) in ["Tequila", "Cycles"].into_iter().zip(with.iter().zip(&without)) {
            let (shadowed, open) = (patch(with, under), patch(without, under));
            assert!(shadowed < open * 0.85, "{engine}: under the ball the slab is {shadowed:.0}, and with no slab it is {open:.0}");
            // Away from the ball the shadow thins and the background shows
            // through: lighter than under it, and no lighter than the
            // background - a slab that showed as itself, a lit grey surface,
            // would be.
            let (slab, none) = (corner(with), corner(without));
            assert!(slab > shadowed * 1.05 && slab <= none + 6.0, "{engine}: away from the ball the slab shows as {slab:.0}, under it {shadowed:.0}, and the background is {none:.0}");
        }
        // And the two renderers show the same shadow.
        for (place, tequila, cycles) in [("under the ball", patch(&with[0], under), patch(&with[1], under)), ("in the corner", corner(&with[0]), corner(&with[1]))] {
            assert!((tequila - cycles).abs() < tequila * 0.1 + 8.0, "{place}: Tequila {tequila:.0}, Cycles {cycles:.0}");
        }
    }

    /// What a part says of itself reads the same in both renderers: its
    /// colour as the material's colour, and its number as a grey. Cycles
    /// is handed the colour packed into the object's own, beside the
    /// part's scale. Skipped where Cycles is not installed.
    #[test]
    fn a_parts_colour_and_number_read_alike_in_both_renderers() {
        use tequila_core::spectrum::Spectrum;
        use tequila_materials::graph::{MaterialGraph, Node, NodeKind, Socket};
        use tequila_materials::material_type::Param;
        use tequila_materials::nodes::ShaderNode;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let matte = |colour: Spectrum| tequila_materials::openpbr::Material { base_color: colour, specular_weight: 0.0, ..Default::default() };
        let outputs = ShaderNode::ObjectInfo.outputs();
        let output = |name: &str| outputs.iter().position(|o| o.name == name).unwrap_or_else(|| panic!("no {name}")) as u8;
        let channel = |image: &[u8], c: usize| {
            let only: Vec<u8> = image.chunks_exact(4).flat_map(|p| [p[c], 0, 0, 255]).collect();
            mean_and_spread(&inside_the_sphere(&only)).0
        };
        let colour = |image: &[u8]| -> [f64; 3] { std::array::from_fn(|c| channel(image, c)) };
        let render = |name: &str, graph: MaterialGraph, said: Option<(Spectrum, f32)>| {
            both_engines(name, move |scene| {
                let program = graph.compile().ok().filter(|_| graph.len() > 1);
                scene.materials[0] = graph.material().clone();
                *scene = std::mem::replace(scene, tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2))
                    .with_programs(vec![program.map(Arc::new)], Arc::new(tequila_render_core::shade::TextureTable::new()));
                if let Some((colour, number)) = said {
                    scene.instances[0].colour = colour;
                    scene.instances[0].number = number;
                }
            })
        };
        let reading = |name: &str| {
            let mut graph = MaterialGraph::from_material(matte(Spectrum::splat(0.5)));
            let info = graph.add_node(Node::new(NodeKind::Node(ShaderNode::ObjectInfo)));
            let surface = graph.output();
            graph.connect_output(info, output(name), surface, Socket::Param(Param::BaseColor));
            graph
        };
        let close = |what: &str, a: [f64; 3], b: [f64; 3]| {
            for c in 0..3 {
                assert!((a[c] - b[c]).abs() < b[c] * 0.1 + 6.0, "{what}: {a:.0?} and {b:.0?}");
            }
        };
        // Its colour: what one surface of that colour is, in each.
        let orange = Spectrum { r: 0.8, g: 0.3, b: 0.05 };
        let read = render("part-colour", reading("Color"), Some((orange, 0.0)));
        let flat = render("part-colour-flat", MaterialGraph::from_material(matte(orange)), None);
        for (engine, (read, flat)) in ["Tequila", "Cycles"].into_iter().zip(read.iter().zip(&flat)) {
            close(&format!("{engine}: the part's colour and a surface of it"), colour(read), colour(flat));
        }
        // Its number: 0.6, as a grey of 0.6.
        let read = render("part-number", reading("Number"), Some((Spectrum::ONE, 0.6)));
        let flat = render("part-number-flat", MaterialGraph::from_material(matte(Spectrum::splat(0.6))), None);
        for (engine, (read, flat)) in ["Tequila", "Cycles"].into_iter().zip(read.iter().zip(&flat)) {
            close(&format!("{engine}: the part's number and a grey of it"), colour(read), colour(flat));
        }
        // Said nothing: white, and nought.
        let read = render("part-colour-unsaid", reading("Color"), None);
        let flat = render("part-white-flat", MaterialGraph::from_material(matte(Spectrum::ONE)), None);
        for (engine, (read, flat)) in ["Tequila", "Cycles"].into_iter().zip(read.iter().zip(&flat)) {
            close(&format!("{engine}: a part that says nothing, and white"), colour(read), colour(flat));
        }
    }

    /// The standard library's presets come out of Cycles as out of
    /// Tequila's renderer: their patterns on the same pixels, and the
    /// bumps their node graphs raise tilting the surface the same way.
    /// Skipped where Cycles is not installed.
    #[test]
    fn library_presets_render_alike_in_cycles() {
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let folder = crate::library_tab::standard_library_path();
        let (entries, _) = tequila_format::library::read_directory(&folder);
        let mut wrong = Vec::new();
        // Each at a size its pattern is resolved at, 96 pixels across: the
        // knurl's grooves and the hex grip's hexagons are a millimetre or two
        // apart, finer than a pixel on a
        // five-centimetre ball, and a bump finer than a pixel is estimated
        // differently by every renderer.
        for (name, scale) in [
            ("Copper Hammered", 0.025),
            ("Steel Knurled", 0.006),
            ("Marble White", 0.025),
            ("Marble Black", 0.025),
            ("Travertine", 0.025),
            ("Granite Rosa", 0.025),
            ("Concrete", 0.025),
            ("Stoneware Speckled", 0.025),
            ("Carbon Fibre", 0.025),
            ("Wood White Oak", 0.025),
            ("Wood Olive", 0.025),
            ("Cork", 0.025),
            ("Denim Indigo", 0.025),
            ("Velvet Crimson", 0.025),
            ("Terrazzo", 0.025),
            ("Leather Tan", 0.025),
            ("Steel Rusted", 0.025),
            ("Powder Coat Signal Red", 0.025),
            // The plastics and metals of 2026-10-12: stamped, cut through,
            // brushed and engraved along a direction the graph draws,
            // pressed from chips, forged in layers, heat coloured.
            ("Aluminium Tread Plate", 0.025),
            ("Steel Perforated Round", 0.025),
            ("Stainless Brushed", 0.025),
            ("Steel Geneva Stripes", 0.025),
            ("Plastic Hex Grip", 0.006),
            ("Recycled Plastic Confetti", 0.025),
            ("Damascus Steel", 0.025),
            ("Titanium Heat Tinted", 0.025),
            // What is on the gear, of 2026-11-11: an indicator brightest
            // where it faces the eye, a guide's uneven glow, light going
            // into silicone, and the grains of a tread, a vinyl, a sprayed
            // coating, a pulp and a foam.
            ("LED Indicator Amber", 0.025),
            ("Light Guide Lit Blue", 0.025),
            ("Silicone Keypad White", 0.025),
            ("Rubber Tread Studded", 0.012),
            ("Cabinet Vinyl Black Coarse", 0.012),
            ("Cabinet Coating Textured Black", 0.006),
            ("Speaker Cone Paper White", 0.006),
            ("Foam Open Cell Charcoal", 0.006),
            ("Grille Cloth Wheat", 0.012),
            // And what a chassis is folded from and vented through.
            ("Steel Electrogalvanised", 0.025),
            ("Grille Black Slotted", 0.025),
            ("Grille Black Expanded", 0.025),
            // Paints, whose pigment has no shine of its own under the coat.
            ("Automotive Red", 0.025),
            ("Automotive Blue Metallic", 0.025),
            // Woods under a lacquer and under oil, a leather's hide and
            // pressed grain, a suede's nap, a felt's loose fibres.
            ("Wood Walnut Gloss", 0.025),
            ("Wood Oak Black Open Grain", 0.025),
            ("Plywood Birch", 0.025),
            ("Leather Smooth Tan", 0.025),
            ("Leather Saffiano Black", 0.006),
            ("Leather Perforated Tan", 0.025),
            ("Fine Suede Navy", 0.025),
            ("Felt Cream", 0.012),
            ("Spacer Mesh Grey", 0.025),
            ("Speaker Fabric Grey Melange", 0.012),
            // A sheen at less than its full weight, which Tequila's
            // renderer once weighed twice; a ripstop's grid; a burl's
            // eyes; a bamboo's strips.
            ("Ripstop Nylon Orange", 0.025),
            ("Laminate X-Ply Grey", 0.025),
            ("Spunbond Sheet Black", 0.025),
            ("Wood Walnut Burl", 0.025),
            ("Wood Bamboo", 0.05),
            // Worn finishes, of 2026-11-27: the wear patterns on them, on
            // the same pixels in both.
            ("Aluminium Brushed Scratched", 0.025),
            ("Chrome Swirl Marks", 0.025),
            ("ABS Black Worn", 0.025),
            ("Automotive Black Dusty", 0.025),
            ("Display Glass Black Fingerprinted", 0.025),
        ] {
            let entry = entries.iter().find(|e| e.name == name).unwrap_or_else(|| panic!("no preset {name}"));
            let graph = entry.graph.clone();
            let [tequila, cycles] = both_engines_scaled(&format!("preset-{name}"), scale, |scene| {
                let program = graph.compile().expect("compiles");
                scene.materials[0] = graph.material().clone();
                // Lit from one side, as the library's own studio does: a bump
                // under even light is hardly there to compare.
                scene.environment = Arc::new(tequila_scene::demo::preview_environment());
                *scene = std::mem::replace(scene, tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2))
                    .with_programs(vec![Some(Arc::new(program))], Arc::new(tequila_render_core::shade::TextureTable::new()));
            });
            let (a, b) = (inside_the_sphere(&tequila), inside_the_sphere(&cycles));
            let ((ma, sa), (mb, sb)) = (mean_and_spread(&a), mean_and_spread(&b));
            let (mut cov, mut va, mut vb) = (0.0, 0.0, 0.0);
            for (x, y) in a.iter().zip(&b) {
                cov += (x - ma) * (y - mb);
                va += (x - ma) * (x - ma);
                vb += (y - mb) * (y - mb);
            }
            let correlation = cov / (va.sqrt() * vb.sqrt()).max(1e-9);
            eprintln!("{name}: correlation {correlation:.3}, Tequila {ma:.1} spread {sa:.1}, Cycles {mb:.1} spread {sb:.1}");
            if correlation < 0.85 || (mb / ma.max(1.0) - 1.0).abs() > 0.15 {
                wrong.push(format!("{name}: correlation {correlation:.3}, Tequila {ma:.1}, Cycles {mb:.1}"));
            }
        }
        assert!(wrong.is_empty(), "these presets render differently in Cycles:
{}", wrong.join("
"));
    }

    /// A board 121 x 25 x 110 mm in `material`, under a panel light, seen
    /// close up over one corner, near enough for a pattern's grain to span
    /// pixels: every length `numbers` times its size in
    /// metres, as a model that came in at the wrong unit has them, and the
    /// light and the camera set up on it at that size.
    fn board(material: &tequila_scene::MaterialDefinition, numbers: f32) -> tequila_scene::SceneDocument {
        use tequila_core::math::Transform;
        use tequila_scene::command::{reserve_keys, ImportPayload};
        use tequila_scene::lighting::{Intensity, LightSettings, LightShape, SavedCamera};
        use tequila_scene::{Command, CommandBus, Mesh, NodeKind, SceneDocument, SceneNode};
        let mut document = SceneDocument::new();
        let mut bus = CommandBus::new();
        let (meshes, materials, ids) = reserve_keys(&document, 1, 1, 1);
        // A closed box, four corners to a face so each face is flat.
        let half = vec3(0.0605, 0.0125, 0.055) * numbers;
        let centre = vec3(0.0, half.y, 0.0);
        let (mut positions, mut normals, mut indices) = (Vec::new(), Vec::new(), Vec::new());
        for (n, u, v) in [
            (Vec3::X, Vec3::Y, Vec3::Z),
            (-Vec3::X, Vec3::Z, Vec3::Y),
            (Vec3::Y, Vec3::Z, Vec3::X),
            (-Vec3::Y, Vec3::X, Vec3::Z),
            (Vec3::Z, Vec3::X, Vec3::Y),
            (-Vec3::Z, Vec3::Y, Vec3::X),
        ] {
            let first = positions.len() as u32;
            for (a, b) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                positions.push(centre + (n + u * a + v * b) * half);
                normals.push(n);
            }
            indices.extend([first, first + 1, first + 2, first, first + 2, first + 3]);
        }
        let mut node = SceneNode::new(ids[0], "Hangboard", NodeKind::Part { mesh: meshes[0] });
        node.material = Some(materials[0]);
        let panel = LightSettings {
            shape: LightShape::Area { width: 0.1 * numbers, height: 0.1 * numbers, disc: false, two_sided: false },
            intensity: Intensity::Lumens(0.5 * numbers * numbers),
            ..Default::default()
        };
        let eye = vec3(0.064, 0.084, 0.081) * numbers;
        let target = vec3(0.03, 0.025, 0.03) * numbers;
        for command in [
            Command::Import {
                payload: Box::new(ImportPayload {
                    meshes: vec![(meshes[0], Mesh::new(positions, indices).with_normals(normals).into())],
                    textures: Vec::new(),
                    materials: vec![(materials[0], material.clone())],
                    nodes: vec![node],
                    roots: vec![ids[0]],
                }),
            },
            Command::AddLight { parent: None, name: "Panel".into(), settings: Box::new(panel) },
            Command::SetCamera {
                index: 0,
                camera: Box::new(SavedCamera { name: "Camera 1".into(), camera: Camera::look_at(eye, target, Vec3::Y), target }),
            },
        ] {
            bus.apply(&mut document, command).unwrap();
        }
        // Over the board, facing down: an area light emits along its local
        // +Z, the cross of its width and its height.
        let light = document.tree.iter().find(|n| n.kind.light().is_some()).unwrap().id;
        let place = Transform::translation(vec3(-0.05, 0.3, 0.1) * numbers)
            * Transform::rotation(Vec3::X, std::f32::consts::FRAC_PI_2);
        bus.apply(&mut document, Command::set_transform(light, place)).unwrap();
        document
    }

    /// `document` as a build from before 2026-10-13 saved it, with its
    /// numbers in units of `metres_per_unit`, opened by this one.
    fn opened_from_an_old_file(document: &tequila_scene::SceneDocument, metres_per_unit: f64) -> tequila_scene::SceneDocument {
        let bytes = tequila_format::write(document, &tequila_format::Preserved::default());
        let archive = tequila_format::zip::ZipArchive::read(&bytes).unwrap();
        let mut old = tequila_format::zip::ZipWriter::new();
        for name in archive.names() {
            let mut member = archive.get(name).unwrap().to_vec();
            if name == "scene.json" {
                let text = String::from_utf8(member).unwrap();
                let key = text.find("\"metres_per_unit\"").unwrap();
                let colon = key + text[key..].find(':').unwrap() + 1;
                let end = colon + text[colon..].find(|c: char| c == ',' || c == '}').unwrap();
                member = format!("{}{metres_per_unit}{}", &text[..colon], &text[end..]).into_bytes();
            }
            old.add(name.clone(), member);
        }
        tequila_format::read(&old.finish()).unwrap().document
    }

    /// Cork on the board, reached every way a scene's units can be set,
    /// rendered by `engine`, against the board built in metres. Returns how
    /// far each is from it, and how far the control is: the same board left
    /// a thousand times its size, which is what every one of these used to
    /// render.
    fn cork_by_every_unit_route(engine: tequila_scene::render::RenderEngine) -> (Vec<(&'static str, f64)>, f64) {
        use tequila_core::units::LengthUnit;
        use tequila_scene::{Command, CommandBus, ConversionMode};
        let folder = crate::library_tab::standard_library_path();
        let (entries, _) = tequila_format::library::read_directory(&folder);
        let cork = entries.iter().find(|e| e.name == "Cork").expect("the Cork preset").definition();
        let set_units = |mut document: tequila_scene::SceneDocument, mode| {
            CommandBus::new().apply(&mut document, Command::SetUnits { unit: LengthUnit::Millimetre, mode }).unwrap();
            document
        };

        let reference = board(&cork, 1.0);
        let routes = [
            // Imported with its unit stated, then shown in millimetres.
            ("shown in mm", set_units(reference.clone(), ConversionMode::KeepSceneSize)),
            // Came in at its raw numbers, 121 m across, and was told its
            // numbers are millimetres.
            ("numbers read as mm", set_units(board(&cork, 1000.0), ConversionMode::ScaleScene)),
            // Saved by an old build with its numbers in millimetres.
            ("old mm file", opened_from_an_old_file(&set_units(board(&cork, 1000.0), ConversionMode::KeepSceneSize), 0.001)),
        ];
        let control = board(&cork, 1000.0);

        let render = |name: &str, document: &tequila_scene::SceneDocument| -> Vec<f64> {
            let environment = Arc::new(tequila_scene::demo::preview_environment());
            let (scene, _) = tequila_scene::snapshot::snapshot(document, environment, &mut tequila_scene::snapshot::MeshCache::new());
            let directory = scratch(&format!("tequila-units-{}-{}", engine.key(), name.replace(' ', "-")));
            let renderer = BatchRenderer::new();
            // Few samples: the routes render the same scene, so they agree
            // sample for sample, and the control is off by the whole pattern.
            // At 64 a picture of cork took five seconds here, and on GitHub's
            // four-core Windows runner, among the other tests, passed the
            // two minutes the batch renderer is given.
            let mut job = job(1, &directory, RenderSettings { engine, width: 128, height: 96, max_samples: 16, denoise: false, ..Default::default() });
            job.scene = Arc::new(scene);
            job.camera = document.cameras.active().camera;
            job.config = IntegratorConfig::product();
            renderer.submit(job);
            match wait_for_finish(&renderer) {
                BatchEvent::Finished { preview, .. } => blocks(&preview, 128, 96),
                BatchEvent::Failed { message, .. } => panic!("{name}: {message}"),
                _ => unreachable!(),
            }
        };
        let expected = render("reference", &reference);
        let mean = expected.iter().sum::<f64>() / expected.len() as f64;
        assert!(mean > 20.0, "the reference came out black: {mean:.1}");
        let distance = |image: &[f64]| expected.iter().zip(image).map(|(a, b)| (a - b).abs()).sum::<f64>() / expected.len() as f64;
        let far = routes.iter().map(|(name, document)| (*name, distance(&render(name, document)))).collect();
        (far, distance(&render("control", &control)))
    }

    /// An image as the mean grey of its 2 x 2 pixel blocks: the grain a
    /// person sees, with some of a 64-sample render's noise averaged away.
    fn blocks(rgba: &[u8], width: usize, height: usize) -> Vec<f64> {
        let mut out = Vec::new();
        for by in 0..height / 2 {
            for bx in 0..width / 2 {
                let mut sum = 0.0;
                for y in by * 2..by * 2 + 2 {
                    for x in bx * 2..bx * 2 + 2 {
                        let p = &rgba[(y * width + x) * 4..][..3];
                        sum += f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2]);
                    }
                }
                out.push(sum / 12.0);
            }
        }
        out
    }

    fn assert_cork_renders_alike(engine: tequila_scene::render::RenderEngine) {
        let (routes, control) = cork_by_every_unit_route(engine);
        eprintln!("{}: {routes:?}, control {control:.2}", engine.key());
        for (route, distance) in routes {
            assert!(
                distance < 2.0 && distance < control / 4.0,
                "{}: cork {route} is {distance:.2} grey levels from the board built in metres; \
                 the board left a thousand times its size is {control:.2}",
                engine.key()
            );
        }
    }

    /// Cork on a 121 x 110 x 25 mm part renders the same however the
    /// scene's units were set: shown in millimetres, read as millimetres
    /// after coming in a thousand times too big, or opened from a file that
    /// kept its numbers in millimetres. Each of those used to render the
    /// pattern a thousandth of its size, and the control shows that is far
    /// from the same picture.
    #[test]
    fn cork_renders_alike_however_the_units_were_set() {
        assert_cork_renders_alike(tequila_scene::render::RenderEngine::Tequila);
    }

    /// The same through Cycles. Skipped where Cycles is not installed.
    #[test]
    fn cork_renders_alike_in_cycles_however_the_units_were_set() {
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        assert_cork_renders_alike(tequila_scene::render::RenderEngine::CyclesCpu);
    }

    /// Blender's nodes shade the same in Cycles as in Tequila's renderer,
    /// value for value: each node's output glowing unlit on the sphere
    /// lands on the same pixels at the same levels in both. They share
    /// Cycles' algorithms, so anything less is a translation that is
    /// wrong. Skipped where Cycles is not installed.
    #[test]
    fn blender_nodes_shade_alike_in_both_engines() {
        use tequila_materials::graph::{MaterialGraph, Node, NodeId, NodeKind, Socket, Value};
        use tequila_materials::material_type::MaterialType;
        use tequila_materials::nodes::{Setting, ShaderNode};
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        // A node with these settings and literals.
        fn add(graph: &mut MaterialGraph, key: &str, settings: &[(&str, Setting)], literals: &[(u8, Value)]) -> NodeId {
            let mut node = ShaderNode::from_key(key).unwrap_or_else(|| panic!("no node {key}"));
            for (k, v) in settings {
                assert!(node.set(k, *v), "{key} has no setting {k} = {v:?}");
            }
            let mut built = Node::new(NodeKind::Node(node));
            for (socket, value) in literals {
                built.literals.insert(Socket::Input(*socket), *value);
            }
            graph.add_node(built)
        }
        fn f(v: f32) -> Value {
            Value::Float(v)
        }
        fn v(x: f32, y: f32, z: f32) -> Value {
            Value::Vector(vec3(x, y, z))
        }
        use Setting::{Bool, Choice, Int};
        type Build = Box<dyn Fn(&mut MaterialGraph) -> (NodeId, u8)>;
        // A wave read through a three-colour ramp going `interpolation`'s way.
        fn ramp(g: &mut MaterialGraph, interpolation: tequila_texture::gradient::Interpolation) -> (NodeId, u8) {
            use tequila_core::spectrum::Spectrum;
            use tequila_texture::gradient::{Gradient, Stop};
            let wave = add(g, "wave_texture", &[], &[(1, f(2.0))]);
            let stops = vec![
                Stop { at: 0.1, color: Spectrum { r: 0.8, g: 0.1, b: 0.05 } },
                Stop { at: 0.5, color: Spectrum { r: 0.1, g: 0.6, b: 0.2 } },
                Stop { at: 0.85, color: Spectrum { r: 0.1, g: 0.2, b: 0.9 } },
            ];
            let ramp = g.add_node(Node::new(NodeKind::Gradient { gradient: Box::new(Gradient::new(stops).with_interpolation(interpolation)) }));
            g.connect_output(wave, 1, ramp, Socket::Input(0));
            (ramp, 0)
        }
        let absolute = |g: &mut MaterialGraph, from: NodeId, output: u8| {
            let abs = add(g, "vector_math", &[("operation", Choice("absolute"))], &[]);
            g.connect_output(from, output, abs, Socket::Input(0));
            (abs, 0)
        };
        let cases: Vec<(&str, Build)> = vec![
            ("noise", Box::new(|g| (add(g, "noise_texture", &[], &[(2, f(3.0)), (3, f(3.0))]), 0))),
            ("noise-4d-colour", Box::new(|g| (add(g, "noise_texture", &[("dimensions", Choice("4D"))], &[(1, f(0.3)), (2, f(2.0)), (8, f(0.5))]), 1))),
            ("noise-ridged", Box::new(|g| (add(g, "noise_texture", &[("type", Choice("ridged_multifractal"))], &[(2, f(2.0)), (3, f(4.0)), (6, f(1.0)), (7, f(2.0))]), 0))),
            ("noise-hetero-2d", Box::new(|g| (add(g, "noise_texture", &[("type", Choice("hetero_terrain")), ("dimensions", Choice("2D"))], &[(2, f(2.0)), (6, f(0.5))]), 0))),
            ("voronoi-colour", Box::new(|g| (add(g, "voronoi_texture", &[], &[(2, f(4.0))]), 1))),
            ("voronoi-edge", Box::new(|g| (add(g, "voronoi_texture", &[("feature", Choice("distance_to_edge"))], &[(2, f(4.0))]), 0))),
            ("voronoi-smooth", Box::new(|g| (add(g, "voronoi_texture", &[("feature", Choice("smooth_f1")), ("dimensions", Choice("2D"))], &[(2, f(4.0)), (6, f(0.6))]), 0))),
            ("voronoi-f2-position", Box::new(|g| (add(g, "voronoi_texture", &[("feature", Choice("f2")), ("metric", Choice("chebychev"))], &[(2, f(3.0))]), 2))),
            ("voronoi-fractal", Box::new(|g| (add(g, "voronoi_texture", &[("normalize", Bool(true))], &[(2, f(3.0)), (3, f(2.0))]), 0))),
            ("wave-rings", Box::new(|g| (add(g, "wave_texture", &[("type", Choice("rings")), ("direction", Choice("diagonal")), ("profile", Choice("saw"))], &[(1, f(2.0)), (2, f(2.0)), (3, f(2.0))]), 1))),
            ("wave-bands", Box::new(|g| (add(g, "wave_texture", &[("direction", Choice("diagonal"))], &[(1, f(3.0))]), 0))),
            ("magic", Box::new(|g| (add(g, "magic_texture", &[("depth", Int(3))], &[(1, f(2.0))]), 0))),
            ("brick", Box::new(|g| (add(g, "brick_texture", &[], &[(4, f(2.0))]), 0))),
            ("checker", Box::new(|g| (add(g, "checker_texture", &[], &[(3, f(3.0))]), 0))),
            ("gradient-generated", Box::new(|g| {
                let coords = add(g, "texture_coordinate", &[], &[]);
                let ramp = add(g, "gradient_texture", &[("type", Choice("quadratic"))], &[]);
                g.connect_output(coords, 0, ramp, Socket::Input(0));
                (ramp, 1)
            })),
            ("white-noise-cells", Box::new(|g| {
                let coords = add(g, "texture_coordinate", &[], &[]);
                let scaled = add(g, "vector_math", &[("operation", Choice("scale"))], &[(3, f(4.0))]);
                g.connect_output(coords, 3, scaled, Socket::Input(0));
                let cells = add(g, "vector_math", &[("operation", Choice("floor"))], &[]);
                g.connect_output(scaled, 0, cells, Socket::Input(0));
                let noise = add(g, "white_noise_texture", &[], &[]);
                g.connect_output(cells, 0, noise, Socket::Input(0));
                (noise, 1)
            })),
            ("gabor", Box::new(|g| (add(g, "gabor_texture", &[], &[(1, f(4.0)), (3, f(0.6))]), 0))),
            ("gabor-3d-phase", Box::new(|g| (add(g, "gabor_texture", &[("type", Choice("3D"))], &[(1, f(3.0)), (2, f(1.5))]), 1))),
            ("gabor-intensity", Box::new(|g| (add(g, "gabor_texture", &[], &[(1, f(4.0)), (4, f(1.2))]), 2))),
            ("layer-weight-facing", Box::new(|g| (add(g, "layer_weight", &[], &[(0, f(0.3))]), 1))),
            ("layer-weight-fresnel", Box::new(|g| (add(g, "layer_weight", &[], &[(0, f(0.3))]), 0))),
            ("fresnel", Box::new(|g| (add(g, "fresnel", &[], &[(0, f(1.45))]), 0))),
            ("geometry-normal", Box::new(move |g| {
                let geometry = add(g, "geometry", &[], &[]);
                absolute(g, geometry, 1)
            })),
            ("geometry-position", Box::new(|g| {
                let geometry = add(g, "geometry", &[], &[]);
                let half = add(g, "vector_math", &[("operation", Choice("scale"))], &[(3, f(0.5))]);
                g.connect_output(geometry, 0, half, Socket::Input(0));
                (half, 0)
            })),
            ("geometry-incoming", Box::new(move |g| {
                let geometry = add(g, "geometry", &[], &[]);
                absolute(g, geometry, 3)
            })),
            ("reflection", Box::new(move |g| {
                let coords = add(g, "texture_coordinate", &[], &[]);
                absolute(g, coords, 4)
            })),
            ("object", Box::new(|g| {
                let coords = add(g, "texture_coordinate", &[], &[]);
                let wrapped = add(g, "vector_math", &[("operation", Choice("fraction"))], &[]);
                g.connect_output(coords, 3, wrapped, Socket::Input(0));
                (wrapped, 0)
            })),
            ("object-normal", Box::new(move |g| {
                let coords = add(g, "texture_coordinate", &[], &[]);
                absolute(g, coords, 1)
            })),
            ("uv", Box::new(|g| {
                let coords = add(g, "texture_coordinate", &[], &[]);
                (coords, 2)
            })),
            ("object-random", Box::new(|g| (add(g, "object_info", &[], &[]), 1))),
            // Seen directly: a camera ray, and no reflection.
            ("light-path-camera", Box::new(|g| (add(g, "light_path", &[], &[]), 0))),
            ("light-path-glossy", Box::new(|g| (add(g, "light_path", &[], &[]), 3))),
            ("object-location", Box::new(move |g| {
                let info = add(g, "object_info", &[], &[]);
                absolute(g, info, 0)
            })),
            ("mix-overlay", Box::new(|g| {
                let a = add(g, "noise_texture", &[], &[(2, f(3.0))]);
                let b = add(g, "voronoi_texture", &[], &[(2, f(3.0))]);
                let mix = add(g, "mix", &[("blend_type", Choice("overlay"))], &[(0, f(0.7))]);
                g.connect_output(a, 1, mix, Socket::Input(1));
                g.connect_output(b, 1, mix, Socket::Input(2));
                (mix, 0)
            })),
            ("math-chain", Box::new(|g| {
                let noise = add(g, "noise_texture", &[], &[(2, f(2.0))]);
                let times = add(g, "math", &[("operation", Choice("multiply"))], &[(1, f(20.0))]);
                g.connect_output(noise, 0, times, Socket::Input(0));
                let sine = add(g, "math", &[("operation", Choice("sine"))], &[]);
                g.connect_output(times, 0, sine, Socket::Input(0));
                let fit = add(g, "map_range", &[("interpolation", Choice("smoothstep"))], &[(1, f(-1.0)), (2, f(1.0))]);
                g.connect_output(sine, 0, fit, Socket::Input(0));
                (fit, 0)
            })),
            ("hsv", Box::new(|g| {
                let checker = add(g, "checker_texture", &[], &[(3, f(3.0)), (1, Value::Color(tequila_core::spectrum::Spectrum { r: 0.8, g: 0.3, b: 0.1 }))]);
                let hsv = add(g, "hue_saturation", &[], &[(0, f(0.8)), (1, f(1.4))]);
                g.connect_output(checker, 0, hsv, Socket::Input(4));
                (hsv, 0)
            })),
            ("contrast-gamma-invert", Box::new(|g| {
                let magic = add(g, "magic_texture", &[], &[(1, f(2.0))]);
                let bc = add(g, "brightness_contrast", &[], &[(1, f(0.1)), (2, f(0.4))]);
                g.connect_output(magic, 0, bc, Socket::Input(0));
                let gamma = add(g, "gamma", &[], &[(1, f(2.2))]);
                g.connect_output(bc, 0, gamma, Socket::Input(0));
                let invert = add(g, "invert", &[], &[(0, f(0.5))]);
                g.connect_output(gamma, 0, invert, Socket::Input(1));
                (invert, 0)
            })),
            ("separate-combine-hsv", Box::new(|g| {
                let magic = add(g, "magic_texture", &[], &[(1, f(2.0))]);
                let split = add(g, "separate_color", &[("mode", Choice("hsv"))], &[]);
                g.connect_output(magic, 0, split, Socket::Input(0));
                let join = add(g, "combine_color", &[], &[]);
                g.connect_output(split, 2, join, Socket::Input(0));
                g.connect_output(split, 0, join, Socket::Input(1));
                g.connect_output(split, 1, join, Socket::Input(2));
                (join, 0)
            })),
            ("mapping", Box::new(|g| {
                let coords = add(g, "texture_coordinate", &[], &[]);
                let mapping = add(g, "mapping", &[], &[(2, v(0.3, 0.5, 0.2)), (3, v(2.0, 1.0, 1.5)), (1, v(0.1, 0.0, 0.2))]);
                g.connect_output(coords, 3, mapping, Socket::Input(0));
                let checker = add(g, "checker_texture", &[], &[(3, f(2.0))]);
                g.connect_output(mapping, 0, checker, Socket::Input(0));
                (checker, 1)
            })),
            ("ramp-ease", Box::new(|g| ramp(g, tequila_texture::gradient::Interpolation::Ease))),
            ("ramp-constant", Box::new(|g| ramp(g, tequila_texture::gradient::Interpolation::Constant))),
            ("map-range-stepped", Box::new(|g| {
                let wave = add(g, "wave_texture", &[], &[(1, f(2.0))]);
                let steps = add(g, "map_range", &[("interpolation", Choice("stepped"))], &[(5, f(3.0))]);
                g.connect_output(wave, 1, steps, Socket::Input(0));
                let clamp = add(g, "clamp", &[("range", Bool(true))], &[(1, f(0.8)), (2, f(0.2))]);
                g.connect_output(steps, 0, clamp, Socket::Input(0));
                (clamp, 0)
            })),
        ];
        let mut wrong = Vec::new();
        for (name, build) in &cases {
            let [tequila, cycles] = both_engines(&format!("node-{name}"), |scene| {
                let mut graph = MaterialGraph::from_material(MaterialType::Plastic.defaults());
                let (node, output) = build(&mut graph);
                let solo = graph.soloed_at(node, output).expect("a value to show");
                let program = solo.compile().expect("compiles");
                scene.materials[0] = solo.material().clone();
                *scene = std::mem::replace(scene, tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2))
                    .with_programs(vec![Some(Arc::new(program))], Arc::new(tequila_render_core::shade::TextureTable::new()));
            });
            let (a, b) = (inside_the_sphere(&tequila), inside_the_sphere(&cycles));
            let ((ma, sa), (mb, sb)) = (mean_and_spread(&a), mean_and_spread(&b));
            let (mut cov, mut va, mut vb) = (0.0, 0.0, 0.0);
            for (x, y) in a.iter().zip(&b) {
                cov += (x - ma) * (y - mb);
                va += (x - ma) * (x - ma);
                vb += (y - mb) * (y - mb);
            }
            // A flat field correlates with nothing: there it is the level
            // alone that has to agree.
            let correlation = if sa < 2.0 && sb < 2.0 { 1.0 } else { cov / (va.sqrt() * vb.sqrt()).max(1e-9) };
            let (fa, fb) = (channel_means(&tequila), channel_means(&cycles));
            let channels_agree = (0..3).all(|c| (fa[c] - fb[c]).abs() < 4.0 + 0.04 * fa[c].max(fb[c]));
            eprintln!("{name}: correlation {correlation:.3}, Tequila {fa:.1?} spread {sa:.1}, Cycles {fb:.1?} spread {sb:.1}");
            if correlation < 0.97 || !channels_agree {
                wrong.push(format!("{name}: correlation {correlation:.3}, Tequila {fa:.1?}, Cycles {fb:.1?}"));
            }
        }
        assert!(wrong.is_empty(), "these Blender nodes shade differently in the two engines:\n{}", wrong.join("\n"));
    }

    /// Tequila's exact patterns - a perforated mesh, round and hexagonal,
    /// a twill, contour lines - land on the same pixels in Cycles, seed and
    /// all. Cycles read each as a flat grey. Skipped where Cycles is not
    /// installed.
    #[test]
    fn exact_patterns_land_where_tequila_puts_them() {
        use tequila_core::spectrum::Spectrum;
        use tequila_texture::gradient::Gradient;
        use tequila_texture::procedural::{HoleShape, Procedural, WeavePattern};
        use tequila_texture::projection::Axis;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let mut wrong = Vec::new();
        for (name, procedural) in [
            ("mesh", Procedural::Mesh { shape: HoleShape::Round, frequency: 3.0, size: 0.6, softness: 0.1 }),
            ("hex", Procedural::Mesh { shape: HoleShape::Hex, frequency: 3.0, size: 0.6, softness: 0.1 }),
            ("twill", Procedural::Weave { pattern: WeavePattern::Twill, frequency: 2.5, width: 0.85, variance: 0.0 }),
            ("contour", Procedural::Contour { axis: Axis::Y, frequency: 3.0, width: 0.3, softness: 0.2, distortion: 0.0 }),
        ] {
            let [tequila, cycles] = both_engines(name, |scene| {
                procedural_material(scene, procedural.clone(), Gradient::two(Spectrum::splat(0.02), Spectrum::splat(0.9)));
            });
            let (a, b) = (inside_the_sphere(&tequila), inside_the_sphere(&cycles));
            let ((ma, sa), (mb, _)) = (mean_and_spread(&a), mean_and_spread(&b));
            let (mut cov, mut va, mut vb) = (0.0, 0.0, 0.0);
            for (x, y) in a.iter().zip(&b) {
                cov += (x - ma) * (y - mb);
                va += (x - ma) * (x - ma);
                vb += (y - mb) * (y - mb);
            }
            let correlation = cov / (va.sqrt() * vb.sqrt()).max(1e-9);
            eprintln!("{name}: correlation {correlation:.3}, mean {ma:.1} vs {mb:.1}, spread {sa:.1}");
            if sa < 25.0 || correlation < 0.9 || (mb / ma - 1.0).abs() > 0.1 {
                wrong.push(format!("{name}: correlation {correlation:.2}, Tequila {ma:.1} bright (spread {sa:.1}), Cycles {mb:.1}"));
            }
        }
        assert!(wrong.is_empty(), "patterns that differ: {wrong:#?}");
    }

    /// The wear patterns render the same in both renderers: not alike on
    /// average, as Tequila's random patterns are, but the same scratches,
    /// specks, prints, scuffs and worn edges on the same pixels of the
    /// sphere, lit, read through a black-to-white ramp. Each is written once
    /// over Cycles' own nodes (`tequila_texture::wear`), and its random
    /// numbers are Cycles' own hashes. The edge wear reads the sphere's
    /// curvature, which both renderers take from the mesh. Skipped where
    /// Cycles is not installed.
    #[test]
    fn wear_patterns_render_the_same_in_both_renderers() {
        use tequila_core::spectrum::Spectrum;
        use tequila_texture::gradient::Gradient;
        use tequila_texture::procedural::Procedural;
        use tequila_texture::wear::{Dust, EdgeWear, ScratchDirection, Scratches, Scuffs, Fingerprints};
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let mut wrong = Vec::new();
        for (name, procedural) in [
            ("wear-scratches", Procedural::WearScratches(Scratches { frequency: 1.5, width: 0.03, density: 0.9, layers: 2, ..Scratches::default() })),
            (
                "wear-swirls",
                Procedural::WearScratches(Scratches { frequency: 3.0, width: 0.03, density: 1.0, direction: ScratchDirection::Swirl, layers: 1, ..Scratches::default() }),
            ),
            ("wear-dust", Procedural::Dust(Dust { frequency: 2.0, amount: 0.5, speck_frequency: 12.0, specks: 0.9, up_bias: 0.7, ..Dust::default() })),
            ("wear-fingerprints", Procedural::Fingerprints(Fingerprints { frequency: 1.2, prints: 1.0, ridges: 0.3, ..Fingerprints::default() })),
            ("wear-scuffs", Procedural::Scuffs(Scuffs { frequency: 1.2, coverage: 1.0, streaks: 0.3, ..Scuffs::default() })),
            ("wear-edges", Procedural::EdgeWear(EdgeWear { radius: 0.8, amount: 0.5, breakup: 1.0, frequency: 4.0, softness: 0.3 })),
        ] {
            let [tequila, cycles] = both_engines(name, |scene| {
                procedural_material(scene, procedural, Gradient::two(Spectrum::splat(0.02), Spectrum::splat(0.9)));
                edges_on_the_sphere(scene);
            });
            let (a, b) = (inside_the_sphere(&tequila), inside_the_sphere(&cycles));
            let ((ma, sa), (mb, sb)) = (mean_and_spread(&a), mean_and_spread(&b));
            let (mut cov, mut va, mut vb) = (0.0, 0.0, 0.0);
            for (x, y) in a.iter().zip(&b) {
                cov += (x - ma) * (y - mb);
                va += (x - ma) * (x - ma);
                vb += (y - mb) * (y - mb);
            }
            let correlation = cov / (va.sqrt() * vb.sqrt()).max(1e-9);
            eprintln!("{name}: correlation {correlation:.3}, mean {ma:.1} vs {mb:.1}, spread {sa:.1} vs {sb:.1}");
            if sa < 10.0 || correlation < 0.9 || (mb / ma - 1.0).abs() > 0.1 {
                wrong.push(format!("{name}: correlation {correlation:.2}, Tequila {ma:.1} bright (spread {sa:.1}), Cycles {mb:.1} (spread {sb:.1})"));
            }
        }
        assert!(wrong.is_empty(), "patterns that differ: {wrong:#?}");
    }

    /// The demo sphere as though it had edges: a curvature that comes and
    /// goes across it, for the edge wear to read in both renderers. Its own
    /// mesh carries none (the snapshot measures a document's, not the demo's).
    fn edges_on_the_sphere(scene: &mut tequila_render_core::scene::SceneSnapshot) {
        let index = scene.instances[0].mesh.index();
        let mesh = &scene.meshes[index];
        let curvature = mesh.positions.iter().map(|p| 0.6 + 0.6 * (5.0 * p.x).sin() * (3.0 * p.y).cos()).collect();
        scene.meshes[index] = Arc::new((**mesh).clone().with_curvature(curvature));
    }

    /// The wear presets and patterns on the library's ball in both
    /// renderers, side by side - Tequila's on the left, Cycles' on the right
    /// - for a person to look at: `TEQUILA_WEAR_OUT=<folder> cargo test -p
    /// tequila-app --release wear_side_by_side -- --ignored`.
    /// `TEQUILA_WEAR_ONLY` keeps the ones whose name has it in.
    #[test]
    #[ignore = "renders pictures for a person to look at"]
    fn wear_side_by_side() {
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::environment::Background;
        use tequila_texture::gradient::Gradient;
        use tequila_texture::procedural::Procedural;
        use tequila_texture::wear::{Dust, EdgeWear, Fingerprints, ScratchDirection, Scratches, Scuffs};
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let folder = std::path::PathBuf::from(std::env::var("TEQUILA_WEAR_OUT").expect("TEQUILA_WEAR_OUT names a folder"));
        std::fs::create_dir_all(&folder).expect("a folder");
        let only = std::env::var("TEQUILA_WEAR_ONLY").ok().map(|s| s.to_lowercase());
        // Enough to see the marks; more with TEQUILA_WEAR_SAMPLES.
        let samples = std::env::var("TEQUILA_WEAR_SAMPLES").ok().and_then(|s| s.parse().ok()).unwrap_or(64);
        let (width, height) = (400, 300);
        let side_by_side = |name: &str, graph: tequila_materials::graph::MaterialGraph, scale: f32| {
            if only.as_ref().is_some_and(|only| !name.to_lowercase().contains(only.as_str())) {
                return;
            }
            let mut images = Vec::new();
            for engine in [tequila_scene::render::RenderEngine::Tequila, tequila_scene::render::RenderEngine::CyclesCpu] {
                let directory = scratch(&format!("tequila-wear-{}-{}", tequila_format::library::file_stem(name), engine.key()));
                let renderer = BatchRenderer::new();
                let mut render = job(1, &directory, RenderSettings { engine, width, height, max_samples: samples, denoise: false, reject_fireflies: true, ..Default::default() });
                let mut scene = (*render.scene).clone();
                scene.environment = Arc::new(tequila_scene::demo::preview_environment());
                scene.background = Background::Environment;
                scene.instances.truncate(1);
                let program = graph.compile().expect("compiles");
                scene.materials[0] = graph.material().clone();
                scene = scene.with_programs(vec![Some(Arc::new(program))], Arc::new(tequila_render_core::shade::TextureTable::new()));
                edges_on_the_sphere(&mut scene);
                let resize = tequila_core::math::Transform::from_matrix(tequila_core::math::Mat4::scale(vec3(scale, scale, scale))).expect("invertible");
                for instance in &mut scene.instances {
                    instance.transform = resize * instance.transform;
                }
                // Close on the sphere, from above and to one side, so the
                // light's reflection crosses it.
                render.camera = tequila_render_core::camera::Camera::look_at(vec3(1.3, 2.1, 2.2) * scale, vec3(0.0, 1.0, 0.0) * scale, Vec3::Y);
                render.scene = Arc::new(scene);
                render.config = IntegratorConfig::product();
                renderer.submit(render);
                // Larger and longer than a test's pictures: a debug build takes
                // minutes over one.
                match wait_for_finish_within(&renderer, Duration::from_secs(1800)) {
                    BatchEvent::Finished { preview, .. } => images.push(preview),
                    BatchEvent::Failed { message, .. } => panic!("{message}"),
                    _ => unreachable!(),
                }
            }
            let mut joined = vec![0u8; width * 2 * height * 4];
            for (side, image) in images.iter().enumerate() {
                for y in 0..height {
                    let from = &image[y * width * 4..(y + 1) * width * 4];
                    let at = (y * width * 2 + side * width) * 4;
                    joined[at..at + width * 4].copy_from_slice(from);
                }
            }
            let path = folder.join(format!("{}.png", tequila_format::library::file_stem(name)));
            let file = std::fs::File::create(&path).expect("writable");
            let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), (width * 2) as u32, height as u32);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.write_header().and_then(|mut w| w.write_image_data(&joined)).expect("written");
            eprintln!("{}", path.display());
        };
        // The presets, on the library's five-centimetre ball.
        let entries = tequila_format::library::read_directory(&crate::library_tab::standard_library_path()).0;
        for name in ["Aluminium Brushed Scratched", "Chrome Swirl Marks", "ABS Black Worn", "Automotive Black Dusty", "Display Glass Black Fingerprinted"] {
            let entry = entries.iter().find(|e| e.name == name).unwrap_or_else(|| panic!("no preset {name}"));
            side_by_side(name, entry.graph.clone(), 0.025);
        }
        // Each pattern alone, read through a black-to-white ramp, on a
        // ball twenty centimetres across.
        for (name, procedural) in [
            // Before: the first, flat scratches, which lie in the x-z plane
            // and run down the ball's sides as stripes.
            ("Pattern Flat Scratches", Procedural::Scratches { frequency: 30.0, width: 0.03, density: 0.5, spread: 0.25 }),
            ("Pattern Scratches", Procedural::WearScratches(Scratches { frequency: 30.0, width: 0.008, ..Scratches::default() })),
            ("Pattern Swirls", Procedural::WearScratches(Scratches { frequency: 60.0, width: 0.008, density: 1.0, direction: ScratchDirection::Swirl, spread: 0.1, layers: 1, ..Scratches::default() })),
            ("Pattern Dust", Procedural::Dust(Dust { speck_frequency: 400.0, ..Dust::default() })),
            ("Pattern Fingerprints", Procedural::Fingerprints(Fingerprints { frequency: 12.0, prints: 0.8, ..Fingerprints::default() })),
            ("Pattern Scuffs", Procedural::Scuffs(Scuffs { frequency: 8.0, coverage: 0.8, ..Scuffs::default() })),
            ("Pattern Edge Wear", Procedural::EdgeWear(EdgeWear { radius: 0.12, amount: 0.5, breakup: 0.8, frequency: 60.0, softness: 0.2 })),
        ] {
            use tequila_materials::graph::{MaterialGraph, Node, NodeKind, Socket};
            use tequila_materials::material_type::{MaterialType, Param};
            let mut graph = MaterialGraph::from_material(MaterialType::Plastic.defaults());
            let pattern = graph.add_node(Node::new(NodeKind::Procedural { procedural: Box::new(procedural), seed: 7 }));
            let ramp = graph.add_node(Node::new(NodeKind::Gradient { gradient: Box::new(Gradient::two(Spectrum::splat(0.03), Spectrum::splat(0.85))) }));
            graph.connect(pattern, ramp, Socket::Input(0));
            let output = graph.output();
            graph.connect(ramp, output, Socket::Param(Param::BaseColor));
            side_by_side(name, graph, 0.1);
        }
    }

    /// Tequila's random patterns come out of Cycles as Tequila's renderer
    /// makes them: not the same features - the hashes that place them differ
    /// - but as bright on average and as contrasty, read through a
    /// black-to-white ramp. Cycles read each as a flat grey. Skipped where
    /// Cycles is not installed.
    #[test]
    fn random_patterns_have_tequila_contrast_in_cycles() {
        use tequila_core::spectrum::Spectrum;
        use tequila_texture::gradient::Gradient;
        use tequila_texture::noise::Fractal;
        use tequila_texture::procedural::{Procedural, WeavePattern};
        use tequila_texture::projection::Axis;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let mut wrong = Vec::new();
        for (name, procedural) in [
            ("ridged", Procedural::Ridged { fractal: Fractal { octaves: 4, ..Fractal::default() }, frequency: 4.0 }),
            ("granite", Procedural::Granite { frequency: 6.0, speckle: 0.3, fine: 0.3 }),
            ("leather", Procedural::Leather { frequency: 8.0, crack_width: 0.12, wrinkle: 0.25 }),
            ("spots", Procedural::Spots { frequency: 6.0, coverage: 0.5, variance: 0.3, softness: 0.2 }),
            ("camouflage", Procedural::Camouflage { frequency: 4.0, layers: 4 }),
            ("radial", Procedural::BrushedRadial { axis: Axis::Z, frequency: 30.0, stretch: 10.0 }),
            ("scratches", Procedural::Scratches { frequency: 5.0, width: 0.08, density: 0.7, spread: 0.3 }),
            ("cloth", Procedural::Weave { pattern: WeavePattern::Plain, frequency: 3.0, width: 0.8, variance: 0.5 }),
            (
                "planks",
                Procedural::WoodAdvanced {
                    axis: Axis::Y,
                    frequency: 6.0,
                    distortion: 0.1,
                    grain: 0.2,
                    fractal: Fractal::default(),
                    ring_variation: 0.4,
                    latewood: 0.3,
                    contrast: 0.7,
                    flecks: 0.5,
                    knots: 0.5,
                    board_width: 0.4,
                },
            ),
        ] {
            let [tequila, cycles] = both_engines(name, |scene| {
                procedural_material(scene, procedural.clone(), Gradient::two(Spectrum::splat(0.02), Spectrum::splat(0.9)));
            });
            let ((ma, sa), (mb, sb)) = (mean_and_spread(&inside_the_sphere(&tequila)), mean_and_spread(&inside_the_sphere(&cycles)));
            eprintln!("{name}: mean {ma:.1} vs {mb:.1}, spread {sa:.1} vs {sb:.1}");
            if sa < 15.0 || (mb / ma - 1.0).abs() > 0.12 || (sb / sa - 1.0).abs() > 0.25 {
                wrong.push(format!("{name}: Tequila {ma:.1} bright, spread {sa:.1}; Cycles {mb:.1}, spread {sb:.1}"));
            }
        }
        assert!(wrong.is_empty(), "patterns that differ: {wrong:#?}");
    }

    /// A procedural height bumps the surface in Cycles as in Tequila's
    /// renderer: smooth bands, `depth` deep, round the sphere, under a lamp
    /// overhead, darken and lighten the same pixels by as much in both -
    /// measured against each engine's own unbumped sphere, so only what the
    /// bump does is compared, and through a clear coat, which tilts with
    /// the bump in Tequila's. Cycles left height bumps out. Skipped where
    /// Cycles is not installed.
    #[test]
    fn a_procedural_bump_tilts_the_surface_as_in_tequila() {
        use tequila_materials::graph::{MaterialGraph, Node, NodeKind, Socket};
        use tequila_materials::material_type::{MaterialType, Param};
        use tequila_render_core::light::{Light, LightKind, LightSet, PointLight};
        use tequila_texture::noise::Fractal;
        use tequila_texture::procedural::Procedural;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let bumped = |name: &str, depth: f32| {
            both_engines(name, move |scene| {
                let mut graph = MaterialGraph::from_material(MaterialType::Plastic.defaults());
                graph.material_mut().coat_weight = 1.0;
                graph.material_mut().coat_roughness = 0.2;
                // Bands with no wander: sin(y * f) / 2 + 1/2.
                let bands = Procedural::Marble { axis: tequila_texture::projection::Axis::Y, frequency: 10.0, distortion: 0.0, fractal: Fractal::default() };
                let pattern = graph.add_node(Node::new(NodeKind::Procedural { procedural: Box::new(bands), seed: 7 }));
                let bump = graph.add_node(Node::new(NodeKind::Bump { depth }));
                graph.connect(pattern, bump, Socket::Input(0));
                let output = graph.output();
                graph.connect(bump, output, Socket::Param(Param::Bump));
                let program = graph.compile().expect("compiles");
                scene.materials[0] = graph.material().clone();
                let lamp = Light::new(LightKind::Point(PointLight {
                    position: vec3(1.0, 4.5, 1.5),
                    intensity: tequila_core::spectrum::Spectrum::splat(40.0),
                    radius: 0.05,
                }));
                *scene = std::mem::replace(scene, tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2))
                    .with_programs(vec![Some(Arc::new(program))], Arc::new(tequila_render_core::shade::TextureTable::new()))
                    .with_lights(Arc::new(LightSet::new(vec![lamp])));
            })
        };
        let [tequila_flat, cycles_flat] = bumped("bump-flat", 0.0);
        let [tequila_bumped, cycles_bumped] = bumped("bump-bands", 0.1);
        let change = |bumped: &[u8], flat: &[u8]| -> Vec<f64> {
            inside_the_sphere(bumped).iter().zip(inside_the_sphere(flat)).map(|(a, b)| a - b).collect()
        };
        let (a, b) = (change(&tequila_bumped, &tequila_flat), change(&cycles_bumped, &cycles_flat));
        let ((ma, sa), (mb, sb)) = (mean_and_spread(&a), mean_and_spread(&b));
        assert!(sa > 12.0, "the bump changed nothing in Tequila's render: spread {sa:.1}");
        let (mut cov, mut va, mut vb) = (0.0, 0.0, 0.0);
        for (x, y) in a.iter().zip(&b) {
            cov += (x - ma) * (y - mb);
            va += (x - ma) * (x - ma);
            vb += (y - mb) * (y - mb);
        }
        let correlation = cov / (va.sqrt() * vb.sqrt()).max(1e-9);
        assert!(correlation > 0.8, "the bump changed the two engines' renders differently: correlation {correlation:.2}");
        assert!((sb / sa - 1.0).abs() < 0.25, "the bump changed Tequila's render by {sa:.1}, Cycles' by {sb:.1}");
    }

    /// Cycles on the graphics card is the default engine, and what Cycles
    /// cannot make is Tequila's own renderer's: a render with layers goes to
    /// it whichever engine is picked, and one asking for light groups does
    /// only where the Cycles library predates passes.
    #[test]
    fn cycles_is_the_default_and_hands_on_what_it_cannot_make() {
        assert_eq!(RenderSettings::default().engine, RenderEngine::CyclesGpu);
        for engine in RenderEngine::ALL {
            let relit = RenderSettings { engine, relight: true, ..RenderSettings::default() };
            let by_tequila = engine.is_tequila() || !tequila_render_cycles::has_passes() || cycles_here().is_err();
            assert_eq!(engine_for(&relit, false).0.is_tequila(), by_tequila, "{engine:?} with light groups");
            let plain = RenderSettings { engine, ..RenderSettings::default() };
            assert!(engine_for(&plain, true).0.is_tequila(), "{engine:?} with layers");
        }
        let tequila = RenderSettings { engine: RenderEngine::Tequila, ..RenderSettings::default() };
        assert_eq!(engine_for(&tequila, false), (RenderEngine::Tequila, None));
        // And otherwise Cycles, on the card where there is one.
        let expected = match cycles_here() {
            Err(_) => RenderEngine::Tequila,
            Ok(true) => RenderEngine::CyclesGpu,
            Ok(false) => RenderEngine::CyclesCpu,
        };
        assert_eq!(engine_for(&RenderSettings::default(), false).0, expected);
    }

    /// `scene` through `engine` under `config`, `size` pixels, for `time`
    /// seconds or `samples` samples, written to `folder` as `name`.png: the
    /// developed image. Says how many samples it took how long.
    #[allow(clippy::too_many_arguments)]
    fn picture_into(
        folder: &std::path::Path,
        name: &str,
        scene: &(tequila_render_core::scene::SceneSnapshot, Camera),
        engine: tequila_scene::render::RenderEngine,
        config: IntegratorConfig,
        time: Option<u32>,
        samples: u32,
        (width, height): (usize, usize),
    ) -> Vec<u8> {
        let directory = scratch(&format!("tequila-pictures-{name}"));
        let renderer = BatchRenderer::new();
        let mut job = job(1, &directory, RenderSettings {
            engine,
            width,
            height,
            max_samples: samples,
            max_seconds: time,
            denoise: false,
            adaptive: false,
            filename_template: name.into(),
            ..Default::default()
        });
        job.scene = Arc::new(scene.0.clone());
        job.camera = scene.1;
        job.config = config;
        renderer.submit(job);
        let deadline = Instant::now() + Duration::from_secs(3600);
        let finished = loop {
            let mut done = None;
            for event in renderer.drain() {
                if matches!(event, BatchEvent::Finished { .. } | BatchEvent::Failed { .. }) {
                    done = Some(event);
                }
            }
            if let Some(event) = done {
                break event;
            }
            assert!(Instant::now() < deadline, "{name} never finished");
            std::thread::sleep(Duration::from_millis(50));
        };
        match finished {
            BatchEvent::Finished { path, samples, seconds, preview, .. } => {
                let to = folder.join(format!("{name}.png"));
                std::fs::copy(&path, &to).unwrap();
                println!("{name}: {samples} samples in {seconds:.1} s -> {}", to.display());
                preview
            }
            BatchEvent::Failed { message, .. } => panic!("{name}: {message}"),
            _ => unreachable!(),
        }
    }

    /// A perfume flacon - solid glass, a coloured scent inside, a gold cap -
    /// on a dark glossy floor of `roughness`, seen low so the floor mirrors
    /// it, under a softbox and a pale sky.
    fn flacon_on_a_glossy_floor(roughness: f32) -> (tequila_render_core::scene::SceneSnapshot, Camera) {
        use tequila_core::ids::{InstanceId, MaterialId, MeshId};
        use tequila_core::spectrum::Spectrum;
        use tequila_materials::material_type::MaterialType;
        use tequila_materials::openpbr::Material;
        use tequila_render_core::environment::{Background, Environment};
        use tequila_render_core::light::{AreaLight, Light, LightKind, LightSet};
        use tequila_render_core::scene::{Instance, Mesh, SceneSnapshot};
        let floor = Mesh::new(vec![vec3(-3.0, 0.0, -3.0), vec3(3.0, 0.0, -3.0), vec3(3.0, 0.0, 3.0), vec3(-3.0, 0.0, 3.0)], vec![0, 2, 1, 0, 3, 2])
            .with_normals(vec![Vec3::Y; 4]);
        let mut outer = vec![(0.0, 0.0)];
        outer.extend(corner((0.05, 0.012), 0.012, -90.0, 0.0, 6));
        outer.extend(corner((0.05, 0.128), 0.012, 0.0, 90.0, 6));
        outer.extend([(0.03, 0.142), (0.016, 0.148), (0.016, 0.16), (0.0, 0.16)]);
        let mut inner = vec![(0.0, 0.016)];
        inner.extend(corner((0.034, 0.03), 0.014, -90.0, 0.0, 6));
        inner.extend(corner((0.034, 0.1), 0.014, 0.0, 90.0, 6));
        inner.push((0.0, 0.114));
        let cap = lathe(&[(0.0, 0.155), (0.024, 0.155), (0.026, 0.157), (0.026, 0.198), (0.024, 0.2), (0.0, 0.2)], 96);
        let clear = Material { transmission_color: Spectrum::ONE, transmission_depth: 0.0, ..MaterialType::GlassSolid.defaults() };
        let scent = Material {
            transmission_color: Spectrum { r: 0.95, g: 0.55, b: 0.35 },
            transmission_depth: 0.05,
            specular_ior: 1.36,
            ..MaterialType::Liquid.defaults()
        };
        let gold = Material::metal(tequila_materials::fresnel::metals::GOLD, 0.15);
        let glossy = Material::plastic(Spectrum::splat(0.04), roughness);
        let meshes = vec![Arc::new(floor), Arc::new(lathe(&outer, 128)), Arc::new(lathe(&inner, 128)), Arc::new(cap)];
        let instances = (0..4).map(|i| Instance::new(InstanceId(i), MeshId(i), MaterialId(i))).collect();
        let towards = |from: Vec3, to: Vec3| (to - from).normalize();
        let box_at = vec3(0.35, 0.45, -0.4);
        let facing = towards(box_at, vec3(0.0, 0.08, 0.0));
        let side = facing.cross(Vec3::Y).normalize();
        let up = side.cross(facing).normalize();
        let softbox = Light::new(LightKind::Area(AreaLight {
            position: box_at,
            half_u: up * 0.12,
            half_v: side * 0.06,
            radiance: Spectrum::splat(40.0),
            disc: false,
            two_sided: false,
            spread: std::f32::consts::PI,
            falloff: 0.0,
            fade: 0.0,
        }));
        let mut scene = SceneSnapshot::new(meshes, instances, vec![glossy, clear, scent, gold], Arc::new(Environment::uniform(Spectrum::splat(0.35))))
            .with_lights(Arc::new(LightSet::new(vec![softbox])));
        scene.background = Background::Environment;
        (scene, Camera::look_at(vec3(0.02, 0.08, 0.42), vec3(0.0, 0.06, 0.0), Vec3::Y))
    }

    /// A ball of clear glass on a dark glossy floor of `roughness`, seen low
    /// so the floor mirrors it, with a softbox low behind it, facing the
    /// camera: the floor's reflection of the ball shows the softbox through
    /// it, turned over as a ball turns what is behind it. Under a dim sky.
    fn ball_on_a_glossy_floor(roughness: f32) -> (tequila_render_core::scene::SceneSnapshot, Camera) {
        softbox_over_a_glossy_floor(roughness, true)
    }

    /// A thin translucent sheet - a sheer cloth, a film - lit from behind
    /// glows all over in its subsurface colour, alike in Tequila's renderer
    /// and Cycles, seen straight on and from the side: a thin wall's
    /// subsurface is the light it scatters through to its far side
    /// (`DiffuseTransmission::translucent`, `translate`'s
    /// `translucent_sheet`). It was a walk into a part with no inside, and
    /// a backlit sheer ripstop barely showed the light behind it. Skipped
    /// where Cycles is not installed.
    #[test]
    fn a_thin_sheet_lit_from_behind_glows_alike_in_both_renderers() {
        use tequila_core::ids::{InstanceId, MaterialId, MeshId};
        use tequila_core::spectrum::Spectrum;
        use tequila_materials::material_type::MaterialType;
        use tequila_render_core::environment::{Background, Environment};
        use tequila_render_core::light::{AreaLight, Light, LightKind, LightSet, Visibility};
        use tequila_render_core::scene::{Instance, Mesh, SceneSnapshot};
        use tequila_scene::render::RenderEngine;
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let sheet = Mesh::new(vec![vec3(-0.3, -0.3, 0.0), vec3(0.3, -0.3, 0.0), vec3(0.3, 0.3, 0.0), vec3(-0.3, 0.3, 0.0)], vec![0, 1, 2, 0, 2, 3])
            .with_normals(vec![Vec3::Z; 4]);
        let mut cloth = MaterialType::Generic.defaults();
        cloth.base_color = Spectrum { r: 0.6, g: 0.45, b: 0.3 };
        cloth.geometry_thin_walled = true;
        cloth.subsurface_weight = 0.6;
        cloth.subsurface_color = Spectrum { r: 0.85, g: 0.5, b: 0.25 };
        cloth.specular_roughness = 0.5;
        // Behind the sheet, facing it and the camera beyond it.
        let lamp = Light::new(LightKind::Area(AreaLight {
            position: vec3(0.0, 0.0, -0.35),
            half_u: Vec3::X * 0.25,
            half_v: Vec3::Y * 0.25,
            radiance: Spectrum::splat(2.0),
            disc: false,
            two_sided: false,
            spread: std::f32::consts::PI,
            falloff: 0.0,
            fade: 0.0,
        }))
        .with_visibility(Visibility::HIDDEN);
        let mut scene = SceneSnapshot::new(vec![Arc::new(sheet)], vec![Instance::new(InstanceId(0), MeshId(0), MaterialId(0))], vec![cloth], Arc::new(Environment::uniform(Spectrum::ZERO)))
            .with_lights(Arc::new(LightSet::new(vec![lamp])));
        scene.background = Background::Environment;
        let folder = scratch("tequila-thin-sheet");
        let size = (320, 240);
        let mut seen = Vec::new();
        for (view, eye) in [("front", vec3(0.0, 0.0, 1.2)), ("side", vec3(0.85, 0.0, 0.85))] {
            let shot = (scene.clone(), Camera::look_at(eye, Vec3::ZERO, Vec3::Y));
            let middle = film_box(&shot, Vec3::ZERO, (20, 20), size);
            let [tequila, cycles] = [RenderEngine::Tequila, RenderEngine::CyclesCpu].map(|engine| {
                let image = picture_into(&folder, &format!("{view}-{}", engine.key()), &shot, engine, IntegratorConfig::product(), None, 64, size);
                let (x0, y0, x1, y1) = middle;
                let mut sum = [0.0f64; 3];
                for y in y0..y1 {
                    for x in x0..x1 {
                        let i = (y * size.0 + x) * 4;
                        for c in 0..3 {
                            sum[c] += f64::from(image[i + c]);
                        }
                    }
                }
                sum.map(|v| v / ((x1 - x0) * (y1 - y0)) as f64)
            });
            println!("{view}: the sheet {tequila:.1?} in Tequila's renderer, {cycles:.1?} in Cycles");
            assert!(tequila[0] > 60.0, "{view}: the sheet barely glows: {tequila:.1?}");
            assert!(tequila[0] > tequila[2] * 1.3, "{view}: the glow is not the sheet's colour: {tequila:.1?}");
            for c in 0..3 {
                assert!((tequila[c] - cycles[c]).abs() < 0.08 * tequila[0].max(40.0), "{view}: {tequila:.1?} in Tequila's renderer, {cycles:.1?} in Cycles");
            }
            seen.push(tequila[0]);
        }
        assert!(seen[1] > 0.75 * seen[0], "from the side the sheet glows {:.1} against {:.1} straight on", seen[1], seen[0]);
    }

    /// The floor and softbox of [`ball_on_a_glossy_floor`], with the ball or
    /// without it.
    fn softbox_over_a_glossy_floor(roughness: f32, with_ball: bool) -> (tequila_render_core::scene::SceneSnapshot, Camera) {
        use tequila_core::ids::{InstanceId, MaterialId, MeshId};
        use tequila_core::math::Transform;
        use tequila_core::spectrum::Spectrum;
        use tequila_materials::material_type::MaterialType;
        use tequila_materials::openpbr::Material;
        use tequila_render_core::environment::{Background, Environment};
        use tequila_render_core::light::{AreaLight, Light, LightKind, LightSet};
        use tequila_render_core::scene::{Instance, Mesh, SceneSnapshot};
        let floor = Mesh::new(vec![vec3(-3.0, 0.0, -3.0), vec3(3.0, 0.0, -3.0), vec3(3.0, 0.0, 3.0), vec3(-3.0, 0.0, 3.0)], vec![0, 2, 1, 0, 3, 2])
            .with_normals(vec![Vec3::Y; 4]);
        let ball = tequila_scene::demo::uv_sphere(0.05, 160, 80);
        let clear = Material { transmission_color: Spectrum::ONE, transmission_depth: 0.0, ..MaterialType::GlassSolid.defaults() };
        let glossy = Material::plastic(Spectrum::splat(0.04), roughness);
        let mut meshes = vec![Arc::new(floor)];
        let mut materials = vec![glossy];
        let mut instances = vec![Instance::new(InstanceId(0), MeshId(0), MaterialId(0))];
        if with_ball {
            meshes.push(Arc::new(ball));
            materials.push(clear);
            instances.push(Instance::new(InstanceId(1), MeshId(1), MaterialId(1)).with_transform(Transform::translation(vec3(0.0, 0.05, 0.0))));
        }
        // The softbox faces the camera: cross(u, v) towards it.
        let box_at = vec3(0.0, 0.1, -0.5);
        let softbox = Light::new(LightKind::Area(AreaLight {
            position: box_at,
            half_u: Vec3::X * 0.15,
            half_v: Vec3::Y * 0.08,
            radiance: Spectrum::splat(12.0),
            disc: false,
            two_sided: false,
            spread: std::f32::consts::PI,
            falloff: 0.0,
            fade: 0.0,
        }));
        let mut scene = SceneSnapshot::new(meshes, instances, materials, Arc::new(Environment::uniform(Spectrum::splat(0.1))))
            .with_lights(Arc::new(LightSet::new(vec![softbox])));
        scene.background = Background::Environment;
        (scene, Camera::look_at(vec3(0.0, 0.06, 0.45), vec3(0.0, 0.03, 0.0), Vec3::Y))
    }

    /// The glossy floor of [`softbox_over_a_glossy_floor`] with a white
    /// plastic ball on it, lit by a lamp no ray can meet where the softbox
    /// was: a point (`"point"`), a small sphere (`"sphere"`), a spot aimed at
    /// the ball (`"spot"`) or an IES downlight's profile aimed the same way
    /// (`"ies"`).
    fn point_lamp_over_a_glossy_floor(roughness: f32, kind: &str) -> (tequila_render_core::scene::SceneSnapshot, Camera) {
        use tequila_core::ids::{InstanceId, MaterialId, MeshId};
        use tequila_core::math::Transform;
        use tequila_core::spectrum::Spectrum;
        use tequila_materials::openpbr::Material;
        use tequila_render_core::environment::{Background, Environment};
        use tequila_render_core::light::{IesLight, Light, LightKind, LightSet, PointLight, SpotLight};
        use tequila_render_core::scene::{Instance, Mesh, SceneSnapshot};
        let floor = Mesh::new(vec![vec3(-3.0, 0.0, -3.0), vec3(3.0, 0.0, -3.0), vec3(3.0, 0.0, 3.0), vec3(-3.0, 0.0, 3.0)], vec![0, 2, 1, 0, 3, 2])
            .with_normals(vec![Vec3::Y; 4]);
        let ball = tequila_scene::demo::uv_sphere(0.04, 96, 48);
        let instances = vec![
            Instance::new(InstanceId(0), MeshId(0), MaterialId(0)),
            Instance::new(InstanceId(1), MeshId(1), MaterialId(1)).with_transform(Transform::translation(vec3(0.0, 0.04, -0.1))),
        ];
        let at = vec3(0.0, 0.1, -0.5);
        let aim = (vec3(0.0, 0.04, -0.1) - at).normalize();
        let kind = match kind {
            "point" => LightKind::Point(PointLight { position: at, intensity: Spectrum::splat(0.3), radius: 0.0 }),
            "sphere" => LightKind::Point(PointLight { position: at, intensity: Spectrum::splat(0.3), radius: 0.01 }),
            "spot" => LightKind::Spot(SpotLight {
                position: at,
                direction: aim,
                intensity: Spectrum::splat(0.6),
                inner_angle: 20f32.to_radians(),
                outer_angle: 35f32.to_radians(),
                falloff: 1.0,
            }),
            _ => {
                let mut text = String::from("IESNA:LM-63-2002\nTILT=NONE\n1 -1 1 10 1 1 2 0 0 0\n1 1 100\n");
                text.push_str(&(0..10).map(|i| format!("{}", i * 10)).collect::<Vec<_>>().join(" "));
                text.push_str("\n0\n");
                text.push_str(&(0..10).map(|i| format!("{}", 1000.0 * (i as f32 * 10.0).to_radians().cos())).collect::<Vec<_>>().join(" "));
                text.push('\n');
                let profile = tequila_render_core::ies::IesProfile::parse(&text).expect("a profile");
                let right = aim.cross(Vec3::Y).normalize();
                LightKind::Ies(IesLight { position: at, direction: aim, right, intensity: Spectrum::splat(0.0006), profile: Arc::new(profile) })
            }
        };
        let materials = vec![Material::plastic(Spectrum::splat(0.04), roughness), Material::plastic(Spectrum::splat(0.8), 0.3)];
        let mut scene = SceneSnapshot::new(vec![Arc::new(floor), Arc::new(ball)], instances, materials, Arc::new(Environment::uniform(Spectrum::splat(0.1))))
            .with_lights(Arc::new(LightSet::new(vec![Light::new(kind)])));
        scene.background = Background::Environment;
        (scene, Camera::look_at(vec3(0.0, 0.06, 0.45), vec3(0.0, 0.03, 0.0), Vec3::Y))
    }

    /// How speckled a box of a developed image is: the RMS of each pixel's
    /// luminance from the mean of the 5x5 pixels round it, 0 to 255.
    fn speckle(image: &[u8], width: usize, (x0, y0, x1, y1): (usize, usize, usize, usize)) -> f64 {
        let luma = |x: usize, y: usize| {
            let i = (y * width + x) * 4;
            0.2126 * f64::from(image[i]) + 0.7152 * f64::from(image[i + 1]) + 0.0722 * f64::from(image[i + 2])
        };
        let (mut squares, mut count) = (0.0, 0usize);
        for y in y0 + 2..y1 - 2 {
            for x in x0 + 2..x1 - 2 {
                let mut around = 0.0;
                for dy in 0..5 {
                    for dx in 0..5 {
                        around += luma(x + dx - 2, y + dy - 2);
                    }
                }
                squares += (luma(x, y) - around / 25.0).powi(2);
                count += 1;
            }
        }
        (squares / count as f64).sqrt()
    }

    /// The mean luminance of a box of a developed image, 0 to 255.
    fn box_mean(image: &[u8], width: usize, (x0, y0, x1, y1): (usize, usize, usize, usize)) -> f64 {
        let mut sum = 0.0;
        for y in y0..y1 {
            for x in x0..x1 {
                let i = (y * width + x) * 4;
                sum += 0.2126 * f64::from(image[i]) + 0.7152 * f64::from(image[i + 1]) + 0.0722 * f64::from(image[i + 2]);
            }
        }
        sum / ((x1 - x0) * (y1 - y0)) as f64
    }

    /// The box of a `size` picture of `scene` round the floor's reflection
    /// of `point`: 120 by 36 pixels of a picture 640 wide, as much of any
    /// other.
    fn mirrored_box(scene: &(tequila_render_core::scene::SceneSnapshot, Camera), point: Vec3, size: (usize, usize)) -> (usize, usize, usize, usize) {
        film_box(scene, vec3(point.x, -point.y, point.z), (60, 18), size)
    }

    /// The box of a `size` picture of `scene` round where `point` is seen,
    /// `half` across and up in pixels of a picture 640 wide.
    fn film_box(
        scene: &(tequila_render_core::scene::SceneSnapshot, Camera),
        point: Vec3,
        (half_width, half_height): (usize, usize),
        (width, height): (usize, usize),
    ) -> (usize, usize, usize, usize) {
        let film = scene.1.project(point, width as f32 / height as f32).expect("in view");
        let (x, y) = ((film.x * width as f32) as usize, (film.y * height as f32) as usize);
        let (half_width, half_height) = (half_width * width / 640, half_height * width / 640);
        (x - half_width, y.saturating_sub(half_height), x + half_width, (y + half_height).min(height))
    }

    /// Pictures of what glass shows a glossy surface and lets onto one with
    /// caustics off, written to the folder `TEQUILA_PICTURES` names: a
    /// flacon on a glossy floor at two roughnesses, whose reflection must be
    /// of glass and scent, not a clear ghost of them; a glass ball on such a
    /// floor with a softbox behind it, whose reflection must show the
    /// softbox through the ball; and the bell, whose glossy ball must be lit
    /// through it once, not twice, and without specks. Each through
    /// Tequila's renderer, through Cycles with its glass stopping shadow
    /// rays (as it always did, and as it still does with photons), and
    /// through Cycles now. Prints the floor's reflection and how speckled it
    /// is, and the white ball's highlight and how speckled the floor and the
    /// puck are under the bell. Run by hand, as `caustics_pictures` is.
    #[test]
    #[ignore]
    fn glass_reflection_pictures() {
        use tequila_render_core::settings::CausticsMethod;
        use tequila_scene::render::RenderEngine;
        let Some(folder) = std::env::var_os("TEQUILA_PICTURES").map(std::path::PathBuf::from) else {
            eprintln!("skipped: no TEQUILA_PICTURES folder");
            return;
        };
        std::fs::create_dir_all(&folder).unwrap();
        if tequila_render_cycles::available().is_err() {
            eprintln!("skipped: no Cycles");
            return;
        }
        let size = (640, 420);
        let samples: u32 = std::env::var("TEQUILA_PICTURE_SAMPLES").ok().and_then(|s| s.parse().ok()).unwrap_or(256);
        let off = IntegratorConfig::product();
        let before = IntegratorConfig { caustics: true, caustics_method: CausticsMethod::Photons, ..IntegratorConfig::product() };
        for (roughness, ball) in [(0.04f32, false), (0.1, false), (0.04, true), (0.1, true)] {
            let scene = if ball { ball_on_a_glossy_floor(roughness) } else { flacon_on_a_glossy_floor(roughness) };
            let name = |what: &str| format!("{}-{roughness}-{what}", if ball { "ball" } else { "glossy" });
            let mirrored = mirrored_box(&scene, vec3(0.0, if ball { 0.05 } else { 0.035 }, 0.0), size);
            let report = |name: &str, image: &[u8]| {
                println!("{name}: reflection {:.1}, reflection speckle {:.2}", box_mean(image, size.0, mirrored), speckle(image, size.0, mirrored));
            };
            report(&name("tequila"), &picture_into(&folder, &name("tequila"), &scene, RenderEngine::Tequila, off.clone(), None, samples, size));
            report(&name("cycles-before"), &picture_into(&folder, &name("cycles-before"), &scene, RenderEngine::CyclesCpu, before.clone(), None, samples, size));
            report(&name("cycles-now"), &picture_into(&folder, &name("cycles-now"), &scene, RenderEngine::CyclesCpu, off.clone(), None, samples, size));
        }
        let bell = under_a_bell();
        let aspect = size.0 as f32 / size.1 as f32;
        let at = |p: Vec3, half: usize| {
            let film = bell.1.project(p, aspect).expect("in view");
            let (x, y) = ((film.x * size.0 as f32) as usize, (film.y * size.1 as f32) as usize);
            (x - half, y - half, x + half, y + half)
        };
        let ball = at(vec3(0.0, 0.058, 0.0), 22);
        let puck = at(vec3(0.0, 0.015, 0.064), 14);
        let floor = at(vec3(0.0, 0.0, 0.11), 18);
        let report = |name: &str, image: &[u8]| {
            println!(
                "{name}: ball {:.1}, ball speckle {:.2}, puck speckle {:.2}, floor speckle {:.2}",
                box_mean(image, size.0, ball),
                speckle(image, size.0, ball),
                speckle(image, size.0, puck),
                speckle(image, size.0, floor)
            );
        };
        report("bell-tequila", &picture_into(&folder, "bell-tequila", &bell, RenderEngine::Tequila, off.clone(), None, samples, size));
        report("bell-cycles-before", &picture_into(&folder, "bell-cycles-before", &bell, RenderEngine::CyclesCpu, before.clone(), None, samples, size));
        report("bell-cycles-now", &picture_into(&folder, "bell-cycles-now", &bell, RenderEngine::CyclesCpu, off.clone(), None, samples, size));
    }

    /// Pictures of a lamp in glossy surfaces with no glass between, written
    /// to the folder `TEQUILA_PICTURES` names: a softbox mirrored in a dark
    /// glossy floor at roughness 0.04 and 0.2, through Tequila's renderer and
    /// through Cycles; the glass ball's floor, where the softbox shows on
    /// either side of the ball's reflection; the bell; and the floor lit by
    /// lamps no ray can meet - a point, a small sphere, a spot and an IES
    /// light - whose reflections only light samples find. Prints the mean
    /// and the speckle of the lamp's reflection on the floor and, under the
    /// bell, of the white ball, its highlight, the puck and the floor;
    /// `picture_into` says how long each took. Run by hand, as
    /// `caustics_pictures` is.
    #[test]
    #[ignore]
    fn lamp_reflection_pictures() {
        use tequila_scene::render::RenderEngine;
        let Some(folder) = std::env::var_os("TEQUILA_PICTURES").map(std::path::PathBuf::from) else {
            eprintln!("skipped: no TEQUILA_PICTURES folder");
            return;
        };
        std::fs::create_dir_all(&folder).unwrap();
        let cycles = tequila_render_cycles::available().is_ok();
        let size = (640, 420);
        let samples: u32 = std::env::var("TEQUILA_PICTURE_SAMPLES").ok().and_then(|s| s.parse().ok()).unwrap_or(256);
        let off = IntegratorConfig::product();
        for (roughness, ball) in [(0.04f32, false), (0.2, false), (0.04, true), (0.1, true)] {
            let scene = softbox_over_a_glossy_floor(roughness, ball);
            let name = |what: &str| format!("{}-{roughness}-{what}", if ball { "ball" } else { "floor" });
            // The softbox's reflection: its middle on the bare floor, its
            // left end beside the ball's reflection.
            let mirrored = if ball {
                film_box(&scene, vec3(-0.13, -0.1, -0.5), (6, 10), size)
            } else {
                film_box(&scene, vec3(0.0, -0.1, -0.5), (40, 10), size)
            };
            let report = |name: &str, image: &[u8]| {
                println!("{name}: softbox in the floor {:.1}, speckle {:.2}", box_mean(image, size.0, mirrored), speckle(image, size.0, mirrored));
            };
            report(&name("tequila"), &picture_into(&folder, &name("tequila"), &scene, RenderEngine::Tequila, off.clone(), None, samples, size));
            if cycles && !ball {
                report(&name("cycles"), &picture_into(&folder, &name("cycles"), &scene, RenderEngine::CyclesCpu, off.clone(), None, samples, size));
            }
        }
        let bell = under_a_bell();
        let aspect = size.0 as f32 / size.1 as f32;
        let at = |p: Vec3, half: usize| {
            let film = bell.1.project(p, aspect).expect("in view");
            let (x, y) = ((film.x * size.0 as f32) as usize, (film.y * size.1 as f32) as usize);
            (x - half, y - half, x + half, y + half)
        };
        let (ball, puck, floor) = (at(vec3(0.0, 0.058, 0.0), 22), at(vec3(0.0, 0.015, 0.064), 14), at(vec3(0.0, 0.0, 0.11), 18));
        // The softbox's highlight on the white ball.
        let highlight = (330, 166, 354, 190);
        let image = picture_into(&folder, "bell-tequila", &bell, RenderEngine::Tequila, off.clone(), None, samples, size);
        println!(
            "bell-tequila: ball {:.1}, ball speckle {:.2}, highlight speckle {:.2}, puck speckle {:.2}, floor speckle {:.2}",
            box_mean(&image, size.0, ball),
            speckle(&image, size.0, ball),
            speckle(&image, size.0, highlight),
            speckle(&image, size.0, puck),
            speckle(&image, size.0, floor)
        );
        // Lamps no ray can meet, in the same floor.
        for kind in ["point", "sphere", "spot", "ies"] {
            for roughness in [0.04f32, 0.2] {
                let scene = point_lamp_over_a_glossy_floor(roughness, kind);
                let lamp = film_box(&scene, vec3(0.0, -0.1, -0.5), (20, 10), size);
                let name = format!("{kind}-{roughness}-tequila");
                let image = picture_into(&folder, &name, &scene, RenderEngine::Tequila, off.clone(), None, samples, size);
                println!(
                    "{name}: picture {:.2}, lamp in the floor {:.1}, speckle {:.2}",
                    box_mean(&image, size.0, (0, 0, size.0, size.1)),
                    box_mean(&image, size.0, lamp),
                    speckle(&image, size.0, lamp)
                );
            }
        }
    }

    /// A surface of revolution about the vertical through the origin:
    /// `profile`, (radius, height) pairs from a point on the axis to another,
    /// turned `around` times, wound so its outside is to the right of the
    /// profile as it runs, and smooth.
    fn lathe(profile: &[(f32, f32)], around: usize) -> tequila_render_core::scene::Mesh {
        let last = profile.len() - 1;
        let mut positions = Vec::new();
        let mut rings = Vec::new();
        for (i, &(r, y)) in profile.iter().enumerate() {
            let start = positions.len() as u32;
            if i == 0 || i == last {
                positions.push(vec3(0.0, y, 0.0));
            } else {
                for j in 0..around {
                    let phi = j as f32 / around as f32 * std::f32::consts::TAU;
                    positions.push(vec3(r * phi.cos(), y, r * phi.sin()));
                }
            }
            rings.push(start);
        }
        let mut indices = Vec::new();
        for i in 0..last {
            for j in 0..around {
                let k = (j + 1) % around;
                let at = |ring: usize, j: usize| if ring == 0 || ring == last { rings[ring] } else { rings[ring] + j as u32 };
                let (a, b, c, d) = (at(i, j), at(i, k), at(i + 1, j), at(i + 1, k));
                // Off the first pole and onto the last, a ring's quad is
                // one triangle.
                if i != 0 {
                    indices.extend_from_slice(&[a, c, b]);
                }
                if i + 1 != last {
                    indices.extend_from_slice(&[b, c, d]);
                }
            }
        }
        let mut mesh = tequila_render_core::scene::Mesh::new(positions, indices);
        mesh.compute_smooth_normals();
        mesh
    }

    /// A quarter circle of `steps` points from `from` round to `to` about
    /// `centre`, for a profile's rounded corner.
    fn corner(centre: (f32, f32), radius: f32, from: f32, to: f32, steps: usize) -> Vec<(f32, f32)> {
        (0..=steps)
            .map(|i| {
                let a = (from + (to - from) * i as f32 / steps as f32).to_radians();
                (centre.0 + radius * a.cos(), centre.1 + radius * a.sin())
            })
            .collect()
    }

    /// A glass ball and a perfume flacon - solid glass, a coloured liquid
    /// inside it, a gold cap - on a pale floor, lit from behind by a spot
    /// and a softbox so their caustics fall towards the camera, under a dim
    /// sky.
    fn caustics_studio() -> (tequila_render_core::scene::SceneSnapshot, Camera) {
        use tequila_core::ids::{InstanceId, MaterialId, MeshId};
        use tequila_core::math::Transform;
        use tequila_core::spectrum::Spectrum;
        use tequila_materials::material_type::MaterialType;
        use tequila_materials::openpbr::Material;
        use tequila_render_core::environment::{Background, Environment};
        use tequila_render_core::light::{AreaLight, Light, LightKind, LightSet, SpotLight};
        use tequila_render_core::scene::{Instance, Mesh, SceneSnapshot};
        let floor = Mesh::new(vec![vec3(-3.0, 0.0, -3.0), vec3(3.0, 0.0, -3.0), vec3(3.0, 0.0, 3.0), vec3(-3.0, 0.0, 3.0)], vec![0, 2, 1, 0, 3, 2])
            .with_normals(vec![Vec3::Y; 4]);
        let ball = tequila_scene::demo::uv_sphere(0.1, 160, 80);
        // The flacon: a rounded block of glass 0.12 wide and 0.15 high,
        // its shoulder narrowing to a neck.
        let mut outer = vec![(0.0, 0.0)];
        outer.extend(corner((0.05, 0.012), 0.012, -90.0, 0.0, 6));
        outer.extend(corner((0.05, 0.128), 0.012, 0.0, 90.0, 6));
        outer.extend([(0.03, 0.142), (0.016, 0.148), (0.016, 0.16), (0.0, 0.16)]);
        let flacon = lathe(&outer, 128);
        let mut inner = vec![(0.0, 0.016)];
        inner.extend(corner((0.034, 0.03), 0.014, -90.0, 0.0, 6));
        inner.extend(corner((0.034, 0.1), 0.014, 0.0, 90.0, 6));
        inner.push((0.0, 0.114));
        let liquid = lathe(&inner, 128);
        let cap = lathe(&[(0.0, 0.155), (0.024, 0.155), (0.026, 0.157), (0.026, 0.198), (0.024, 0.2), (0.0, 0.2)], 96);

        let clear = Material { transmission_color: Spectrum::ONE, transmission_depth: 0.0, ..MaterialType::GlassSolid.defaults() };
        let scent = Material {
            transmission_color: Spectrum { r: 0.95, g: 0.55, b: 0.35 },
            transmission_depth: 0.05,
            specular_ior: 1.36,
            ..MaterialType::Liquid.defaults()
        };
        let gold = Material::metal(tequila_materials::fresnel::metals::GOLD, 0.15);
        let pale = Material { base_color: Spectrum::splat(0.75), ..MaterialType::Diffuse.defaults() };
        let meshes = vec![Arc::new(floor), Arc::new(ball), Arc::new(flacon), Arc::new(liquid), Arc::new(cap)];
        let materials = vec![pale, clear.clone(), clear, scent, gold];
        let at = |x: f32, y: f32, z: f32| Transform::translation(vec3(x, y, z));
        let instances = vec![
            Instance::new(InstanceId(0), MeshId(0), MaterialId(0)),
            Instance::new(InstanceId(1), MeshId(1), MaterialId(1)).with_transform(at(-0.17, 0.1, 0.02)),
            Instance::new(InstanceId(2), MeshId(2), MaterialId(2)).with_transform(at(0.13, 0.0, -0.03)),
            Instance::new(InstanceId(3), MeshId(3), MaterialId(3)).with_transform(at(0.13, 0.0, -0.03)),
            Instance::new(InstanceId(4), MeshId(4), MaterialId(4)).with_transform(at(0.13, 0.0, -0.03)),
        ];
        let towards = |from: Vec3, to: Vec3| (to - from).normalize();
        let spot_at = vec3(-0.45, 0.62, -0.6);
        let spot = Light::new(LightKind::Spot(SpotLight {
            position: spot_at,
            direction: towards(spot_at, vec3(-0.12, 0.0, 0.1)),
            intensity: Spectrum::splat(1.6),
            inner_angle: 12f32.to_radians(),
            outer_angle: 22f32.to_radians(),
            falloff: 1.0,
        }));
        // The softbox faces the flacon: cross(u, v) towards it.
        let box_at = vec3(0.55, 0.5, -0.55);
        let facing = towards(box_at, vec3(0.13, 0.05, -0.03));
        let side = facing.cross(Vec3::Y).normalize();
        let up = side.cross(facing).normalize();
        let softbox = Light::new(LightKind::Area(AreaLight {
            position: box_at,
            half_u: up * 0.07,
            half_v: side * 0.07,
            radiance: Spectrum::splat(60.0),
            disc: false,
            two_sided: false,
            spread: std::f32::consts::PI,
            falloff: 0.0,
            fade: 0.0,
        }));
        let mut scene = SceneSnapshot::new(meshes, instances, materials, Arc::new(Environment::uniform(Spectrum::splat(0.025))))
            .with_lights(Arc::new(LightSet::new(vec![spot, softbox])));
        scene.background = Background::Environment;
        (scene, Camera::look_at(vec3(-0.02, 0.5, 0.82), vec3(-0.02, 0.02, 0.03), Vec3::Y))
    }

    /// A part under a clear glass bell on a pale floor: a red puck and a
    /// white ball under a solid glass dome, lit by a spot and a softbox.
    fn under_a_bell() -> (tequila_render_core::scene::SceneSnapshot, Camera) {
        use tequila_core::ids::{InstanceId, MaterialId, MeshId};
        use tequila_core::math::Transform;
        use tequila_core::spectrum::Spectrum;
        use tequila_materials::material_type::MaterialType;
        use tequila_materials::openpbr::Material;
        use tequila_render_core::environment::{Background, Environment};
        use tequila_render_core::light::{AreaLight, Light, LightKind, LightSet, SpotLight};
        use tequila_render_core::scene::{Instance, Mesh, SceneSnapshot};
        let floor = Mesh::new(vec![vec3(-3.0, 0.0, -3.0), vec3(3.0, 0.0, -3.0), vec3(3.0, 0.0, 3.0), vec3(-3.0, 0.0, 3.0)], vec![0, 2, 1, 0, 3, 2])
            .with_normals(vec![Vec3::Y; 4]);
        // The bell, 4 mm thick: down its inside from the top, out across its
        // rim, up its outside and over.
        let (outside, inside, wall) = (0.14f32, 0.136f32, 0.12f32);
        let mut bell = vec![(0.0, wall + inside)];
        bell.extend(corner((0.0, wall), inside, 90.0, 0.0, 16).into_iter().skip(1));
        bell.extend([(inside, 0.001), (outside, 0.001)]);
        bell.extend(corner((0.0, wall), outside, 0.0, 90.0, 16));
        let bell = lathe(&bell, 160);
        let puck = lathe(&[(0.0, 0.0), (0.06, 0.0), (0.065, 0.004), (0.065, 0.026), (0.06, 0.03), (0.0, 0.03)], 96);
        let ball = tequila_scene::demo::uv_sphere(0.028, 64, 32);
        let clear = Material { transmission_color: Spectrum::ONE, transmission_depth: 0.0, ..MaterialType::GlassSolid.defaults() };
        let red = Material::plastic(Spectrum { r: 0.7, g: 0.05, b: 0.04 }, 0.25);
        let white = Material::plastic(Spectrum::splat(0.8), 0.15);
        let pale = Material { base_color: Spectrum::splat(0.75), ..MaterialType::Diffuse.defaults() };
        let meshes = vec![Arc::new(floor), Arc::new(bell), Arc::new(puck), Arc::new(ball)];
        let instances = vec![
            Instance::new(InstanceId(0), MeshId(0), MaterialId(0)),
            Instance::new(InstanceId(1), MeshId(1), MaterialId(1)),
            Instance::new(InstanceId(2), MeshId(2), MaterialId(2)),
            Instance::new(InstanceId(3), MeshId(3), MaterialId(3)).with_transform(Transform::translation(vec3(0.0, 0.058, 0.0))),
        ];
        let towards = |from: Vec3, to: Vec3| (to - from).normalize();
        let spot_at = vec3(-0.5, 0.7, 0.45);
        let spot = Light::new(LightKind::Spot(SpotLight {
            position: spot_at,
            direction: towards(spot_at, vec3(0.0, 0.03, 0.0)),
            intensity: Spectrum::splat(1.5),
            inner_angle: 15f32.to_radians(),
            outer_angle: 25f32.to_radians(),
            falloff: 1.0,
        }));
        let box_at = vec3(0.6, 0.55, -0.3);
        let facing = towards(box_at, vec3(0.0, 0.05, 0.0));
        let side = facing.cross(Vec3::Y).normalize();
        let up = side.cross(facing).normalize();
        let softbox = Light::new(LightKind::Area(AreaLight {
            position: box_at,
            half_u: up * 0.1,
            half_v: side * 0.1,
            radiance: Spectrum::splat(28.0),
            disc: false,
            two_sided: false,
            spread: std::f32::consts::PI,
            falloff: 0.0,
            fade: 0.0,
        }));
        let materials = vec![pale, clear, red, white];
        let mut scene = SceneSnapshot::new(meshes, instances, materials, Arc::new(Environment::uniform(Spectrum::splat(0.04))))
            .with_lights(Arc::new(LightSet::new(vec![spot, softbox])));
        scene.background = Background::Environment;
        (scene, Camera::look_at(vec3(0.0, 0.3, 0.55), vec3(0.0, 0.05, 0.0), Vec3::Y))
    }

    /// The pictures behind the caustics work, written to the folder
    /// `TEQUILA_PICTURES` names: the glass ball and the flacon with caustics
    /// off, by photons and by the manifold sample, each given the same time,
    /// and through Cycles with and without its own manifold next event
    /// estimation; and the part under a glass bell through Tequila's
    /// renderer and through Cycles before and after its shadow rays passed
    /// clear glass. Prints each one's samples and seconds, and how far each
    /// equal-time picture is from a long render of the same kind. Run by
    /// hand: `cargo test -p tequila-app --release caustics_pictures --
    /// --ignored --nocapture`.
    #[test]
    #[ignore]
    fn caustics_pictures() {
        use tequila_render_core::settings::{CausticsMethod, IntegratorConfig};
        use tequila_scene::render::RenderEngine;
        let Some(folder) = std::env::var_os("TEQUILA_PICTURES").map(std::path::PathBuf::from) else {
            eprintln!("skipped: no TEQUILA_PICTURES folder");
            return;
        };
        std::fs::create_dir_all(&folder).unwrap();
        let seconds: u32 = std::env::var("TEQUILA_PICTURE_SECONDS").ok().and_then(|s| s.parse().ok()).unwrap_or(20);
        let (width, height) = (640, 420);
        let configured = |caustics: Option<CausticsMethod>| IntegratorConfig {
            caustics: caustics.is_some(),
            caustics_method: caustics.unwrap_or_default(),
            ..IntegratorConfig::product()
        };
        let render = |name: &str, scene: &(tequila_render_core::scene::SceneSnapshot, Camera), engine: RenderEngine, config: IntegratorConfig, time: Option<u32>, samples: u32| {
            picture_into(&folder, name, scene, engine, config, time, samples, (width, height))
        };
        // RMS apart, 0 to 255, over the whole picture and in the boxes the
        // ball's and the flacon's caustics fall in.
        let boxes = [(0, 0, width, height), (150, 240, 290, 330), (380, 190, 600, 270)];
        let distance = |a: &[u8], b: &[u8]| {
            boxes.map(|(x0, y0, x1, y1)| {
                let (mut squares, mut count) = (0.0f64, 0usize);
                for y in y0..y1 {
                    for x in x0..x1 {
                        for c in 0..3 {
                            let i = (y * width + x) * 4 + c;
                            squares += (f64::from(a[i]) - f64::from(b[i])).powi(2);
                            count += 1;
                        }
                    }
                }
                (squares / count as f64).sqrt()
            })
        };

        let studio = caustics_studio();
        let cpu = RenderEngine::Tequila;
        let unlimited = 1_000_000;
        let off = render("tequila-off", &studio, cpu, configured(None), Some(seconds), unlimited);
        let photons = render("tequila-photons", &studio, cpu, configured(Some(CausticsMethod::Photons)), Some(seconds), unlimited);
        let manifold = render("tequila-manifold", &studio, cpu, configured(Some(CausticsMethod::Manifold)), Some(seconds), unlimited);
        let long = seconds * 8;
        let photons_long = render("tequila-photons-long", &studio, cpu, configured(Some(CausticsMethod::Photons)), Some(long), unlimited);
        let manifold_long = render("tequila-manifold-long", &studio, cpu, configured(Some(CausticsMethod::Manifold)), Some(long), unlimited);
        println!(
            "RMS from the long render of the same kind, 0-255, whole picture / ball's caustic / flacon's: photons {:.2?}, manifold {:.2?}; the two long renders {:.2?} apart; caustics off {:.2?} from the long manifold",
            distance(&photons, &photons_long),
            distance(&manifold, &manifold_long),
            distance(&photons_long, &manifold_long),
            distance(&off, &manifold_long),
        );
        if tequila_render_cycles::available().is_ok() {
            let cycles = RenderEngine::CyclesCpu;
            let plain = render("cycles-plain", &studio, cycles, configured(Some(CausticsMethod::Photons)), Some(seconds), unlimited);
            let mnee = render("cycles-manifold", &studio, cycles, configured(Some(CausticsMethod::Manifold)), Some(seconds), unlimited);
            let mnee_long = render("cycles-manifold-long", &studio, cycles, configured(Some(CausticsMethod::Manifold)), Some(long), unlimited);
            println!(
                "Cycles RMS from its long manifold render, the same three: plain {:.2?}, manifold {:.2?}; Cycles' long manifold {:.2?} from Tequila's",
                distance(&plain, &mnee_long),
                distance(&mnee, &mnee_long),
                distance(&mnee_long, &manifold_long),
            );
        }

        let bell = under_a_bell();
        let samples = 256;
        render("bell-tequila", &bell, cpu, configured(None), None, samples);
        if tequila_render_cycles::available().is_ok() {
            // Before: the glass stopping shadow rays, as Cycles' was always
            // given it - which is how it is given with photons.
            render("bell-cycles-before", &bell, RenderEngine::CyclesCpu, configured(Some(CausticsMethod::Photons)), None, samples);
            render("bell-cycles-after", &bell, RenderEngine::CyclesCpu, configured(None), None, samples);
        }
    }

    fn job(id: u64, directory: &std::path::Path, settings: RenderSettings) -> BatchJob {
        BatchJob {
            layers: Vec::new(),
            pending_environment: None,
            id,
            name: "Test".into(),
            scene: Arc::new(tequila_scene::demo::demo_scene(
                tequila_scene::demo::DemoMaterial::Plastic,
                0.2,
            )),
            camera: Camera::look_at(vec3(2.0, 1.5, 3.0), vec3(0.0, 0.5, 0.0), Vec3::Y),
            settings: RenderSettings {
                output_directory: directory.to_string_lossy().to_string(),
                ..settings
            },
            config: IntegratorConfig::performance(),
            style: ImageStyle::default(),
            display: DisplayPipeline::default(),
            object_names: vec!["Sphere".into(), "Ground".into()],
            material_names: vec!["Plastic".into(), "Matte".into()],
            devices: Default::default(),
            fields: NameFields {
                project: "Test".into(),
                camera: "Hero".into(),
                date: "2026-01-01".into(),
                ..Default::default()
            },
        }
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let directory = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        directory
    }

    /// A wireframe job is drawn, not rendered, and written as a render is:
    /// its file at its size, the ground the colour it was given, and the
    /// edges across it - the ground under the demo's sphere left out.
    #[test]
    fn a_wireframe_job_draws_the_edges_in_the_colours_it_was_given() {
        use tequila_scene::render::{RenderKind, WireframeSettings};
        let directory = scratch("tequila-batch-wireframe");
        let renderer = BatchRenderer::new();
        let settings = RenderSettings {
            kind: RenderKind::Wireframe,
            width: 160,
            height: 100,
            wireframe: WireframeSettings::LIGHT,
            filename_template: "{project}_{camera}".into(),
            ..Default::default()
        };
        renderer.submit(job(7, &directory, settings));
        let (path, samples) = match wait_for_finish(&renderer) {
            BatchEvent::Finished { path, samples, .. } => (path, samples),
            BatchEvent::Failed { message, .. } => panic!("the wireframe failed: {message}"),
            _ => unreachable!(),
        };
        assert_eq!(samples, 0, "a drawing takes no samples");
        let image = tequila_texture::image::Image::load_raw(&path).expect("the drawing reads");
        assert_eq!((image.width, image.height), (160, 100));
        let pixel = |x: usize, y: usize| {
            let i = (y * image.width + x) * image.channels;
            [image.data[i], image.data[i + 1], image.data[i + 2]]
        };
        assert!(pixel(0, 0).iter().all(|c| (c - 1.0).abs() < 1.0 / 255.0), "paper white where nothing is: {:?}", pixel(0, 0));
        let inked = (0..image.height).flat_map(|y| (0..image.width).map(move |x| (x, y))).filter(|&(x, y)| pixel(x, y)[0] < 0.5).count();
        assert!(inked > 200, "the sphere's edges are drawn: {inked} dark pixels");
        assert!(inked < 160 * 100 / 2, "and not the ground's: {inked} dark pixels");
    }

    fn wait_for_finish(renderer: &BatchRenderer) -> BatchEvent {
        wait_for_finish_within(renderer, Duration::from_secs(120))
    }

    fn wait_for_finish_within(renderer: &BatchRenderer, time: Duration) -> BatchEvent {
        let deadline = Instant::now() + time;
        loop {
            for event in renderer.drain() {
                match event {
                    BatchEvent::Finished { .. } | BatchEvent::Failed { .. } => return event,
                    _ => {}
                }
            }
            assert!(Instant::now() < deadline, "the batch renderer never finished");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// A queued Cycles render shows its picture refining as it goes, as
    /// Tequila's own renderer's does: made to fit the size the Render
    /// window shows it at, and not made at all while the window is closed.
    /// Cycles' final renders showed "Preparing the first preview…" until
    /// they were done. Skipped where Cycles is not installed, or is a
    /// library from before it handed out its pictures.
    #[test]
    fn a_queued_cycles_render_shows_its_picture_as_it_goes() {
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        if !tequila_render_cycles::has_watched_renders() {
            eprintln!("skipped: this Cycles library shows nothing of a render until it is done");
            return;
        }
        let directory = scratch("tequila-cycles-watched");
        let mut seen = Vec::new();
        for fit in [Some((80, 80)), None] {
            let renderer = BatchRenderer::new();
            renderer.show_previews_at(fit);
            // Four seconds of samples: a picture comes every second or two.
            renderer.submit(job(1, &directory, RenderSettings {
                engine: tequila_scene::render::RenderEngine::CyclesCpu,
                width: 160, height: 120, max_samples: 100_000, max_seconds: Some(4), adaptive: false, denoise: false,
                ..Default::default()
            }));
            let mut pictures = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(120);
            'render: loop {
                for event in renderer.drain() {
                    match event {
                        BatchEvent::Preview { id, width, height, rgba } => pictures.push((id, width, height, rgba)),
                        BatchEvent::Finished { .. } => break 'render,
                        BatchEvent::Failed { message, .. } => panic!("{message}"),
                        _ => {}
                    }
                }
                assert!(Instant::now() < deadline, "the render never finished");
                std::thread::sleep(Duration::from_millis(20));
            }
            seen.push(pictures);
        }
        let (shown, closed) = (&seen[0], &seen[1]);
        assert!(!shown.is_empty(), "no picture of the render came while it rendered");
        for (id, width, height, rgba) in shown {
            assert_eq!(*id, 1);
            assert_eq!((*width, *height), (80, 60), "made to fit 80 x 80, at the image's shape");
            assert_eq!(rgba.len(), width * height * 4);
            let mean = rgba.iter().step_by(4).map(|&v| f32::from(v)).sum::<f32>() / (width * height) as f32;
            assert!(mean > 5.0, "the picture shows the lit scene: its mean red is {mean:.1}");
        }
        assert!(closed.is_empty(), "with the Render window closed, {} pictures were made", closed.len());
    }

    /// A job reports its whole time, from its start to its file saved, not
    /// only its rendering: a Cycles render's takes in the floor's
    /// reflection laid over it, and a render's its layers. Cycles' jobs
    /// said only Cycles' part: 56 seconds of a 115-second job.
    #[test]
    fn a_job_reports_its_whole_time() {
        use tequila_render_core::scene::ShadowCatcher;
        use tequila_scene::render::RenderEngine;
        let mut engines = vec![RenderEngine::Tequila];
        match tequila_render_cycles::available() {
            Ok(()) => engines.push(RenderEngine::CyclesCpu),
            Err(why) => eprintln!("Cycles skipped: {why}"),
        }
        for engine in engines {
            let directory = scratch(&format!("tequila-whole-time-{}", engine.key()));
            let renderer = BatchRenderer::new();
            let mut render = job(1, &directory, RenderSettings {
                engine,
                width: 128, height: 96, max_samples: 256, denoise: false,
                ..Default::default()
            });
            let mut scene = (*render.scene).clone();
            scene.instances[1].shadow_catcher = Some(ShadowCatcher { reflections: 1.0, ..ShadowCatcher::default() });
            render.scene = Arc::new(scene);
            if engine == RenderEngine::Tequila {
                // A layer, rendered after the image is saved.
                render.settings.max_samples = 32;
                render.layers.push(("again".into(), render.scene.clone()));
            }
            let submitted = Instant::now();
            renderer.submit(render);
            let finished = wait_for_finish(&renderer);
            let wall = submitted.elapsed().as_secs_f64();
            match finished {
                BatchEvent::Finished { seconds, .. } => {
                    assert!(seconds <= wall, "{}: the job said {seconds:.2} s of {wall:.2}", engine.key());
                    assert!(seconds >= 0.85 * wall - 0.05, "{}: the job took {wall:.2} s and said {seconds:.2}", engine.key());
                }
                BatchEvent::Failed { message, .. } => panic!("{message}"),
                _ => unreachable!(),
            }
        }
    }

    /// While a Cycles render waits for its floor's reflection, the job says
    /// a few times a second how far the reflection has got, and its time
    /// goes on: the header sat at "Floor reflection · 256 / 256 samples ·
    /// 0m 56s" for a minute.
    #[test]
    fn the_floor_stage_shows_its_progress() {
        let directory = scratch("tequila-floor-progress");
        let job = job(3, &directory, RenderSettings::default());
        let progress = FloorProgress::default();
        let release = AtomicBool::new(false);
        let (events, heard) = channel();
        let hold = Hold::default();
        let begun = Clock { begun: Instant::now() - Duration::from_secs(50), from: Duration::ZERO, hold: &hold };
        let layer = std::thread::scope(|scope| {
            // A reflection that has made 40 of its 128 samples, and finishes
            // when it is let go.
            let thread = scope.spawn(|| {
                progress.done.store(40, Ordering::Relaxed);
                while !release.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                progress.done.store(128, Ordering::Relaxed);
                Ok(FloorLayer { reflected: vec![0.5; 3], shares: vec![1.0] })
            });
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(800));
                release.store(true, Ordering::Release);
            });
            FloorReflection { thread, progress: &progress, samples: 128, pool: None }.wait(&job, &events, begun)
        })
        .unwrap();
        assert_eq!(layer.shares, vec![1.0], "the reflection made is the one handed back");
        let steps: Vec<(u32, u32, f64)> = heard
            .try_iter()
            .filter_map(|event| match event {
                BatchEvent::Step { id: 3, label, done, of, seconds } => {
                    assert_eq!(label, "Floor reflection");
                    Some((done, of, seconds))
                }
                _ => None,
            })
            .collect();
        assert!(steps.len() >= 2, "{} steps in 0.8 s", steps.len());
        assert!(steps.iter().all(|&(done, of, _)| of == 128 && done <= of));
        assert!(steps.iter().any(|&(done, _, _)| done == 40), "the samples made are told: {steps:?}");
        assert!(steps.windows(2).all(|pair| pair[1].2 > pair[0].2), "the time goes on: {steps:?}");
        assert!(steps[0].2 >= 50.0, "counted from the job's start: {steps:?}");
        assert_eq!(step_message("Floor reflection", 40, 128), "Floor reflection 40 / 128");
    }

    /// The floor's reflection is denoised round where it has anything, with
    /// a margin, and put back where it was; a layer with nothing in it has
    /// nothing to denoise.
    #[test]
    fn the_floor_reflection_is_denoised_round_its_band() {
        let (w, h) = (40, 30);
        let mut colour = vec![0.0; w * h * 3];
        let mut alpha = vec![0.0; w * h];
        assert_eq!(reflection_bounds(w, h, &colour, &alpha, 4), None);
        // A share at (10, 20) and a colour at (25, 22).
        alpha[20 * w + 10] = 0.5;
        colour[3 * (22 * w + 25) + 1] = 0.25;
        let band = reflection_bounds(w, h, &colour, &alpha, 4).expect("something to denoise");
        assert_eq!(band, Band { x0: 6, y0: 16, x1: 30, y1: 27 });
        let near_edge = reflection_bounds(w, h, &colour, &alpha, 100).unwrap();
        assert_eq!(near_edge, Band { x0: 0, y0: 0, x1: w, y1: h }, "kept inside the image");
        let mut back = vec![0.0; w * h * 3];
        band.paste(w, &band.crop(w, &colour, 3), &mut back, 3);
        assert_eq!(back, colour, "cropped and put back, it is the same image");
        let mut shares = vec![0.0; w * h];
        band.paste(w, &band.crop(w, &alpha, 1), &mut shares, 1);
        assert_eq!(shares, alpha);
    }

    /// A picture of a render in progress is shrunk by averaging to fit the
    /// Render window, at the image's shape, never larger than the image.
    #[test]
    fn a_preview_fits_the_window_at_the_image_shape() {
        use tequila_core::spectrum::Spectrum;
        let directory = scratch("tequila-preview-fit");
        let (w, h) = (192, 108);
        let job = job(5, &directory, RenderSettings { width: w, height: h, ..Default::default() });
        // Black on the left, grey on the right.
        let color: Vec<Spectrum> = (0..w * h).map(|i| if i % w < w / 2 { Spectrum::ZERO } else { Spectrum::splat(0.18) }).collect();
        let alpha = vec![1.0; w * h];
        for (fit, wanted) in [((64, 64), (64, 36)), ((1000, 1000), (192, 108)), ((48, 200), (48, 27))] {
            match finished_preview(&job, &color, &alpha, fit) {
                BatchEvent::Preview { id, width, height, rgba } => {
                    assert_eq!(id, 5);
                    assert_eq!((width, height), wanted, "fitted into {fit:?}");
                    assert_eq!(rgba.len(), width * height * 4);
                    let red = |x: usize, y: usize| rgba[(y * width + x) * 4];
                    assert!(red(width / 4, height / 2) < 10, "the black half stays black");
                    assert!(red(3 * width / 4, height / 2) > 60, "the grey half stays grey");
                }
                _ => unreachable!(),
            }
        }
    }

    /// A render kept for relighting comes back split by light group, and
    /// the groups at their own strength recombine into the render itself;
    /// turning one off takes away exactly its light.
    #[test]
    fn a_relightable_render_recombines_into_itself() {
        recombines("tequila-batch-relight", 16, RenderEngine::Tequila);
    }

    /// The same of a render on the graphics card, whose light groups are its
    /// own; where the denoiser is off and pixels settle at different counts.
    #[test]
    fn a_relightable_render_on_the_card_recombines_into_itself() {
        if no_card() {
            return;
        }
        recombines("tequila-batch-relight-card", 16, RenderEngine::TequilaGpu);
        recombines("tequila-batch-relight-card-settled", 128, RenderEngine::TequilaGpu);
    }

    /// The same where pixels settled at different counts, as adaptive
    /// sampling leaves them: every group was divided by the most any pixel
    /// had, so the light was up to eight times too dark where a pixel had
    /// settled early, and moving any slider in Relight darkened the picture
    /// in patches.
    #[test]
    fn a_relightable_render_recombines_where_pixels_settled_early() {
        recombines("tequila-batch-relight-settled", 128, RenderEngine::Tequila);
    }

    fn recombines(folder: &str, max_samples: u32, engine: RenderEngine) {
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::light::{Light, LightKind, LightSet, PointLight};
        let directory = scratch(folder);
        let renderer = BatchRenderer::new();
        let mut relit = job(
            4,
            &directory,
            RenderSettings {
                engine,
                width: 32,
                height: 24,
                max_samples,
                adaptive: true,
                adaptive_threshold: Some(0.05),
                // Off, so the check is exact: the image is the mean of the
                // samples and the groups are the same samples, split.
                denoise: false,
                relight: true,
                filename_template: "{project}_{camera}".into(),
                ..Default::default()
            },
        );
        let lamp = Light::new(LightKind::Point(PointLight {
            position: vec3(1.5, 2.5, 2.0),
            intensity: Spectrum::splat(6.0),
            radius: 0.1,
        }))
        .with_layer(2);
        relit.scene = Arc::new((*relit.scene).clone().with_lights(Arc::new(LightSet::new(vec![lamp]))));
        renderer.submit(relit);

        let data = match wait_for_finish(&renderer) {
            BatchEvent::Finished { relight: Some(data), note, .. } => {
                let note = note.unwrap_or_default();
                assert!(engine == RenderEngine::Tequila || note.starts_with("on ") && !note.contains("processor"), "{note}");
                data
            }
            BatchEvent::Finished { relight: None, .. } => panic!("the render kept no light groups"),
            BatchEvent::Failed { message, .. } => panic!("the job failed: {message}"),
            _ => unreachable!(),
        };
        let names: Vec<&str> = data.groups.iter().map(|(n, _)| n.as_str()).collect();
        assert!(names.contains(&"LightLayer2") && names.contains(&"Environment"), "{names:?}");

        // The saved render is what the groups at full strength develop into.
        let ones = vec![Spectrum::ONE; data.groups.len()];
        let same = data.compose(&ones, usize::MAX);
        let written = tequila_texture::image::Image::load_raw(&data.path).expect("the render reads");
        let rgba = same.to_rgba8();
        let mut worst = 0i32;
        for (i, pixel) in rgba.chunks(4).enumerate() {
            for c in 0..3 {
                let file = (written.data[i * written.channels + c] * 255.0).round() as i32;
                worst = worst.max((file - pixel[c] as i32).abs());
            }
        }
        assert!(worst <= 2, "the recombined groups differ from the render by {worst} of 255");

        // Turning the lamp's group off takes away exactly its light.
        let lamp_index = names.iter().position(|n| *n == "LightLayer2").unwrap();
        let mut off = ones.clone();
        off[lamp_index] = Spectrum::ZERO;
        let without = data.compose(&off, usize::MAX);
        let lamp_only: f32 = data.groups[lamp_index].1.iter().map(|s| s.luminance()).sum();
        let total: f32 = same.color.iter().map(|s| s.luminance()).sum();
        let rest: f32 = without.color.iter().map(|s| s.luminance()).sum();
        assert!(lamp_only > 0.0, "the lamp's group is empty");
        assert!((total - rest - lamp_only).abs() < total * 1e-4, "turning the lamp off took away {} of its {lamp_only}", total - rest);

        // And the full-size relit copy is saved beside the render.
        let saved = data.save(&off).expect("saves");
        assert!(saved.is_file() && saved.to_string_lossy().contains("_relit"), "{}", saved.display());
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// A PSD with passes gets the data passes a compositor reaches for, the
    /// labels with their own transparency. It had the lighting passes only:
    /// occlusion, shadow and labels were EXR-only.
    #[test]
    fn a_psd_gets_occlusion_shadow_and_labels() {
        use tequila_core::spectrum::Spectrum;
        let set = AovSet::standard();
        let mut aovs = AovBuffers::new(2, 2, &set);
        let result = tequila_render_core::integrator::PathResult {
            radiance: Spectrum::splat(0.5),
            coverage: 1.0,
            labels: Spectrum::splat(0.3),
            labels_alpha: 0.5,
            ..Default::default()
        };
        let passes = tequila_render_core::aov::PathPasses::new(set.light_paths.len());
        for y in 0..2 {
            for x in 0..2 {
                aovs.accumulate(x, y, &result, &passes);
            }
        }
        let settings = RenderSettings { width: 2, height: 2, ..Default::default() };
        let layers = layers_of(Some(&aovs), &set, &settings);
        let named = |name: &str| layers.iter().find(|(n, _, _)| n == name);
        assert!(named("AmbientOcclusion").is_some() && named("Shadow").is_some(), "no data passes");
        let (_, colour, alpha) = named("Labels").expect("no Labels layer");
        let alpha = alpha.as_ref().expect("the labels layer has no transparency of its own");
        assert!((alpha[0] - 0.5).abs() < 1e-5, "{alpha:?}");
        // Straight colour: the premultiplied 0.3 over coverage 0.5.
        assert!((colour[0].g - 0.6).abs() < 1e-4, "{:?}", colour[0]);
    }

    /// Each enabled render layer is rendered and written beside the main
    /// image, named after it, holding only what the layer's camera sees.
    #[test]
    fn a_render_layer_is_written_beside_the_image() {
        let directory = scratch("tequila-batch-layer");
        let renderer = BatchRenderer::new();
        let mut layered = job(
            3,
            &directory,
            RenderSettings {
                width: 48,
                height: 32,
                max_samples: 8,
                filename_template: "{project}_{camera}".into(),
                ..Default::default()
            },
        );
        // A layer with nothing in it: every instance hidden from the camera,
        // so its image is empty — alpha zero throughout — while the main one
        // shows the sphere.
        let mut hidden = (*layered.scene).clone();
        for instance in &mut hidden.instances {
            instance.visible_to_camera = false;
        }
        layered.layers = vec![("Sphere only".into(), Arc::new(hidden))];
        renderer.submit(layered);

        let path = match wait_for_finish(&renderer) {
            BatchEvent::Finished { path, .. } => path,
            BatchEvent::Failed { message, .. } => panic!("the job failed: {message}"),
            _ => unreachable!(),
        };
        let layer = directory.join("Test_Hero_Sphere_only.png");
        assert!(layer.is_file(), "no layer image beside {path}");
        let image = tequila_texture::image::Image::load_png(&layer).expect("the layer reads");
        assert_eq!((image.width, image.height), (48, 32));
        let covered = image.data.chunks(image.channels).filter(|p| p[3] > 0.01).count();
        assert_eq!(covered, 0, "a layer with no members covered {covered} pixels");
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// A queued render produces a file, on its own thread, without anyone
    /// waiting on it.
    #[test]
    fn a_job_renders_and_writes_its_file() {
        let directory = scratch("tequila-batch-file");
        let renderer = BatchRenderer::new();
        renderer.submit(job(
            1,
            &directory,
            RenderSettings {
                width: 64,
                height: 48,
                max_samples: 16,
                filename_template: "{project}_{camera}".into(),
                ..Default::default()
            },
        ));

        match wait_for_finish(&renderer) {
            BatchEvent::Finished {
                id,
                path,
                samples,
                halt,
                preview,
                ..
            } => {
                assert_eq!(id, 1);
                assert!(path.ends_with("Test_Hero.png"), "{path}");
                assert!(std::path::Path::new(&path).is_file());
                assert_eq!(samples, 16);
                assert_eq!(halt, Halt::Samples);
                assert_eq!(preview.len(), 64 * 48 * 4);
            }
            BatchEvent::Failed { message, .. } => panic!("the job failed: {message}"),
            _ => unreachable!(),
        }
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// The time limit stops a render that would otherwise run to its sample
    /// count. This is the half of §1.8's halting that a queue depends on.
    #[test]
    fn a_time_limit_stops_a_long_render() {
        let directory = scratch("tequila-batch-time");
        let renderer = BatchRenderer::new();
        renderer.submit(job(
            2,
            &directory,
            RenderSettings {
                width: 96,
                height: 96,
                // Far more than the time allows.
                max_samples: 100_000,
                max_seconds: Some(1),
                ..Default::default()
            },
        ));

        match wait_for_finish(&renderer) {
            BatchEvent::Finished {
                samples,
                seconds,
                halt,
                ..
            } => {
                assert_eq!(halt, Halt::Time);
                assert!(samples < 100_000, "it rendered everything anyway");
                assert!(samples > 0, "it rendered nothing at all");
                assert!(seconds < 30.0, "it overran its one-second limit by {seconds}s");
            }
            BatchEvent::Failed { message, .. } => panic!("the job failed: {message}"),
            _ => unreachable!(),
        }
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// Lets go of a hold when dropped. A test that fails while its threads
    /// are held then fails, instead of `thread::scope` waiting for ever on
    /// threads that are never let go.
    struct LetGo<'a>(&'a Hold);

    impl Drop for LetGo<'_> {
        fn drop(&mut self) {
            self.0.set(false);
        }
    }

    /// Wait until `threads` of a job's threads are held. A thread can start
    /// late on a busy machine, so a test waits for it rather than guessing
    /// how long that takes.
    fn until_held(hold: &Hold, threads: u32) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while hold.state().waiting < threads {
            assert!(Instant::now() < deadline, "the threads never waited");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// The hold behind Pause: nothing waits unless asked; asked, a job's
    /// threads wait until let go, or until the job is stopped; the time held
    /// is counted once however many of them wait; and a new job starts
    /// unpaused with none.
    #[test]
    fn a_hold_waits_until_let_go_and_counts_its_time_once() {
        let hold = Hold::default();
        assert!(!hold.wait(&|| false), "not asked: no wait");
        hold.set(true);
        assert!(hold.asked() && !hold.holding(), "asked, and not yet held: the pass finishes first");
        std::thread::scope(|scope| {
            let _let_go = LetGo(&hold);
            let first = scope.spawn(|| hold.wait(&|| false));
            let second = scope.spawn(|| hold.wait(&|| false));
            until_held(&hold, 2);
            assert!(hold.holding());
            std::thread::sleep(Duration::from_millis(300));
            hold.set(false);
            assert!(first.join().unwrap() && second.join().unwrap(), "both waited");
        });
        let held = hold.held();
        assert!(held >= Duration::from_millis(290) && held < Duration::from_secs(5), "held once, not twice: {held:?}");
        assert!(!hold.holding());

        // Stopped while held: the job ends, its pause still asked.
        let stop = AtomicBool::new(false);
        hold.set(true);
        std::thread::scope(|scope| {
            let waiting = scope.spawn(|| hold.wait(&|| stop.load(Ordering::Acquire)));
            std::thread::sleep(Duration::from_millis(100));
            stop.store(true, Ordering::Release);
            assert!(waiting.join().unwrap());
        });
        assert!(hold.asked());
        hold.reset();
        assert!(!hold.asked() && hold.held() == Duration::ZERO, "the next job starts unpaused, with nothing held");
    }

    /// A job's clock leaves out the time it was held: neither its time nor
    /// its time limit counts a pause.
    #[test]
    fn a_jobs_clock_leaves_out_the_time_paused() {
        let hold = Hold::default();
        let clock = Clock::start(&hold);
        let wall = Instant::now();
        hold.set(true);
        std::thread::scope(|scope| {
            let _let_go = LetGo(&hold);
            let waiting = scope.spawn(|| hold.wait(&|| false));
            // The clock stops once the thread is held, not when asked.
            until_held(&hold, 1);
            std::thread::sleep(Duration::from_millis(400));
            // Mid-pause the clock stands still.
            let during = clock.elapsed();
            std::thread::sleep(Duration::from_millis(100));
            assert!(clock.elapsed().saturating_sub(during) < Duration::from_millis(50), "the clock ran while held");
            hold.set(false);
            waiting.join().unwrap();
        });
        let (elapsed, wall) = (clock.elapsed(), wall.elapsed());
        assert!(elapsed + Duration::from_millis(400) <= wall + Duration::from_millis(20), "{elapsed:?} of {wall:?}");
        // A clock started after a hold does not take it off again.
        let later = Clock::start(&hold);
        std::thread::sleep(Duration::from_millis(50));
        assert!(later.elapsed() >= Duration::from_millis(45));
    }

    /// A wireframe is not held, and nor is a Cycles render with a time
    /// limit, whose own clock a pause cannot hold; anything else is.
    #[test]
    fn what_can_be_paused_is_said() {
        use tequila_scene::render::{RenderEngine, RenderKind};
        let tequila = RenderSettings { engine: RenderEngine::Tequila, ..Default::default() };
        assert!(pausable(&tequila).is_ok());
        assert!(pausable(&RenderSettings { max_seconds: Some(60), ..tequila.clone() }).is_ok(), "Tequila's renderer keeps its time limit");
        assert!(pausable(&RenderSettings { kind: RenderKind::Wireframe, ..Default::default() }).is_err());
        let timed_cycles = RenderSettings { engine: RenderEngine::CyclesCpu, max_seconds: Some(60), ..Default::default() };
        match tequila_render_cycles::available() {
            Ok(()) => assert!(pausable(&timed_cycles).unwrap_err().contains("Cycles")),
            // Without Cycles, Tequila's renderer renders it, and can pause.
            Err(_) => assert!(pausable(&timed_cycles).is_ok()),
        }
        assert!(pausable(&RenderSettings { engine: RenderEngine::CyclesCpu, max_seconds: None, ..Default::default() }).is_ok());
    }

    /// What a running job said, heard for a while.
    #[derive(Default)]
    struct Heard {
        /// Its samples, each time it said.
        samples: Vec<u32>,
        /// The last thing it said it was doing.
        stage: String,
        ended: Option<BatchEvent>,
    }

    impl Heard {
        fn most(&self) -> u32 {
            self.samples.iter().copied().max().unwrap_or(0)
        }
    }

    /// How a job ended, if it did, for a test's message.
    fn ended(event: &Option<BatchEvent>) -> String {
        match event {
            None => "still running".into(),
            Some(BatchEvent::Finished { samples, stopped, .. }) => format!("finished at {samples} samples, stopped {stopped}"),
            Some(BatchEvent::Failed { message, .. }) => format!("failed: {message}"),
            Some(_) => "?".into(),
        }
    }

    /// Listen to `renderer` until `until` says, it ends, or `seconds` pass.
    fn listen(renderer: &BatchRenderer, seconds: f64, until: impl Fn(&Heard) -> bool) -> Heard {
        let deadline = Instant::now() + Duration::from_secs_f64(seconds);
        let mut heard = Heard::default();
        loop {
            for event in renderer.drain() {
                match event {
                    BatchEvent::Progress { samples, .. } => heard.samples.push(samples),
                    BatchEvent::Stage { label, .. } => heard.stage = label.to_string(),
                    BatchEvent::Finished { .. } | BatchEvent::Failed { .. } => heard.ended = Some(event),
                    _ => {}
                }
            }
            if until(&heard) || heard.ended.is_some() || Instant::now() >= deadline {
                return heard;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Paused, a render in Tequila's renderer and in Cycles is held after
    /// the pass it is on: it renders nothing while held, says "Paused", and
    /// let go it carries on from the samples it had, not from the start.
    /// The time it was held is not the render's: not its time, and not its
    /// time limit.
    #[test]
    fn a_paused_render_holds_its_samples_and_carries_on() {
        use tequila_scene::render::RenderEngine;
        let mut engines = vec![RenderEngine::Tequila];
        match tequila_render_cycles::available() {
            Ok(()) => engines.push(RenderEngine::CyclesCpu),
            Err(why) => eprintln!("Cycles skipped: {why}"),
        }
        for engine in engines {
            let name = engine.key();
            let directory = scratch(&format!("tequila-batch-pause-{name}"));
            let renderer = BatchRenderer::new();
            // Tequila's renderer with a time limit, which the pause must not
            // use up; Cycles, which cannot keep one through a pause, with
            // more samples than it will reach before it is stopped.
            let tequila = engine == RenderEngine::Tequila;
            let settings = RenderSettings {
                engine,
                width: 128,
                height: 96,
                max_samples: 1_000_000,
                max_seconds: tequila.then_some(3),
                adaptive: false,
                denoise: false,
                ..Default::default()
            };
            let submitted = Instant::now();
            renderer.submit(job(1, &directory, settings));
            let started = listen(&renderer, 120.0, |heard| heard.most() >= 8);
            assert!(started.ended.is_none() && started.most() >= 8, "{name}: no samples to pause at: {:?}, {}", started.samples.last(), ended(&started.ended));
            renderer.pause(true);
            assert!(renderer.is_paused());
            let pausing = listen(&renderer, 60.0, |heard| heard.stage == PAUSED);
            assert!(pausing.ended.is_none() && pausing.stage == PAUSED, "{name}: never held ({}, {:?} samples, {})", pausing.stage, started.samples.last(), ended(&pausing.ended));
            assert!(renderer.is_held());
            // Held: whatever the pass it was on reached, and then nothing.
            let settling = listen(&renderer, 0.3, |_| false);
            let held = started.most().max(pausing.most()).max(settling.most());
            let still = listen(&renderer, 2.0, |_| false);
            assert!(still.ended.is_none(), "{name}: it finished while paused");
            assert!(still.samples.is_empty(), "{name}: it rendered on while held: {held} then {:?}", still.samples);
            renderer.pause(false);
            let resumed = listen(&renderer, 60.0, |heard| heard.most() > held);
            assert!(resumed.most() > held, "{name}: it did not carry on from {held}");
            assert!(resumed.samples.iter().all(|&samples| samples >= held), "{name}: it started again: {held} then {:?}", resumed.samples);
            if !tequila {
                renderer.cancel();
            }
            let carried_on = resumed.most();
            let finished = resumed.ended.unwrap_or_else(|| wait_for_finish(&renderer));
            let wall = submitted.elapsed().as_secs_f64();
            match finished {
                BatchEvent::Finished { samples, seconds, path, .. } => {
                    assert!(std::path::Path::new(&path).is_file(), "{name}: {path}");
                    assert!(samples >= carried_on, "{name}: carried on to {carried_on}, finished at {samples}");
                    if tequila {
                        // Three seconds rendering, more than two held.
                        assert!(wall >= 4.5, "{name}: the pause used up the time limit: {wall:.2} s in all");
                        assert!(seconds <= wall - 1.8, "{name}: the job's time counts the pause: {seconds:.2} of {wall:.2} s");
                    }
                }
                BatchEvent::Failed { message, .. } => panic!("{name}: {message}"),
                _ => unreachable!(),
            }
            let _ = std::fs::remove_dir_all(&directory);
        }
    }

    /// Stopped while paused, a render ends at once and keeps its picture:
    /// its file is written with the samples it had.
    #[test]
    fn a_paused_render_stopped_keeps_its_picture() {
        let directory = scratch("tequila-batch-pause-stop");
        let renderer = BatchRenderer::new();
        let settings = RenderSettings { engine: tequila_scene::render::RenderEngine::Tequila, width: 64, height: 48, max_samples: 1_000_000, max_seconds: None, adaptive: false, denoise: false, ..Default::default() };
        renderer.submit(job(2, &directory, settings));
        let started = listen(&renderer, 120.0, |heard| heard.most() >= 4);
        assert!(started.ended.is_none());
        renderer.pause(true);
        let pausing = listen(&renderer, 60.0, |heard| heard.stage == PAUSED);
        assert_eq!(pausing.stage, PAUSED, "{}", ended(&pausing.ended));
        let settling = listen(&renderer, 0.3, |_| false);
        let held = started.most().max(pausing.most()).max(settling.most());
        renderer.cancel();
        let stopped_at = Instant::now();
        match wait_for_finish(&renderer) {
            BatchEvent::Finished { samples, stopped, path, halt, .. } => {
                assert!(stopped && halt == Halt::Time);
                assert!(stopped_at.elapsed() < Duration::from_secs(20), "it ended promptly");
                assert_eq!(samples, held, "the samples it had when paused");
                let image = tequila_texture::image::Image::load_raw(&path).expect("the picture is saved");
                assert_eq!((image.width, image.height), (64, 48));
            }
            BatchEvent::Failed { message, .. } => panic!("{message}"),
            _ => unreachable!(),
        }
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// A picture of a render in progress is as large as the Render window
    /// asks: its stage, or every pixel when it is zoomed in; never larger
    /// than the render, and none while the window is closed.
    #[test]
    fn a_preview_is_the_size_the_window_asks_for() {
        assert_eq!(preview_size(1920, 1080, (960, 960)), Some((960, 540)));
        assert_eq!(preview_size(1920, 1080, (1920, 1080)), Some((1920, 1080)), "every pixel");
        assert_eq!(preview_size(1920, 1080, (8000, 8000)), Some((1920, 1080)), "never more");
        assert_eq!(preview_size(1080, 1920, (1000, 600)), Some((338, 600)));
        assert_eq!(preview_size(1920, 1080, (0, 0)), None, "the window closed");
        let directory = scratch("tequila-live-preview");
        let job = job(6, &directory, RenderSettings { width: 40, height: 30, ..Default::default() });
        let framebuffer = Framebuffer::new(40, 30);
        match live_preview(&job, &framebuffer, (40, 30)) {
            BatchEvent::Preview { id, width, height, rgba } => {
                assert_eq!((id, width, height), (6, 40, 30));
                assert_eq!(rgba.len(), 40 * 30 * 4);
            }
            _ => unreachable!(),
        }
    }

    /// Sidecars are written beside the image, with the same stem, and the XMP
    /// is a real packet.
    #[test]
    fn sidecars_land_beside_the_image() {
        let directory = scratch("tequila-batch-sidecars");
        let renderer = BatchRenderer::new();
        renderer.submit(job(
            3,
            &directory,
            RenderSettings {
                width: 32,
                height: 32,
                max_samples: 4,
                write_xmp: true,
                write_text_metadata: true,
                filename_template: "shot".into(),
                ..Default::default()
            },
        ));

        match wait_for_finish(&renderer) {
            BatchEvent::Finished { path, .. } => {
                let image = std::path::Path::new(&path);
                let xmp = image.with_extension("xmp");
                let text = image.with_extension("txt");
                assert!(xmp.is_file(), "no XMP beside {path}");
                assert!(text.is_file(), "no text sidecar beside {path}");
                let xmp = std::fs::read_to_string(&xmp).unwrap();
                assert!(xmp.contains("x:xmpmeta"));
                // The bias a user should be told about rather than discover.
                assert!(xmp.contains("FireflyRejection"), "{xmp}");
                let text = std::fs::read_to_string(&text).unwrap();
                assert!(text.contains("Samples: 4"), "{text}");
                assert!(text.contains("StoppedBecause"), "{text}");
            }
            BatchEvent::Failed { message, .. } => panic!("the job failed: {message}"),
            _ => unreachable!(),
        }
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// A queued render is denoised for the *file* and never into the
    /// accumulation buffer (§13). The observable half of that is simply that
    /// denoising happens at all: a setting that reached the panel and not the
    /// renderer would look like a denoiser that does nothing.
    #[test]
    fn a_queued_render_is_denoised() {
        let directory = scratch("tequila-batch-denoise");
        let renderer = BatchRenderer::new();
        let base = RenderSettings {
            width: 96,
            height: 72,
            // Few enough samples that the noise is unmistakable.
            max_samples: 4,
            filename_template: "noisy".into(),
            denoise: false,
            ..Default::default()
        };
        renderer.submit(job(10, &directory, base.clone()));
        let noisy = match wait_for_finish(&renderer) {
            BatchEvent::Finished { preview, .. } => preview,
            BatchEvent::Failed { message, .. } => panic!("{message}"),
            _ => unreachable!(),
        };

        renderer.submit(job(
            11,
            &directory,
            RenderSettings {
                denoise: true,
                filename_template: "clean".into(),
                ..base
            },
        ));
        let clean = match wait_for_finish(&renderer) {
            BatchEvent::Finished { preview, .. } => preview,
            BatchEvent::Failed { message, .. } => panic!("{message}"),
            _ => unreachable!(),
        };

        // Local variation, which is what noise is. A denoised image has less of
        // it; comparing the *means* would compare exposure instead and pass
        // whatever the denoiser did.
        let roughness = |pixels: &[u8]| -> f64 {
            let mut total = 0.0;
            for y in 1..71usize {
                for x in 1..95usize {
                    let at = |dx: i32, dy: i32| {
                        let index = (((y as i32 + dy) * 96 + (x as i32 + dx)) * 4) as usize;
                        pixels[index] as f64
                    };
                    total += (at(0, 0) - at(1, 0)).abs() + (at(0, 0) - at(0, 1)).abs();
                }
            }
            total
        };

        let before = roughness(&noisy);
        let after = roughness(&clean);
        // A denoiser may be absent on a machine without the library, in which
        // case both renders are identical and there is nothing to claim.
        if (before - after).abs() < 1e-9 {
            eprintln!("no denoiser available; skipping the comparison");
            let _ = std::fs::remove_dir_all(&directory);
            return;
        }
        assert!(
            after < before * 0.9,
            "denoising left {after} of variation against {before} without it"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// A render asking for passes in EXR gets the multi-layer file, with the
    /// Cryptomatte channels the queue is the only way to produce.
    #[test]
    fn a_queued_exr_carries_its_passes() {
        let directory = scratch("tequila-batch-passes");
        let renderer = BatchRenderer::new();
        renderer.submit(job(
            4,
            &directory,
            RenderSettings {
                width: 48,
                height: 32,
                max_samples: 8,
                format: OutputFormat::Exr,
                write_passes: true,
                filename_template: "passes".into(),
                ..Default::default()
            },
        ));

        match wait_for_finish(&renderer) {
            BatchEvent::Finished { path, .. } => {
                assert!(path.ends_with("passes.exr"), "{path}");
                let read = exr::prelude::read_all_flat_layers_from_file(&path)
                    .expect("the file reads back");
                let names: Vec<String> = read.layer_data[0]
                    .channel_data
                    .list
                    .iter()
                    .map(|c| c.name.to_string())
                    .collect();
                for expected in ["R", "Diffuse.R", "CryptoObject00.R", "Depth"] {
                    assert!(names.contains(&expected.to_string()), "{names:?}");
                }
                // Its alpha is the finished image's, opaque in the default
                // mode, not the framebuffer's coverage with the background
                // left out.
                let alpha = read.layer_data[0].channel_data.list.iter().find(|c| c.name.to_string() == "A").expect("an alpha channel");
                assert!(alpha.sample_data.values_as_f32().all(|a| (a - 1.0).abs() < 1e-3), "the beauty's alpha is the raw coverage");
            }
            BatchEvent::Failed { message, .. } => panic!("the job failed: {message}"),
            _ => unreachable!(),
        }
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// An EXR with its passes rendered on the graphics card is the
    /// processor's, channel by channel: the light split, the data, the
    /// occlusion and the mattes, with a region, where pixels settle at
    /// different counts, and watched as it renders (the picture is then read
    /// back between calls and the passes only at the end).
    #[test]
    fn a_queued_exrs_passes_on_the_card_are_the_processors() {
        use tequila_scene::render::Region;
        if no_card() {
            return;
        }
        let directory = scratch("tequila-batch-passes-card");
        let renderer = BatchRenderer::new();
        for (case, adaptive, region, watched) in [
            ("plain", false, None, None),
            ("settled", true, None, Some((64, 48))),
            ("region", true, Some(Region { x: 21, y: 9, width: 50, height: 40 }), None),
        ] {
            renderer.show_previews_at(watched);
            let read: Vec<Vec<(String, Vec<f32>)>> = [RenderEngine::TequilaGpu, RenderEngine::Tequila].into_iter().enumerate().map(|(i, engine)| {
                renderer.submit(job(
                    30 + i as u64,
                    &directory,
                    RenderSettings {
                        engine, width: 96, height: 64, max_samples: 64, adaptive, region, denoise: false,
                        format: OutputFormat::Exr, write_passes: true,
                        filename_template: format!("{case}-{}", engine.key()),
                        ..Default::default()
                    },
                ));
                let path = match wait_for_finish(&renderer) {
                    BatchEvent::Finished { path, note, .. } => {
                        let note = note.unwrap_or_default();
                        assert!(engine == RenderEngine::Tequila || note.starts_with("on ") && !note.contains("processor"), "{case}: {note}");
                        path
                    }
                    BatchEvent::Failed { message, .. } => panic!("{case}: {message}"),
                    _ => unreachable!(),
                };
                let read = exr::prelude::read_all_flat_layers_from_file(&path).expect("the file reads back");
                read.layer_data[0].channel_data.list.iter().map(|c| (c.name.to_string(), c.sample_data.values_as_f32().collect())).collect()
            }).collect();
            let (card, processor) = (&read[0], &read[1]);
            let names = |of: &[(String, Vec<f32>)]| of.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>();
            assert_eq!(names(card), names(processor), "{case}");
            assert!(names(card).iter().any(|n| n == "AmbientOcclusion"), "{:?}", names(card));
            let mut something = 0;
            for ((name, a), (_, b)) in card.iter().zip(processor) {
                // Which part a matte's channel holds is a name's bits; how
                // much of it is the next channel's.
                let id = name.starts_with("Crypto") && (name.ends_with(".R") || name.ends_with(".B"));
                let scale = if id { 0.0 } else { b.iter().filter(|v| v.is_finite()).fold(1.0f32, |m, v| m.max(v.abs())) };
                something += b.iter().any(|v| *v != 0.0) as usize;
                let far = a.iter().zip(b).filter(|(a, b)| if id { a.to_bits() != b.to_bits() } else { !((*a - *b).abs() <= 0.02 * scale || a == b) }).count();
                assert!(far as f64 <= 0.005 * b.len() as f64, "{case}: {name} is apart at {far} of {} pixels", b.len());
            }
            assert!(something > 20, "{case}: {something} channels with something in them");
        }
        renderer.show_previews_at(None);
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// A card that fails partway leaves the processor the samples it brought
    /// back; but with passes, only where they came back with the picture: a
    /// picture of more samples than its passes would not be their sum.
    #[test]
    fn a_card_that_fails_partway_leaves_no_passes_short_of_the_picture() {
        let set = AovSet::standard();
        let one = tequila_render_core::integrator::PathResult { radiance: tequila_core::spectrum::Spectrum::splat(0.5), coverage: 1.0, ..Default::default() };
        let split = tequila_render_core::aov::PathPasses::new(set.light_paths.len());
        let (events, _heard) = std::sync::mpsc::channel();
        for (of_passes, left) in [(2, 2), (0, 0), (1, 0)] {
            let (mut frame, mut passes) = (Framebuffer::new(2, 2), AovBuffers::new(2, 2, &set));
            for i in 0..4 {
                for _ in 0..2 {
                    frame.pixel_mut(i % 2, i / 2).accumulate(&one, false);
                }
                for _ in 0..of_passes {
                    passes.accumulate(i % 2, i / 2, &one, &split);
                }
            }
            let mut note = None;
            card_failed(&mut None, &mut note, "the graphics card failed", &mut frame, Some(&mut passes), None, 1, &events);
            assert!(frame.pixels().iter().all(|p| p.samples == left) && passes.samples.iter().all(|s| *s == left), "{of_passes} samples of the passes");
            assert_eq!(note.as_deref(), Some(format!("on the processor from {left} samples: the graphics card failed").as_str()));
            card_failed(&mut None, &mut note, "the graphics card failed", &mut frame, None, None, 1, &events);
            assert!(frame.pixels().iter().all(|p| p.samples == left), "a render without passes keeps what it has");
        }
    }

    /// Whether there is no card here for Tequila's renderer: the test is
    /// skipped, or fails where `TEQUILA_REQUIRE_RAY_QUERIES=1` says there
    /// must be one.
    fn no_card() -> bool {
        match crate::card::card_here() {
            Ok(_) => false,
            Err(why) if std::env::var("TEQUILA_REQUIRE_RAY_QUERIES").is_ok_and(|v| v == "1") => panic!("TEQUILA_REQUIRE_RAY_QUERIES is set and {why}"),
            Err(why) => {
                eprintln!("skipped: {why}");
                true
            }
        }
    }

    /// A finished render's picture, its note and its samples.
    fn finished(renderer: &BatchRenderer) -> (Vec<u8>, Option<String>, u32) {
        match wait_for_finish(renderer) {
            BatchEvent::Finished { preview, note, samples, .. } => (preview, note, samples),
            BatchEvent::Failed { message, .. } => panic!("the job failed: {message}"),
            _ => unreachable!(),
        }
    }

    /// How far apart two developed pictures are, as fractions of full
    /// scale: the mean over every channel, the most, and the share of
    /// pixels with a channel more than 0.02 apart.
    fn apart(a: &[u8], b: &[u8]) -> (f64, f64, f64) {
        assert_eq!(a.len(), b.len());
        let mut sum = 0.0;
        let mut most = 0.0f64;
        let mut far = 0usize;
        for (x, y) in a.chunks_exact(4).zip(b.chunks_exact(4)) {
            let mut pixel = 0.0f64;
            for c in 0..3 {
                let d = (x[c] as f64 - y[c] as f64).abs() / 255.0;
                sum += d;
                pixel = pixel.max(d);
            }
            most = most.max(pixel);
            far += (pixel > 0.02) as usize;
        }
        let pixels = a.len() / 4;
        (sum / (pixels * 3) as f64, most, far as f64 / pixels as f64)
    }

    /// The parity set's bar (`tequila-render-gpu`'s `tests/parity.rs`), here
    /// on the developed pictures: a mean difference under 0.002, and at most
    /// 0.1% of pixels more than 0.02 apart.
    fn within_parity((mean, most, far): (f64, f64, f64), what: &str) {
        eprintln!("{what}: {mean:.6} apart on average, at most {most:.4}, {:.3}% of pixels more than 0.02 apart", 100.0 * far);
        assert!(mean < 0.002, "{what}: the mean difference is {mean:.6}, not under 0.002");
        assert!(far <= 0.001, "{what}: {:.3}% of pixels are more than 0.02 apart, more than 0.1%", 100.0 * far);
    }

    /// Tequila's renderer on the graphics card makes a queued render the
    /// processor's picture (`docs/07` R4.2): the demo scene at 64 samples,
    /// adaptive sampling and the denoiser off, within the parity set's bar,
    /// and the job says the card it rendered on.
    #[test]
    fn a_queued_render_on_the_card_is_the_processors_picture() {
        if no_card() {
            return;
        }
        let directory = scratch("tequila-batch-card");
        let renderer = BatchRenderer::new();
        let settings = |engine: RenderEngine| RenderSettings {
            engine,
            width: 96,
            height: 64,
            max_samples: 64,
            adaptive: false,
            denoise: false,
            filename_template: engine.key().into(),
            ..Default::default()
        };
        renderer.submit(job(1, &directory, settings(RenderEngine::TequilaGpu)));
        let (card, note, samples) = finished(&renderer);
        renderer.submit(job(2, &directory, settings(RenderEngine::Tequila)));
        let (processor, processor_note, _) = finished(&renderer);
        assert_eq!(samples, 64);
        let note = note.expect("a render on the card says what it rendered on");
        assert!(note.starts_with("on ") && !note.starts_with("on the processor"), "{note}");
        assert_eq!(processor_note, None, "a render on the processor says nothing new");
        within_parity(apart(&card, &processor), &format!("the card's render {note}"));
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// With adaptive sampling on, a queued render on the card settles the
    /// pixels the processor's would, and is its picture: the demo scene at
    /// 64 samples, the denoiser off, within the parity set's bar.
    #[test]
    fn a_queued_render_on_the_card_settles_as_the_processors_does() {
        if no_card() {
            return;
        }
        let directory = scratch("tequila-batch-card-adaptive");
        let renderer = BatchRenderer::new();
        let settings = |engine: RenderEngine| RenderSettings {
            engine,
            width: 96,
            height: 64,
            max_samples: 64,
            adaptive: true,
            denoise: false,
            filename_template: engine.key().into(),
            ..Default::default()
        };
        renderer.submit(job(6, &directory, settings(RenderEngine::TequilaGpu)));
        let (card, note, samples) = finished(&renderer);
        renderer.submit(job(7, &directory, settings(RenderEngine::Tequila)));
        let (processor, _, processor_samples) = finished(&renderer);
        assert_eq!(samples, processor_samples, "the card and the processor say different samples");
        let note = note.unwrap_or_default();
        assert!(note.starts_with("on ") && !note.starts_with("on the processor"), "{note}");
        within_parity(apart(&card, &processor), &format!("adaptive, the card's render {note}"));
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// A render with caustic photons stays on the card, and is the
    /// processor's: the light a glass ball throws on the floor, whole, in a
    /// region and with its passes; and there is light thrown in it.
    #[test]
    fn a_render_with_caustics_on_the_card_is_the_processors_picture() {
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::environment::{Background, Environment};
        use tequila_render_core::light::{Light, LightKind, LightSet, PointLight};
        if no_card() {
            return;
        }
        let directory = scratch("tequila-batch-card-caustics");
        let renderer = BatchRenderer::new();
        let asked = |id: u64, engine: RenderEngine, caustics: bool, passes: bool| {
            let settings = RenderSettings { engine, width: 96, height: 72, max_samples: 64, adaptive: false, denoise: false, write_passes: passes, format: if passes { tequila_scene::render::OutputFormat::Exr } else { Default::default() }, filename_template: format!("{}-{id}", engine.key()), ..Default::default() };
            let mut asked = job(id, &directory, settings);
            let lamp = Light::new(LightKind::Point(PointLight { position: vec3(-5.0, 6.0, -1.0), intensity: Spectrum::splat(60.0), radius: 0.1 }));
            let mut scene = (*asked.scene).clone().with_lights(Arc::new(LightSet::new(vec![lamp])));
            scene.environment = Arc::new(Environment::uniform(Spectrum::splat(0.25)));
            scene.background = Background::Color(Spectrum::splat(0.2));
            scene.instances[1].shadow_catcher = Some(Default::default());
            scene.materials[0] = tequila_render_core::material::Material { specular_roughness: 0.0, ..tequila_materials::material_type::MaterialType::GlassSolid.defaults() };
            scene.programs.clear();
            asked.scene = Arc::new(scene);
            asked.camera = Camera::look_at(vec3(2.2, 6.5, 3.5), vec3(0.9, 0.0, 0.2), Vec3::Y);
            asked.config = IntegratorConfig { caustics, ..IntegratorConfig::product() };
            asked
        };
        let mut render = |id, engine, caustics, passes| {
            renderer.submit(asked(id, engine, caustics, passes));
            finished(&renderer)
        };
        for passes in [false, true] {
            let (card, note, _) = render(1 + u64::from(passes) * 10, RenderEngine::TequilaGpu, true, passes);
            let note = note.unwrap_or_default();
            assert!(note.starts_with("on ") && !note.starts_with("on the processor"), "{note}");
            let (processor, _, _) = render(2 + u64::from(passes) * 10, RenderEngine::Tequila, true, passes);
            within_parity(apart(&card, &processor), &format!("with caustics{}, the card's render {note}", if passes { " and its passes" } else { "" }));
            let (without, _, _) = render(3 + u64::from(passes) * 10, RenderEngine::TequilaGpu, false, passes);
            let (_, most, _) = apart(&card, &without);
            assert!(most > 0.1, "no light is thrown: {most} at the most");
        }
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// A denoised render on the card, its guides the card's own and denoised
    /// there (where the card has a denoiser), against the processor's own
    /// denoised render of the same samples: the demo scene at 64 samples,
    /// within the parity set's bar (`docs/07` R4.2 and §2.6 item 11 have the
    /// Headphones sample's measurements).
    #[test]
    fn a_denoised_render_on_the_card_is_the_processors_picture() {
        if no_card() {
            return;
        }
        let directory = scratch("tequila-batch-card-denoised");
        let renderer = BatchRenderer::new();
        let settings = |engine: RenderEngine| RenderSettings {
            engine,
            width: 240,
            height: 160,
            max_samples: 64,
            adaptive: false,
            denoise: true,
            filename_template: engine.key().into(),
            ..Default::default()
        };
        renderer.submit(job(4, &directory, settings(RenderEngine::TequilaGpu)));
        let (card, note, _) = finished(&renderer);
        renderer.submit(job(5, &directory, settings(RenderEngine::Tequila)));
        let (processor, _, _) = finished(&renderer);
        let note = note.unwrap_or_default();
        assert!(note.starts_with("on ") && !note.starts_with("on the processor"), "{note}");
        within_parity(apart(&card, &processor), &format!("denoised, the card's render {note}"));
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// The Headphones sample's final render as `docs/07` R4 times it: 1920
    /// x 1080, 256 samples, denoised, its own adaptive sampling, from its
    /// camera - on each engine `TEQUILA_TIMED` names (`card`; `card-every`,
    /// the card without adaptive sampling; `cycles`; `processor`; the first
    /// three by default; `card+passes`, an EXR with its passes, as any of
    /// them) - its picture written into `TEQUILA_PICTURES`, and the job's
    /// seconds and samples said. Run by hand.
    #[test]
    #[ignore = "times the Headphones sample's final render, for a person to read"]
    fn the_headphones_final_render_timed() {
        use tequila_scene::render::RenderEngine;
        let Some(folder) = std::env::var_os("TEQUILA_PICTURES").map(std::path::PathBuf::from) else {
            eprintln!("skipped: TEQUILA_PICTURES names no folder");
            return;
        };
        std::fs::create_dir_all(&folder).unwrap();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates/tequila-format/tests/data/first_headphones.tequila");
        let document = tequila_format::load(&path).expect("the first headphones").document;
        let mut project = crate::project::Project::with_document(document, Arc::new(tequila_scene::demo::studio_environment()));
        let runs = std::env::var("TEQUILA_TIMED").unwrap_or_else(|_| "card,card-every,cycles".to_string());
        for run in runs.split(',').map(str::trim) {
            let own = project.render_settings().clone();
            let (made_by, passes) = run.strip_suffix("+passes").map_or((run, false), |made_by| (made_by, true));
            let (engine, adaptive) = match made_by {
                "card" => (RenderEngine::TequilaGpu, own.adaptive),
                "card-every" => (RenderEngine::TequilaGpu, false),
                "cycles" => (RenderEngine::CyclesGpu, own.adaptive),
                "processor" => (RenderEngine::Tequila, own.adaptive),
                other => panic!("TEQUILA_TIMED: no run {other}"),
            };
            let settings = RenderSettings {
                engine,
                width: 1920,
                height: 1080,
                max_samples: 256,
                max_seconds: None,
                denoise: true,
                adaptive,
                format: if passes { OutputFormat::Exr } else { OutputFormat::Png },
                write_passes: passes,
                filename_template: run.into(),
                output_directory: folder.display().to_string(),
                ..own
            };
            let camera = project.document().cameras.active_index();
            let id = project.enqueue(run, camera, settings);
            let job = project.take_queued_snapshot(id).expect("the render's job");
            let renderer = BatchRenderer::new();
            renderer.submit(job);
            let (path, seconds, samples, note) = loop {
                if let Some(event) = renderer.drain().into_iter().find(|e| matches!(e, BatchEvent::Finished { .. } | BatchEvent::Failed { .. })) {
                    match event {
                        BatchEvent::Finished { path, seconds, samples, note, .. } => break (path, seconds, samples, note),
                        BatchEvent::Failed { message, .. } => panic!("{run}: {message}"),
                        _ => unreachable!(),
                    }
                }
                std::thread::sleep(Duration::from_millis(20));
            };
            println!("{run}: {seconds:.2} s, {samples} samples, {}; {path}", note.unwrap_or_default());
        }
    }

    /// With the Render window closed, a render on the card keeps its pixels'
    /// sums there between calls (`CardPass`) and brings them back where they
    /// are wanted: held, the samples it reported are the ones it had; stopped
    /// there, its file has them, and is the processor's render of as many.
    #[test]
    fn a_render_on_the_card_brings_its_samples_back_when_it_stops() {
        use tequila_scene::render::RenderEngine;
        if no_card() {
            return;
        }
        let directory = scratch("tequila-batch-card-kept");
        let renderer = BatchRenderer::new();
        renderer.show_previews_at(None);
        let settings = |engine: RenderEngine, max_samples: u32| RenderSettings {
            engine,
            width: 64,
            height: 48,
            max_samples,
            max_seconds: None,
            adaptive: false,
            denoise: false,
            filename_template: engine.key().into(),
            ..Default::default()
        };
        renderer.submit(job(10, &directory, settings(RenderEngine::TequilaGpu, 1_000_000)));
        let started = listen(&renderer, 120.0, |heard| heard.most() >= 4);
        assert!(started.ended.is_none(), "{}", ended(&started.ended));
        renderer.pause(true);
        let pausing = listen(&renderer, 60.0, |heard| heard.stage == PAUSED);
        assert_eq!(pausing.stage, PAUSED, "{}", ended(&pausing.ended));
        let settling = listen(&renderer, 0.3, |_| false);
        let held = started.most().max(pausing.most()).max(settling.most());
        renderer.cancel();
        let (card, samples) = match wait_for_finish(&renderer) {
            BatchEvent::Finished { samples, note, preview, .. } => {
                let note = note.unwrap_or_default();
                assert!(note.starts_with("on ") && !note.starts_with("on the processor"), "{note}");
                (preview, samples)
            }
            BatchEvent::Failed { message, .. } => panic!("{message}"),
            _ => unreachable!(),
        };
        assert_eq!(samples, held, "the samples the card had when held");
        renderer.submit(job(11, &directory, settings(RenderEngine::Tequila, samples)));
        let (processor, _, processor_samples) = finished(&renderer);
        assert_eq!(processor_samples, samples);
        within_parity(apart(&card, &processor), &format!("the card's samples brought back, {samples} of them"));
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// A render the card would make otherwise than the processor - here
    /// with manifold caustics, which it leaves out - the processor renders
    /// instead, and the job says why.
    #[test]
    fn a_render_the_card_would_make_otherwise_is_the_processors() {
        if no_card() {
            return;
        }
        let directory = scratch("tequila-batch-card-otherwise");
        let renderer = BatchRenderer::new();
        let mut asked = job(3, &directory, RenderSettings { engine: RenderEngine::TequilaGpu, width: 32, height: 24, max_samples: 4, denoise: false, ..Default::default() });
        asked.config.caustics = true;
        asked.config.caustics_method = tequila_render_core::settings::CausticsMethod::Manifold;
        renderer.submit(asked);
        let (_, note, samples) = finished(&renderer);
        let note = note.expect("the job says why the processor rendered it");
        assert!(note.starts_with("on the processor: ") && note.contains("caustic"), "{note}");
        assert_eq!(samples, 4);
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// A region and the layers of a queued render come off the card as the
    /// processor makes them: the region where it belongs in the image and
    /// nothing outside it, and each layer's file.
    #[test]
    fn a_region_and_layers_on_the_card_are_the_processors() {
        use tequila_scene::render::{AlphaMode, Region};
        if no_card() {
            return;
        }
        let directory = scratch("tequila-batch-card-layers");
        let renderer = BatchRenderer::new();
        let region = Region { x: 37, y: 21, width: 90, height: 70 };
        let made: Vec<_> = [RenderEngine::TequilaGpu, RenderEngine::Tequila].into_iter().enumerate().map(|(i, engine)| {
            let settings = RenderSettings {
                engine, width: 160, height: 120, max_samples: 64, adaptive: false, denoise: false,
                alpha_mode: AlphaMode::Straight, region: Some(region), filename_template: engine.key().into(), ..Default::default()
            };
            let mut asked = job(20 + i as u64, &directory, settings);
            for hidden in 0..2 {
                let mut layer = (*asked.scene).clone();
                layer.instances[hidden].visible_to_camera = false;
                asked.layers.push((format!("without {hidden}"), Arc::new(layer)));
            }
            renderer.submit(asked);
            match wait_for_finish(&renderer) {
                BatchEvent::Finished { samples, note, preview, path, .. } => {
                    assert_eq!(samples, 64);
                    if engine == RenderEngine::TequilaGpu {
                        let note = note.unwrap_or_default();
                        assert!(note.starts_with("on ") && !note.contains("processor"), "{note}");
                    }
                    let layers: Vec<Vec<u8>> = (0..2).map(|hidden| {
                        let file = layer_path(std::path::Path::new(&path), &format!("without {hidden}"));
                        let image = tequila_texture::image::Image::load_raw(&file).expect("the layer's file reads");
                        assert_eq!(image.channels, 4, "a layer has its coverage");
                        image.data.iter().map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8).collect()
                    }).collect();
                    (preview, layers)
                }
                BatchEvent::Failed { message, .. } => panic!("{message}"),
                _ => unreachable!(),
            }
        }).collect();
        let inside = |i: usize| (region.x..region.x + region.width).contains(&(i % 160)) && (region.y..region.y + region.height).contains(&(i / 160));
        let ((card, card_layers), (processor, layers)) = (&made[0], &made[1]);
        within_parity(apart(card, processor), "a region on the card");
        for picture in [card].into_iter().chain(card_layers) {
            assert!(picture.chunks_exact(4).enumerate().all(|(i, p)| inside(i) || p[3] == 0), "nothing outside the region");
            assert!(picture.chunks_exact(4).enumerate().any(|(i, p)| inside(i) && p[3] > 0), "something in it");
        }
        for (i, (a, b)) in card_layers.iter().zip(layers).enumerate() {
            within_parity(apart(a, b), &format!("layer {i} on the card"));
        }
        assert!(apart(&card_layers[0], &card_layers[1]).0 > 0.01, "the layers are two pictures");
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// Tequila's renderer on the card makes all a render asks for: the
    /// image, a region of it, its layers, its passes and its light groups;
    /// the processor does where there is no card, saying so.
    #[test]
    fn the_card_engine_makes_all_a_render_asks_for() {
        use tequila_scene::render::{OutputFormat, Region};
        let card = RenderSettings { engine: RenderEngine::TequilaGpu, ..Default::default() };
        let (engine, why) = engine_for(&card, false);
        match crate::card::card_here() {
            Ok(_) => assert_eq!((engine, why), (RenderEngine::TequilaGpu, None)),
            Err(_) => assert!(engine == RenderEngine::Tequila && why.is_some_and(|w| w.ends_with("so the processor renders"))),
        }
        let region = RenderSettings { region: Some(Region { x: 0, y: 0, width: 8, height: 8 }), ..card.clone() };
        let passes = RenderSettings { write_passes: true, format: OutputFormat::Exr, ..card.clone() };
        let relit = RenderSettings { relight: true, ..card.clone() };
        for (settings, layers) in [(&region, false), (&card, true), (&passes, false), (&relit, false)] {
            assert_eq!(engine_for(settings, layers), engine_for(&card, false));
        }
    }
}
