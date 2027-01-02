//! The render orchestrator.
//!
//! `docs/01-RENDERER-CORE.md` §9.1 states the contract this module exists to
//! enforce:
//!
//! > The UI thread **never** waits on a render. It draws the most recent
//! > completed display texture. If none is ready, it redraws the previous one.
//! > Frame pacing is decoupled from sample production.
//!
//! So rendering happens on its own thread, and the two communicate through a
//! mutex holding the latest finished image plus an atomic generation counter.
//! The UI takes that lock only to clone a small buffer — never while a render
//! is in flight.

use tequila_color::{DisplayPipeline, ImageStyle};
use tequila_core::math::Ray;
use tequila_core::math::Vec3;
use tequila_denoise::{DenoiseSettings, Denoiser, Quality};
use tequila_render_core::camera::Camera;
use tequila_render_core::framebuffer::Framebuffer;
use tequila_render_core::intersect::{Hit, Intersector};
use tequila_render_core::scene::SceneSnapshot;
use tequila_render_core::scheduler::ProgressiveSchedule;
use tequila_render_core::settings::IntegratorConfig;
use tequila_render_cpu::{preview_pass_checked, render_pass_until, Device, EmbreeIntersector, RenderContext};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// What the viewport is showing.
///
/// `TEQUILA_SPEC.md` §1.1 makes the path tracer the viewport, and [`Rendered`]
/// stays the default and the only mode anything is ever shipped from. [`Fast`]
/// exists for the part of the work that is not look development — placing
/// parts, aiming a camera, finding which bracket is which — where an instant
/// picture beats a correct one and the fans should stay quiet. The HUD says
/// which is on, always, because the danger of a preview mode is someone
/// judging a material in it.
///
/// [`Rendered`]: Shading::Rendered
/// [`Fast`]: Shading::Fast
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Shading {
    Rendered,
    #[default]
    Fast,
}

impl Shading {

    /// Where a fast preview stops adding samples.
    ///
    /// It has no random component beyond the pixel jitter, so it stops
    /// improving once the edges are smooth — and then the render thread must
    /// actually go to sleep. Continuing to trace an image that cannot change is
    /// the single most expensive way to display a static picture, and the whole
    /// reason someone reaches for this mode is that the machine was busy.
    pub const FAST_SAMPLE_CAP: u32 = 4;
}

/// What the UI can change about the render.
#[derive(Clone, Debug)]
pub struct RenderRequest {
    pub camera: Camera,
    pub width: usize,
    pub height: usize,
    /// What the integrator runs with, from the Lighting tab.
    ///
    /// The configuration itself rather than the preset name: §1.6's Custom is
    /// the absence of a preset, so a name cannot describe every state the tab
    /// can be in — and the renderer has no business knowing which preset a
    /// configuration came from anyway.
    pub config: IntegratorConfig,
    /// The scene to trace, flattened from the document by
    /// [`tequila_scene::snapshot`].
    ///
    /// Compared by pointer, not by content: comparing two 4,000-instance
    /// snapshots field by field on every frame would cost more than the render
    /// it is trying to avoid, and the app produces a new `Arc` exactly when
    /// the document changes.
    pub scene: Arc<SceneSnapshot>,
    /// Bumped by the app whenever it builds a new scene, so an unchanged
    /// document does not restart the render.
    pub scene_generation: u64,
    pub denoise: bool,
    pub denoise_strength: f32,
    /// Passes between denoises once the camera has settled. One is §9.2's own
    /// decaying policy; larger is a fixed interval the user asked for.
    pub denoise_cadence: u32,
    /// Filter the guides before denoising. `None` leaves it to the sample
    /// count, which is the right call until someone disagrees.
    pub prefilter_guides: Option<bool>,
    /// The document's firefly rejection and clamps, as the final render
    /// applies them. The viewport always rejected and never clamped, so
    /// switching either off changed the saved image and not the preview.
    pub reject_fireflies: bool,
    pub clamp_indirect: Option<f32>,
    pub clamp_direct: Option<f32>,
    /// Set while the user is dragging, which selects the interactive regime.
    pub interacting: bool,
    /// Solid is being drawn by the GPU ([`crate::solid_gpu`]): build the
    /// scene, for picking, but trace nothing.
    pub gpu_solid: bool,
    /// Path traced, or [`Shading::Fast`].
    pub shading: Shading,
    /// Which path tracer draws a Rendered viewport: Tequila's own, or Cycles
    /// ([`crate::cycles_view`]). The final render's choice, so the preview is
    /// the render it previews.
    pub engine: tequila_scene::render::RenderEngine,
    /// The devices Cycles on the graphics card renders the view on, as
    /// Preferences › Rendering chose them ([`crate::render_devices`]): a
    /// change starts the view again on the new ones.
    pub devices: tequila_render_core::devices::Choice,
    /// The render's pixels per point of viewport: one on a standard screen,
    /// the screen's own on a Retina one (`render_scale` in `main.rs`).
    /// `width` and `height` are pixels, which Cycles renders; Tequila's own
    /// renderer traces the points ([`RenderRequest::traced_size`]).
    pub pixels_per_point: f32,
    /// The UV editor's checker, drawn by the processor's Solid on the part
    /// it is on, and what it is, to know when it changes. Only Solid reads
    /// it: the path tracer's picture is the render's.
    pub checker: Option<(u64, Arc<tequila_render_core::preview::PreviewChecker>)>,
    /// When the window asked for this: what a picture of it is timed
    /// against (`view_timing`). Not part of what the request asks for, so
    /// not compared.
    pub submitted: Instant,
}

impl RenderRequest {
    /// The size Tequila's own renderer traces. A pixel per point while the
    /// view moves, stretched over a Retina viewport (or a screen set above
    /// 100%), as it always was: the screen's own pixels are three and a half
    /// times the samples, and the frames that matter then are the quick
    /// ones. Once the view is still, the Rendered view traces the screen's
    /// own pixels when `sharp`, the graphics card denoising them
    /// (`GpuDenoiser`): stretched, the picture was soft beside the panels
    /// around it, and fine print and texture went with it. Without a
    /// graphics card to denoise on, the processor's denoiser took 1.7 s over
    /// each picture at a Retina viewport's size, during which the view could
    /// not begin to move (`retina_viewport_benchmark`), so it stays at a
    /// pixel per point.
    fn traced_size(&self, sharp: bool) -> (usize, usize) {
        if sharp && !self.interacting && self.shading == Shading::Rendered {
            return (self.width.max(1), self.height.max(1));
        }
        // Never more than the pixels asked for: a preview held to the
        // final render's pixels (`preview_pixels` in `main.rs`) has fewer of
        // them than points.
        let points = |n: usize| ((n as f32 / self.pixels_per_point).round() as usize).clamp(1, n.max(1));
        (points(self.width), points(self.height))
    }

    /// Whether the graphics card draws this view straight to the window -
    /// Solid there ([`crate::solid_gpu`]) - and the render thread traces
    /// nothing: its framebuffer stays as it was made, empty, and is never
    /// the viewport's picture.
    fn traces_nothing(&self) -> bool {
        self.shading == Shading::Fast && self.gpu_solid
    }

    /// Whether `other` asks for this picture but for denoising it: the
    /// viewport's denoise switch, which changes what is shown and not what
    /// is traced.
    fn differs_only_in_denoise(&self, other: &RenderRequest) -> bool {
        self.denoise != other.denoise && *self == RenderRequest { denoise: self.denoise, ..other.clone() }
    }

    /// Whether `other` asks for this picture from another camera alone: an
    /// orbit, a pan, a zoom. The scene is the same snapshot - a camera move
    /// bumps the document's generation and keeps the scene.
    fn differs_only_in_camera(&self, other: &RenderRequest) -> bool {
        self.camera != other.camera
            && Arc::ptr_eq(&self.scene, &other.scene)
            && *self == RenderRequest { camera: self.camera, scene_generation: self.scene_generation, ..other.clone() }
    }
}

/// The geometry on screen, to pick against: see [`Orchestrator::picker`].
pub struct Picker {
    intersector: Arc<EmbreeIntersector>,
    /// Solid shading, which sees through what it shows see-through.
    solid: bool,
}

impl Picker {
    /// The scene on screen, which a box drawn over the view (`box_select`)
    /// is judged against: what a click picks from, as it is placed now.
    pub fn scene(&self) -> &SceneSnapshot {
        self.intersector.scene()
    }

    pub fn pick(&self, ray: &Ray) -> Option<Hit> {
        if self.solid {
            return tequila_render_core::preview::intersect_solid(self.intersector.as_ref(), *ray);
        }
        // Through a part's fibres to the part: a click on fur picks the
        // surface it grows on, its face and its edges, which is what the
        // tools that read a pick - face selection, measuring - work with.
        let mut ray = *ray;
        for _ in 0..64 {
            let hit = self.intersector.intersect(&ray)?;
            let scene = self.intersector.scene();
            let fur = scene.instances.get(hit.instance.0 as usize).is_some_and(|i| scene.mesh(i.mesh).fibres.is_some());
            if !fur {
                return Some(hit);
            }
            ray.t_min = hit.t + 1e-5 * hit.t.abs().max(1.0);
        }
        None
    }
}

/// A finished image, ready to upload.
#[derive(Clone, Debug, Default)]
pub struct DisplayImage {
    pub width: usize,
    pub height: usize,
    /// Tightly packed RGBA8.
    pub pixels: Vec<u8>,
    pub samples: u32,
    pub converged_fraction: f32,
    pub samples_per_second: f64,
    pub triangles: usize,
    pub instances: usize,
    pub milliseconds_to_first_pixel: f64,
    pub denoised: bool,
    /// Seconds since accumulation last restarted, which is what the HUD's
    /// elapsed readout means — not since the application started.
    pub elapsed_seconds: f64,
    /// Linear resolution divisor. Above 1 means the viewport is showing an
    /// upsampled reduced-resolution render, which the HUD must say rather than
    /// leave the user wondering why the image looks soft.
    pub resolution_divisor: u32,
    /// Which mode produced this image. The HUD says so, and it is read from
    /// the image rather than from the app's own setting so it can never
    /// describe a frame that was made before the mode changed.
    pub shading: Shading,
    /// The engine that made it: Cycles, or Tequila's own renderer, which
    /// is also what a Cycles that would not start falls back to. The
    /// statistics name it.
    pub engine: tequila_scene::render::RenderEngine,
    /// What the selection's outline drew over: each pixel's index and its
    /// colour before, for a Screenshot of the picture without it. A few
    /// thousand at most, where a copy of the picture would be megabytes on
    /// every frame.
    pub under_outline: Vec<(u32, [u8; 3])>,
    /// When the request this picture answers was made (`view_timing`).
    pub asked: Option<Instant>,
}

impl DisplayImage {
    /// The picture as developed, without the selection's outline: what P's
    /// Screenshot saves.
    pub fn without_outline(&self) -> Vec<u8> {
        let mut pixels = self.pixels.clone();
        for (index, colour) in &self.under_outline {
            let i = *index as usize * 4;
            if let Some(pixel) = pixels.get_mut(i..i + 3) {
                pixel.copy_from_slice(colour);
            }
        }
        pixels
    }
}

/// Equality decides whether a submitted request restarts the render, so it
/// compares the scene by generation rather than by content. Two requests with
/// the same generation describe the same scene by construction — the app bumps
/// it on every document change — and comparing thousands of instances instead
/// would cost more than the restart it avoids.
impl PartialEq for RenderRequest {
    fn eq(&self, other: &Self) -> bool {
        self.camera == other.camera
            && self.width == other.width
            && self.height == other.height
            && self.config == other.config
            && self.scene_generation == other.scene_generation
            && self.denoise == other.denoise
            && self.denoise_strength == other.denoise_strength
            && self.denoise_cadence == other.denoise_cadence
            && self.prefilter_guides == other.prefilter_guides
            && self.reject_fireflies == other.reject_fireflies
            && self.clamp_indirect == other.clamp_indirect
            && self.clamp_direct == other.clamp_direct
            && self.shading == other.shading
            && self.interacting == other.interacting
            && self.engine == other.engine
            && self.devices == other.devices
            && self.pixels_per_point == other.pixels_per_point
            && self.checker.as_ref().map(|c| c.0) == other.checker.as_ref().map(|c| c.0)
    }
}

/// What the viewport says about its engine beyond the frame: Cycles getting
/// ready before it has shown anything, or why it is not being used.
#[derive(Clone, Debug, PartialEq)]
pub enum EngineNote {
    /// Cycles has shown nothing yet; what it says it is doing. The first
    /// render on a graphics card compiles its code, which can take minutes,
    /// and a black view that says nothing reads as a broken one.
    Preparing(String),
    /// Cycles on `engine` could not render, so the viewport uses Tequila's
    /// own renderer, on the processor: why, in Cycles' words.
    FellBack { engine: tequila_scene::render::RenderEngine, why: String },
    /// Cycles renders the view on a stand-in - "CUDA", "the processor" -
    /// while the graphics card's kernels are built, and moves to the card
    /// once they are (`tequila_render_cycles::prepare`).
    StandingIn(String),
}

struct Shared {
    request: Mutex<Option<RenderRequest>>,
    /// See [`EngineNote`]; `None` when there is nothing to say.
    engine_note: Mutex<Option<EngineNote>>,
    /// Whether the render thread keeps a Cycles view, showing or paused.
    keeps_cycles: AtomicBool,
    /// What the Cycles view renders on, in a few words
    /// (`render_devices::session_label`); empty while there is none.
    view_devices: Mutex<String>,
    /// The intersector the render thread most recently built, shared so the UI
    /// can pick against exactly the geometry that is on screen.
    ///
    /// Picking through the same BVH the renderer uses is what stops the
    /// viewport and the Scene tab from disagreeing about what was clicked —
    /// a second, UI-only acceleration structure would be a second thing that
    /// can be out of date.
    intersector: Mutex<Option<Arc<EmbreeIntersector>>>,
    /// Bumped whenever the request changes, so the render thread notices
    /// without polling the request itself.
    request_generation: AtomicU64,
    image: Mutex<DisplayImage>,
    image_generation: AtomicU64,
    /// Set by the UI so a style change can re-tonemap without re-rendering.
    style: Mutex<ImageStyle>,
    /// And what turns the graded values into display code values: the built-in
    /// transform, or an OCIO pipeline. Alongside the style rather than inside
    /// it, because it is a compiled object holding LUT tables and the style is
    /// a small block of numbers the document copies on every edit.
    display: Mutex<DisplayPipeline>,
    /// Which instances are selected, for the outline.
    ///
    /// Its own channel rather than a field of the request, and that is the
    /// whole design decision: request equality is what decides whether the
    /// render restarts, so a selection carried in the request would throw away
    /// every accumulated sample each time somebody clicked a part. It rides
    /// with the style instead, on the `Dirty::Display` path of §9.3 — a
    /// re-develop of what is already there.
    selection: Mutex<Vec<u32>>,
    style_generation: AtomicU64,
    running: AtomicBool,
    paused: AtomicBool,
    parked: AtomicBool,
    wakeup: Condvar,
    wakeup_lock: Mutex<()>,
    /// Told whenever a picture is ready: the window, to put it up then.
    waker: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// Set for the render thread to let go of what it holds on the
    /// graphics card (`Orchestrator::let_go`).
    let_go: AtomicBool,
    /// How many times the next camera went to Cycles before a picture was
    /// put up (see the render thread's loop).
    #[cfg(test)]
    handed_early: AtomicU64,
    /// How many of a moving view's pictures were denoised as the card drew
    /// the next ([`hand_over`]).
    #[cfg(test)]
    handed_over: AtomicU64,
    /// A test's: the card's Cycles kernels are taken to be still being
    /// built, so the view stands in (`tequila_render_cycles::prepare`).
    #[cfg(test)]
    kernels_building: AtomicBool,
}

/// Owns the render thread.
#[derive(Debug)]
pub struct Orchestrator {
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shared").finish_non_exhaustive()
    }
}

impl Orchestrator {
    pub fn new() -> Self {
        let shared = Arc::new(Shared {
            request: Mutex::new(None),
            engine_note: Mutex::new(None),
            keeps_cycles: AtomicBool::new(false),
            view_devices: Mutex::new(String::new()),
            intersector: Mutex::new(None),
            request_generation: AtomicU64::new(0),
            image: Mutex::new(DisplayImage::default()),
            image_generation: AtomicU64::new(0),
            style: Mutex::new(ImageStyle::default()),
            display: Mutex::new(DisplayPipeline::default()),
            selection: Mutex::new(Vec::new()),
            style_generation: AtomicU64::new(0),
            running: AtomicBool::new(true),
            paused: AtomicBool::new(false),
            parked: AtomicBool::new(false),
            wakeup: Condvar::new(),
            wakeup_lock: Mutex::new(()),
            waker: Mutex::new(None),
            let_go: AtomicBool::new(false),
            #[cfg(test)]
            handed_early: AtomicU64::new(0),
            #[cfg(test)]
            handed_over: AtomicU64::new(0),
            #[cfg(test)]
            kernels_building: AtomicBool::new(false),
        });

        let worker = shared.clone();
        let thread = std::thread::Builder::new()
            .name("tequila-render".into())
            .spawn(move || render_loop(worker))
            .expect("failed to spawn the render thread");

        Orchestrator {
            shared,
            thread: Some(thread),
        }
    }

    /// Let go of the Cycles view and the graphics card's denoiser now, paused
    /// or not: a final render is starting, with its own. The picture stays;
    /// the next Rendered view starts Cycles again.
    pub fn let_go(&self) {
        self.shared.let_go.store(true, Ordering::Release);
        self.shared.wake();
    }

    /// What to call whenever a picture is ready.
    pub fn set_waker(&self, wake: impl Fn() + Send + Sync + 'static) {
        *self.shared.waker.lock().unwrap() = Some(Arc::new(wake));
    }

    /// Suspend between passes without invalidating the accumulated image.
    pub fn set_paused(&self, paused: bool) {
        if self.shared.paused.swap(paused, Ordering::AcqRel) != paused {
            self.shared.wake();
        }
    }

    /// When the newest request was made: a picture stamped earlier
    /// ([`DisplayImage::asked`]) is of something before it.
    pub fn latest_asked(&self) -> Option<Instant> {
        self.shared.request.lock().unwrap().as_ref().map(|request| request.submitted)
    }

    /// Hand the render thread a new request.
    pub fn submit(&self, request: RenderRequest) {
        let mut slot = self.shared.request.lock().unwrap();
        if slot.as_ref() == Some(&request) {
            return;
        }
        *slot = Some(request);
        self.shared
            .request_generation
            .fetch_add(1, Ordering::Release);
        drop(slot);
        self.shared.wake();
    }

    /// Change the image style.
    ///
    /// Deliberately separate from [`Self::submit`]: `docs/01` §9.3 classifies
    /// an image-style change as needing no re-render at all, and routing it
    /// through the request would discard every accumulated sample for a
    /// slider drag.
    pub fn set_style(&self, style: ImageStyle) {
        let mut slot = self.shared.style.lock().unwrap();
        if *slot == style {
            return;
        }
        *slot = style;
        self.shared.style_generation.fetch_add(1, Ordering::Release);
        drop(slot);
        self.shared.wake();
    }

    /// Change the display pipeline. Free for the same reason as the style.
    ///
    /// Compared by label rather than by content: a `Processor` holds LUT
    /// tables, and comparing two of them element by element on every frame
    /// would cost more than the re-develop it is trying to avoid. The label is
    /// the selection, and the selection is what changes.
    pub fn set_display(&self, display: DisplayPipeline) {
        let mut slot = self.shared.display.lock().unwrap();
        if slot.label() == display.label() {
            return;
        }
        *slot = display;
        self.shared.style_generation.fetch_add(1, Ordering::Release);
        drop(slot);
        self.shared.wake();
    }

    /// Which instances to outline. Free, for the same reason the style is.
    pub fn set_selection(&self, mut selected: Vec<u32>) {
        selected.sort_unstable();
        let mut slot = self.shared.selection.lock().unwrap();
        if *slot == selected {
            return;
        }
        *slot = selected;
        self.shared.style_generation.fetch_add(1, Ordering::Release);
        drop(slot);
        self.shared.wake();
    }

    /// What a ray through the viewport hits, for selection.
    ///
    /// `None` before the first scene is built, and while the render thread is
    /// mid-rebuild — a click in that window selects nothing, which is right:
    /// there is nothing on screen to have clicked.
    pub fn pick(&self, ray: &Ray) -> Option<Hit> {
        self.picker()?.pick(ray)
    }

    /// What [`Orchestrator::pick`] picks against, held for many rays: the
    /// geometry on screen, taken once rather than for each.
    pub fn picker(&self) -> Option<Picker> {
        let intersector = self.shared.intersector.lock().unwrap().clone()?;
        let solid = self.shared.request.lock().unwrap().as_ref().is_some_and(|r| r.shading == Shading::Fast);
        Some(Picker { intersector, solid })
    }

    /// What the viewport has to say about its engine, if anything.
    pub fn engine_note(&self) -> Option<EngineNote> {
        self.shared.engine_note.lock().unwrap().clone()
    }

    /// What the Rendered view's Cycles renders on, in a few words: "GeForce
    /// RTX 2060", "2 graphics cards", "processor". Empty while there is no
    /// Cycles view.
    pub fn view_devices(&self) -> String {
        self.shared.view_devices.lock().unwrap().clone()
    }

    /// Whether a Cycles view is kept, showing or paused: let go
    /// `CYCLES_KEPT` after the viewport stops showing it.
    #[cfg(test)]
    pub fn keeps_cycles(&self) -> bool {
        self.shared.keeps_cycles.load(Ordering::Acquire)
    }

    /// The most recent finished image, if it has changed since `seen`.
    pub fn take_image(&self, seen: &mut u64) -> Option<DisplayImage> {
        let generation = self.shared.image_generation.load(Ordering::Acquire);
        if generation == *seen {
            return None;
        }
        *seen = generation;
        Some(self.shared.image.lock().unwrap().clone())
    }

    /// What the render thread was last asked for.
    #[cfg(test)]
    pub fn request(&self) -> Option<RenderRequest> {
        self.shared.request.lock().unwrap().clone()
    }

    /// How many times a moved camera went to Cycles before the picture in
    /// hand was put up.
    #[cfg(test)]
    pub fn handed_early(&self) -> u64 {
        self.shared.handed_early.load(Ordering::Acquire)
    }

    /// Take the card's Cycles kernels to be still being built, or not: the
    /// view stands in while they are.
    #[cfg(test)]
    pub fn kernels_building(&self, building: bool) {
        self.shared.kernels_building.store(building, Ordering::Release);
        self.shared.wake();
    }
}

/// Set when the render thread had not stopped as the application quit
/// (`Drop for Orchestrator`), for `main` to end the process at once.
static STUCK_ON_EXIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether a render thread was left running as the application quit.
pub fn stuck_on_exit() -> bool {
    STUCK_ON_EXIT.load(Ordering::Acquire)
}

impl Drop for Orchestrator {
    fn drop(&mut self) {
        self.shared.running.store(false, Ordering::Release);
        self.shared.wake();
        if let Some(thread) = self.thread.take() {
            // Cycles making its kernels for a graphics card - minutes, the
            // first time on a Mac - holds its scene while it does, and the
            // render thread waits for the scene: quitting waited as long,
            // and a window that would not close was force-quit, which reads
            // as a crash. A few seconds, then the application leaves it.
            let deadline = Instant::now() + Duration::from_secs(5);
            while !thread.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            if thread.is_finished() {
                let _ = thread.join();
            } else {
                STUCK_ON_EXIT.store(true, Ordering::Release);
            }
        }
    }
}

impl Default for Orchestrator {
    fn default() -> Self {
        Self::new()
    }
}

/// Everything the render loop rebuilds only when it has to.
struct Built {
    request: RenderRequest,
    /// Whether a still Rendered view traces the screen's own pixels
    /// (`RenderRequest::traced_size`).
    sharp: bool,
    intersector: Arc<EmbreeIntersector>,
    framebuffer: Framebuffer,
    schedule: ProgressiveSchedule,
    context: RenderContext,
    started: Instant,
    first_pixel_ms: Option<f64>,
    /// When the request the framebuffer's picture answers was made: the
    /// request's own, or for a Cycles frame the one Cycles was given.
    asked: Instant,
    /// Whether the picture showing is the framebuffer's, denoised: until
    /// the next denoise is due, it is not covered by a noisier one.
    clean: bool,
    /// Whether the framebuffer's last samples are the graphics card's
    /// (Tequila's renderer there, `crate::card::CardView`).
    card: bool,
    /// Whether the card holds the framebuffer's sums (`docs/07` R4.6):
    /// nothing else has changed it since the card's last call. And when
    /// the card last brought them back.
    card_kept: bool,
    card_read: Instant,
    /// The card brought its sums back for a picture, which is due.
    card_due: bool,
    /// The samples of the card's last picture.
    card_shown: u32,
}

fn render_loop(shared: Arc<Shared>) {
    // Pay the one-off table build before the first frame rather than inside
    // it: §9.2 budgets 100 ms to first pixels, and this costs about half that.
    tequila_materials::energy::prewarm();

    let device = match Device::shared() {
        Ok(device) => device,
        Err(error) => {
            eprintln!("Tequila: {error}");
            return;
        }
    };
    let denoiser = Denoiser::shared().ok();
    let cpu_denoiser: Option<&dyn tequila_denoise::Denoise> = denoiser.as_deref().map(|d| d as &dyn tequila_denoise::Denoise);
    // The GPU denoiser, for frames Cycles made on the graphics card: made
    // the first time one is wanted, and only then.
    let mut gpu_denoiser: Option<Arc<tequila_denoise::GpuDenoiser>> = None;
    let mut finisher = Finisher::new();
    // The view whose smaller sizes the graphics card's denoiser has been
    // made ready for (Tequila's renderer, below).
    let mut warmed: Option<(usize, usize, bool)> = None;
    // Since when the view has been dragged, while it is.
    let mut dragging_since: Option<Instant> = None;

    let mut built: Option<Built> = None;
    let mut seen_request = 0u64;
    let mut seen_style = 0u64;
    let mut style = ImageStyle::default();
    let mut display = DisplayPipeline::default();
    let mut selection: Vec<u32> = Vec::new();
    let mut paused_at: Option<Instant> = None;
    // The Cycles view, kept across requests: making one loads the GPU
    // kernels, which takes a second or two. An engine that would not start is
    // remembered, so the viewport falls back to Tequila's own renderer rather
    // than trying again every frame.
    let mut cycles: Option<crate::cycles_view::CyclesView> = None;
    // The engine and the devices that would not start.
    let mut cycles_failed: Option<(tequila_scene::render::RenderEngine, String)> = None;
    let mut cycles_status = String::new();
    // Why the engine that failed did, and how many frames the Cycles view
    // has shown since it was made: none yet means it is still getting ready.
    let mut cycles_why = String::new();
    let mut cycles_frames = 0u64;
    // Whether the view says what Cycles is doing because a change's picture
    // is late (`CyclesView::overdue`), to take it down with the picture.
    let mut cycles_noted = false;
    // Whether the Cycles view is a stand-in's while the card's kernels are
    // built, and the samples of its last picture put up, with the request
    // it answered. Moved to the card with nothing changed since, that
    // picture is kept up - its samples, the request and the look it
    // answered - until the card's has as many: started again at once, the
    // stand-in's finished picture of the Headphones, 1,008 samples, went
    // to 1 as the view moved to OptiX.
    let mut cycles_stood_in = false;
    let mut cycles_shown: Option<(u32, u64)> = None;
    let mut cycles_kept: Option<(u32, u64, u64)> = None;
    // Tequila's floor reflection under Cycles, refined a sample a frame
    // alongside it, a layer for each view it goes over.
    let mut floors = crate::cycles_view::FloorLayers::default();
    // The light the product throws on the floor, for the renderers that are
    // told of it.
    let mut thrown = crate::thrown_light::ThrownLight::default();
    // Since when the viewport has shown something other than the Cycles view
    // it still keeps; let go after `CYCLES_KEPT`.
    let mut cycles_away: Option<Instant> = None;
    // Tequila's renderer on the graphics card, for a Rendered view on it
    // (`docs/07` R4.3, R4.4): got ready for each scene beside the processor,
    // which draws the view meanwhile. Let go as the Cycles view is.
    let mut card_view = crate::card::CardView::new();
    // The threads the processor stands in on while the card's kernel builds.
    let mut few: Option<rayon::ThreadPool> = None;
    let say = |note: Option<EngineNote>| {
        let mut current = shared.engine_note.lock().unwrap();
        if *current != note {
            *current = note;
        }
    };
    // When the Cycles view was last denoised, how many samples its last frame
    // had (fewer means the view restarted), and whether the picture showing
    // is a denoised one of the current view.
    let mut cycles_denoised_at = Instant::now();
    let mut cycles_wait = Duration::ZERO;
    let mut cycles_clean = false;
    // When a display change last put up an undenoised picture over a
    // denoised Cycles one: denoised again once the changes stop, since a
    // view that has finished sends no new frame that would be.
    let mut restyled: Option<Instant> = None;

    while shared.running.load(Ordering::Acquire) {
        shared.keeps_cycles.store(cycles.is_some(), Ordering::Release);
        {
            let label = match cycles.as_ref() {
                Some(view) => view.devices_label().to_string(),
                None => card_view.card().to_string(),
            };
            let mut said = shared.view_devices.lock().unwrap();
            if *said != label {
                *said = label;
            }
        }
        let request_generation = shared.request_generation.load(Ordering::Acquire);
        let style_generation = shared.style_generation.load(Ordering::Acquire);

        if style_generation != seen_style {
            seen_style = style_generation;
            style = *shared.style.lock().unwrap();
            display = shared.display.lock().unwrap().clone();
            selection.clear();
            selection.extend_from_slice(&shared.selection.lock().unwrap());
            // Re-tonemap the existing accumulation. No samples are discarded:
            // this is the `Dirty::Display` row of §9.3, and it is what makes
            // dragging an exposure slider instant regardless of scene size.
            if let Some(built) = built.as_mut() {
                let engine = made_by(&built.request, cycles.is_some(), built.card);
                publish(
                    &shared,
                    &mut finisher,
                    built,
                    style,
                    &display,
                    &selection,
                    cpu_denoiser,
                    false,
                    engine,
                );
            }
            if cycles.is_some() && cycles_clean {
                restyled = Some(Instant::now());
            }
        }

        // Keep display edits available while paused, but defer scene builds
        // and tracing. Resuming consumes the latest request only.
        // A final render begun: what the viewport holds on the graphics
        // card goes now, rather than ten seconds after it last showed (or
        // never, while the render keeps the viewport paused). The render
        // makes a Cycles session and a denoiser of its own beside it, and
        // with the viewport's kept, a Headphones session came to 12 GB; on
        // a card with memory of its own, two sessions may not fit at all.
        // Showing the Rendered view again starts Cycles again.
        if shared.let_go.swap(false, Ordering::AcqRel) {
            finisher.settle();
            if cycles.take().is_some() {
                shared.keeps_cycles.store(false, Ordering::Release);
                cycles_frames = 0;
                cycles_clean = false;
                floors.clear();
                thrown.clear();
            }
            if let Some(gpu) = gpu_denoiser.take() {
                gpu.release();
            }
            card_view.let_go();
            warmed = None;
            cycles_away = None;
        }
        if shared.paused.load(Ordering::Acquire) {
            finisher.settle();
            if let Some(view) = cycles.as_mut() {
                view.set_paused(true);
            }
            paused_at.get_or_insert_with(Instant::now);
            shared.parked.store(true, Ordering::Release);
            let guard = shared.wakeup_lock.lock().unwrap();
            let _ = shared.wakeup.wait_timeout(guard, Duration::from_millis(100)).unwrap();
            continue;
        }
        shared.parked.store(false, Ordering::Release);
        if let Some(start) = paused_at.take() {
            if let Some(state) = built.as_mut() {
                state.started += start.elapsed();
            }
        }

        if request_generation != seen_request {
            seen_request = request_generation;
            let Some(request) = shared.request.lock().unwrap().clone() else {
                continue;
            };
            // Only the viewport's denoising switched, on its toolbar. That is
            // done to the picture shown, never to the samples (§13), so they
            // are kept, and the picture showing is put up again with it or
            // without it: starting again from one sample to show the same
            // render cleaner or noisier would hide the very difference the
            // switch is there to show.
            if let Some(state) = built.as_mut().filter(|state| state.request.differs_only_in_denoise(&request)) {
                state.request.denoise = request.denoise;
                let engine = state.request.engine;
                let rendered = state.request.shading == Shading::Rendered;
                let on_cycles = rendered && engine.is_cycles() && cycles.is_some();
                let denoise = request.denoise && rendered;
                if denoise && on_cycles && engine == tequila_scene::render::RenderEngine::CyclesGpu && gpu_denoiser.is_none() {
                    gpu_denoiser = tequila_denoise::GpuDenoiser::shared().ok();
                }
                let view_denoiser = match (&gpu_denoiser, engine) {
                    (Some(gpu), tequila_scene::render::RenderEngine::CyclesGpu) if on_cycles => Some(gpu.as_ref() as &dyn tequila_denoise::Denoise),
                    _ => cpu_denoiser,
                };
                publish(&shared, &mut finisher, state, style, &display, &selection, view_denoiser, denoise, made_by(&state.request, on_cycles, state.card));
                cycles_clean = denoise && on_cycles;
                if denoise {
                    cycles_denoised_at = Instant::now();
                }
                continue;
            }
            // Release the UI's reference first. An in-place transform
            // update needs `&mut` on the intersector, which means being its
            // only owner; holding the picking clone across the rebuild would
            // silently force a full BVH rebuild on every drag frame.
            //
            // The window where picking finds nothing is the window in which
            // there is nothing on screen to pick anyway.
            shared.intersector.lock().unwrap().take();

            // Tequila's renderer in the Rendered view: the graphics card's
            // denoiser, made the first time such a view is asked for, denoises
            // its frames, and lets a still view be traced at the screen's own
            // pixels (`RenderRequest::traced_size`).
            if request.shading == Shading::Rendered && request.engine.is_tequila() && gpu_denoiser.is_none() {
                gpu_denoiser = tequila_denoise::GpuDenoiser::shared().ok();
            }
            let sharp = gpu_denoiser.is_some();
            // A drag let go of: the picture refines at once, rather than
            // after `INTERACTIVE_IDLE_MS` with the hand already off the
            // mouse. A wheel's notch, a moment's drag, waits as before.
            let now = Instant::now();
            let let_go = !request.interacting && dragging_since.is_some_and(|since| now.duration_since(since) >= Duration::from_millis(100));
            dragging_since = if request.interacting { dragging_since.or(Some(now)) } else { None };
            let idle = if let_go { Duration::from_millis(tequila_render_core::scheduler::INTERACTIVE_IDLE_MS) } else { Duration::ZERO };
            let state = crate::profile::time("render: rebuild", || rebuild(built.take(), request, &device, sharp, idle));

            // Publish the BVH the UI picks against, so a click can only ever
            // hit geometry that is actually on screen.
            *shared.intersector.lock().unwrap() = Some(state.intersector.clone());
            built = Some(state);
        }

        let Some(state) = built.as_mut() else {
            // Nothing to render yet. Wait rather than spin.
            wait_for_news(&shared, seen_request, seen_style, Duration::from_millis(50));
            continue;
        };

        // A Rendered viewport on the Cycles engine shows Cycles' newest frame.
        let engine = state.request.engine;
        let on_cycles = state.request.shading == Shading::Rendered && engine.is_cycles();
        // The devices chosen for the view, as Cycles takes them: found the
        // first time, when Cycles is loaded for the view anyway.
        let plan = on_cycles.then(|| crate::render_devices::cycles_plan(engine, &state.request.devices, tequila_render_core::devices::Use::View));
        // While the card's kernels are built - minutes the first time a
        // version of Cycles meets an RTX card or a Mac, with nothing on
        // screen - the view renders on a stand-in that needs none, and
        // moves to the card once they are (`tequila_render_cycles::prepare`).
        #[cfg(test)]
        let pretended = |device: &str| shared.kernels_building.load(Ordering::Acquire) && tequila_render_cycles::prepare::builds_kernels(device);
        #[cfg(not(test))]
        let pretended = |_: &str| false;
        let standing_in = plan.as_ref().filter(|plan| tequila_render_cycles::prepare::standing_in(&plan.device) || pretended(&plan.device)).map(|plan| {
            let stand_in = tequila_render_cycles::prepare::stand_in(&plan.device);
            (stand_in.clone(), if stand_in == "CPU" { "the processor".to_string() } else { "CUDA".to_string() })
        });
        let resting = standing_in.as_ref().map(|(_, on)| EngineNote::StandingIn(on.clone()));
        let wanted = plan.as_ref().map(|plan| (engine, standing_in.as_ref().map_or_else(|| plan.device.clone(), |(device, _)| device.clone())));
        if on_cycles && cycles_failed == wanted {
            say(Some(EngineNote::FellBack { engine, why: cycles_why.clone() }));
        } else if !on_cycles {
            say(None);
        }
        if let Some(plan) = plan.filter(|_| cycles_failed != wanted) {
            cycles_away = None;
            if cycles.as_ref().map(|view| (view.engine(), view.device().to_string())) != wanted {
                // From the stand-in to the card, nothing changed since its
                // last picture: that picture stays up until the card's has
                // as many samples (below).
                let to_card = cycles_stood_in && standing_in.is_none() && cycles.as_ref().is_some_and(|view| view.engine() == engine);
                cycles_kept = cycles_shown.filter(|&(_, request)| to_card && request == seen_request).map(|(samples, request)| (samples, request, seen_style));
                cycles_shown = None;
                cycles_stood_in = standing_in.is_some();
                // The old session ends before the new one starts: the two
                // never hold the graphics card at once.
                cycles = None;
                cycles_frames = 0;
                let started = match standing_in {
                    Some(_) => crate::profile::time("render: start cycles", || crate::cycles_view::CyclesView::standing_in(engine, &plan)),
                    None => crate::profile::time("render: start cycles", || crate::cycles_view::CyclesView::on(engine, plan)),
                };
                match started {
                    Ok(view) => {
                        cycles = Some(view);
                        shared.keeps_cycles.store(true, Ordering::Release);
                    }
                    Err(error) => {
                        eprintln!("Tequila: Cycles could not start, so the viewport uses Tequila's renderer: {error}");
                        cycles_failed = wanted;
                        cycles_why = error;
                        continue;
                    }
                }
            }
            let view = cycles.as_mut().expect("made above");
            view.set_paused(false);
            // What it renders on, said again when the viewport comes back from
            // something else, which took the note down: the view was kept,
            // and with no first picture to come it said "graphics card" while
            // CUDA still stood in for one getting ready.
            if cycles_frames > 0 && !cycles_noted {
                say(resting.clone());
            }
            let rough = tequila_render_core::integrator::floor_light::shows_rough(&state.request.scene);
            thrown.follow(&state.request.scene, &state.request.config, rough, &state.intersector);
            view.throw(thrown.light());
            match crate::profile::time("render: sync cycles", || view.sync(&state.request)) {
                Ok(true) => cycles_clean = false,
                Ok(false) => {}
                Err(error) => {
                    eprintln!("Tequila: Cycles could not show this scene, so the viewport uses Tequila's renderer: {error}");
                    cycles_failed = wanted.clone();
                    cycles_why = error;
                    cycles = None;
                    continue;
                }
            }
            // A display change put up the picture undenoised, to answer at
            // once; denoised again when the changes pause.
            if let Some(at) = restyled {
                const SETTLE: Duration = Duration::from_millis(150);
                if at.elapsed() < SETTLE {
                    wait_for_news(&shared, seen_request, seen_style, SETTLE - at.elapsed());
                    continue;
                }
                restyled = None;
                if cycles_clean && state.request.denoise {
                    if engine == tequila_scene::render::RenderEngine::CyclesGpu && gpu_denoiser.is_none() {
                        gpu_denoiser = tequila_denoise::GpuDenoiser::shared().ok();
                    }
                    let view_denoiser = match (&gpu_denoiser, engine) {
                        (Some(gpu), tequila_scene::render::RenderEngine::CyclesGpu) => Some(gpu.as_ref() as &dyn tequila_denoise::Denoise),
                        _ => cpu_denoiser,
                    };
                    publish(&shared, &mut finisher, state, style, &display, &selection, view_denoiser, true, engine);
                    cycles_denoised_at = Instant::now();
                }
            }
            // Denoised frames are paced (see below). Until the next is due,
            // the frame is left with Cycles rather than taken and thrown
            // away: it only ever holds the newest, so the one taken when the
            // time comes - the last one, once the render is done - is current.
            if cycles_clean && state.request.denoise {
                let since = cycles_denoised_at.elapsed();
                if since < cycles_wait {
                    wait_for_news(&shared, seen_request, seen_style, (cycles_wait - since).min(Duration::from_millis(50)));
                    continue;
                }
            }
            // Cycles stopped on an error. A graphics card it could open but
            // not render on - older than the kernels shipped, or with a
            // driver too old to compile them - ends up here, after the start
            // and the scene both went through; waiting for frames that never
            // come left the viewport black, saying nothing. It falls back to
            // Tequila's renderer, as a refusal at the start does, and says
            // why. Its progress, until it has shown something, is the HUD's.
            match view.status() {
                Err(error) => {
                    if error != cycles_status {
                        eprintln!("Tequila: Cycles stopped, so the viewport uses Tequila's renderer: {error}");
                        cycles_status = error.clone();
                    }
                    cycles_failed = wanted.clone();
                    cycles_why = error;
                    cycles = None;
                    continue;
                }
                // Before the first picture, and whenever a change's picture is
                // late: a kernel compile after a material change kept the
                // picture before on screen for minutes, saying nothing.
                // Not while the stand-in's picture is kept up: nothing the
                // person asked for waits.
                Ok(doing) if (cycles_frames == 0 || view.overdue()) && !cycles_kept.is_some_and(|(_, request, look)| (request, look) == (seen_request, seen_style)) => {
                    say(Some(EngineNote::Preparing(doing)));
                    cycles_noted = true;
                }
                Ok(_) => {}
            }
            match crate::profile::time("render: cycles frame", || view.fetch()) {
                Some(fetched) => {
                    let frame = fetched.frame;
                    if cycles_frames == 0 || cycles_noted {
                        say(resting.clone());
                        cycles_noted = false;
                    }
                    cycles_frames += 1;
                    // The camera this picture is of, before the next goes in,
                    // and when it was asked for.
                    let frame_camera = view.camera().unwrap_or(state.request.camera);
                    state.asked = view.asked().unwrap_or(state.request.submitted);
                    // The change Cycles was held from while it made this
                    // picture goes in now - the newest camera, if the mouse
                    // has moved on since - so Cycles renders the next picture
                    // while this one is laid out, gets Tequila's floor
                    // reflection and is put up, rather than after. That took
                    // 15 ms of a moving picture's 50 on the Headphones, with
                    // Cycles idle, and laying it out first 6 more. A
                    // newer camera alone; anything else goes through the
                    // rebuild at the top of the loop first. Synced again
                    // there, it is already in, and an error here is that
                    // sync's to report.
                    let newer = (shared.request_generation.load(Ordering::Acquire) != seen_request)
                        .then(|| shared.request.lock().unwrap().clone())
                        .flatten()
                        .filter(|newer| state.request.differs_only_in_camera(newer));
                    let was_still = !view.navigating() && !state.request.interacting;
                    if let Ok(true) = crate::profile::time("render: sync cycles", || view.sync(newer.as_ref().unwrap_or(&state.request))) {
                        cycles_clean = false;
                        #[cfg(test)]
                        shared.handed_early.fetch_add(1, Ordering::AcqRel);
                        // A still view's picture, and the camera has moved
                        // on: not put up, undenoised, before the move's
                        // first - the clean one showing stays till then.
                        if was_still && newer.is_some() {
                            continue;
                        }
                    }
                    crate::profile::time("render: lay out", || view.lay_out(fetched, &mut state.framebuffer));
                    // The stand-in's picture stays up until the card's has
                    // as many samples - as many as the view takes, at most -
                    // while nothing changes.
                    if let Some((samples, request, look)) = cycles_kept {
                        if (request, look) == (seen_request, seen_style) && frame.samples < samples.min(view.traced_samples()) {
                            continue;
                        }
                        crate::view_timing::trace(format_args!("the stand-in's picture of {samples} samples gave way at the card's {}", frame.samples));
                        cycles_kept = None;
                    }
                    let moving = view.navigating() || state.request.interacting;
                    let at_full_size = (frame.width, frame.height) == view.full_size();
                    // The floor's reflection, Tequila's, laid over: Cycles
                    // draws none (`tequila_render_cpu::floor`). Of the
                    // picture's own camera, which may be older than the
                    // newest asked for. Traced while Cycles made the picture
                    // (below, as it waits), and a sample more for a still
                    // view's - given up if anything new is asked for, as a
                    // full-size sample is long.
                    if view.floor_reflection() {
                        let key = (Arc::as_ptr(&state.request.scene) as usize, frame_camera, frame.width, frame.height);
                        let given_up = || !moving && at_full_size && news(&shared, seen_request);
                        let layer = floors.for_frame(state.intersector.as_ref(), key, &state.request.config, moving || !at_full_size, &given_up);
                        let _timer = Timer::start("render: lay reflection");
                        let bright = tequila_render_cpu::floor::alpha_by_brightness(&state.request.scene);
                        use rayon::prelude::*;
                        let lay = |(pixel, laid): (&mut tequila_render_core::framebuffer::Pixel, &tequila_render_core::framebuffer::Pixel)| {
                            let share = laid.alpha();
                            if share > 0.0 && pixel.samples > 0 {
                                let n = pixel.samples as f32;
                                let (reflection, share) = if bright {
                                    tequila_render_cpu::floor::by_brightness(laid.mean(), share, style.exposure)
                                } else {
                                    (laid.mean(), share)
                                };
                                let (colour, coverage) = tequila_render_cpu::floor::lay_reflection(
                                    pixel.sum * (1.0 / n),
                                    pixel.coverage_sum / n,
                                    reflection,
                                    share,
                                );
                                pixel.sum = colour * n;
                                pixel.coverage_sum = coverage * n;
                            }
                        };
                        // Shared out for a full-size picture only, as the frame is.
                        if frame.width * frame.height >= crate::cycles_view::PARALLEL_PIXELS {
                            state.framebuffer.pixels_mut().par_iter_mut().zip(layer.pixels().par_iter()).for_each(lay);
                        } else {
                            state.framebuffer.pixels_mut().iter_mut().zip(layer.pixels()).for_each(lay);
                        }
                    } else {
                        floors.clear();
                    }
                    // Denoised here, with the frame's own guides, as the
                    // document asks - but not every frame: at full size the
                    // denoiser costs more than the samples between two frames,
                    // and denoising each one held the view a second behind
                    // the camera. Early on, the quick filter often; once the
                    // image settles, the careful one now and then. In between,
                    // the denoised picture already showing stays, rather than
                    // flickering to a noisy one.
                    // While the camera moves, pictures go up as they are: a
                    // view that answers the mouse at once matters more than a
                    // smooth one a moment later. Once it stops, the first
                    // picture at the view's full size is denoised, from its
                    // first samples: waiting for eight left a big model
                    // grainy for nearly two seconds after every move, and
                    // the guides are cleaned below four samples
                    // (`tequila_denoise::prefilter_guides`).
                    let early = frame.samples < 32 || moving;
                    let denoise = state.request.denoise && !moving && at_full_size;
                    // A still picture is denoised, which takes a while; one
                    // the person has moved on from is not put up at all, so
                    // the move's first picture is not kept waiting for it.
                    if denoise && news(&shared, seen_request) {
                        continue;
                    }
                    cycles_wait = Duration::from_millis(if early { 150 } else { 1000 });
                    if early {
                        state.schedule.interrupt();
                    } else {
                        state.schedule.update(60_000);
                    }
                    state.schedule.resolution_divisor = (state.request.width / frame.width.max(1)).max(1) as u32;
                    if denoise && engine == tequila_scene::render::RenderEngine::CyclesGpu && gpu_denoiser.is_none() {
                        gpu_denoiser = tequila_denoise::GpuDenoiser::shared().ok();
                    }
                    let view_denoiser: Option<Arc<dyn tequila_denoise::Denoise>> = match (&gpu_denoiser, engine) {
                        (Some(gpu), tequila_scene::render::RenderEngine::CyclesGpu) => Some(gpu.clone()),
                        _ => denoiser.clone().map(|cpu| cpu as Arc<dyn tequila_denoise::Denoise>),
                    };
                    // Denoised on the denoising thread, and given up the
                    // moment the camera moves (or anything else is asked
                    // for), so the move's first picture is not kept waiting.
                    let began = Instant::now();
                    let denoised = match view_denoiser.filter(|_| denoise) {
                        Some(denoiser) => {
                            let (buffers, settings) = denoise_input(state);
                            let finished = crate::profile::time("publish: denoise", || finisher.denoise(denoiser, buffers, settings, &|| news(&shared, seen_request)));
                            match finished {
                                Ok(image) => image,
                                Err(()) => {
                                    crate::view_timing::trace(format_args!("denoise given up after {:.1} ms", began.elapsed().as_secs_f64() * 1000.0));
                                    continue;
                                }
                            }
                        }
                        None => None,
                    };
                    let clean = denoised.is_some();
                    publish_denoised(&shared, &mut finisher, state, style, &display, &selection, denoised, engine, began);
                    cycles_shown = Some((frame.samples, seen_request));
                    if clean {
                        cycles_denoised_at = Instant::now();
                        cycles_clean = true;
                    }
                }
                // A picture of the last restart is due: looked for often, as
                // each millisecond of a moving picture's wait is one the hand
                // feels. Otherwise now and then.
                None => {
                    // While Cycles makes it, what goes with its picture: the
                    // background under it and the floor's reflection over it.
                    if view.awaiting_frame() {
                        view.prepare();
                        if let (true, Some(camera)) = (view.floor_reflection(), view.camera()) {
                            let (width, height) = view.size();
                            let key = (Arc::as_ptr(&state.request.scene) as usize, camera, width, height);
                            let still = view.size() == view.full_size() && !view.navigating();
                            let given_up = || still && news(&shared, seen_request);
                            floors.prepare(state.intersector.as_ref(), key, &state.request.config, !still, &given_up);
                        }
                    }
                    if view.awaiting_frame() {
                        a_moment();
                    } else {
                        wait_for_news(&shared, seen_request, seen_style, Duration::from_millis(15));
                    }
                }
            }
            continue;
        }
        if let Some(view) = cycles.as_mut() {
            // Not showing, so not using the graphics card either.
            view.set_paused(true);
        }
        // And let go, once the viewport has stayed away for a while: the
        // Cycles view while it shows anything else, and the graphics card's
        // denoiser while it shows no Rendered view. Paused, the Cycles view
        // still held everything it had on the graphics card - its path
        // states (four to eight million of them on a Mac, several gigabytes
        // whatever the scene), the scene, the textures and the film.
        // Measured on a 446-part model wearing sixteen 4K maps, Tequila kept
        // 17 GB after leaving the Rendered view, and still did once the
        // model was deleted. A quick look at Solid and back keeps both, and
        // the picture.
        let rendered = state.request.shading == Shading::Rendered;
        // Tequila's renderer on the card chosen for the Rendered view, and
        // another view showing: the card got ready meanwhile, once.
        let card_chosen = state.request.engine == tequila_scene::render::RenderEngine::TequilaGpu;
        if card_chosen && !rendered {
            card_view.get_ahead(&state.request.scene, &state.context, (state.request.width, state.request.height), &state.request.devices, state.started.elapsed() >= GET_AHEAD);
        }
        // What the card holds for a Rendered view drawn there, while the
        // viewport shows anything else.
        let card_away = card_view.holds() && !(card_chosen && (rendered || card_view.getting_ahead()));
        if cycles.is_some() || card_away || (gpu_denoiser.is_some() && !rendered) {
            let away = *cycles_away.get_or_insert_with(Instant::now);
            if away.elapsed() >= CYCLES_KEPT {
                cycles_away = None;
                if card_away {
                    card_view.let_go();
                }
                if cycles.take().is_some() {
                    shared.keeps_cycles.store(false, Ordering::Release);
                    cycles_frames = 0;
                    cycles_clean = false;
                    // The floor reflection laid over Cycles' frames, at their size.
                    floors.clear();
                    thrown.clear();
                }
                // The graphics card's denoiser, its buffers and its filters'
                // working memory, at the Rendered view's size; kept while
                // Tequila's renderer shows a Rendered view with it.
                if !rendered {
                    if let Some(gpu) = gpu_denoiser.take() {
                        gpu.release();
                    }
                }
            }
        } else {
            cycles_away = None;
        }

        // Interactive frames render at reduced resolution with one sample; a
        // refining pass accumulates several at a time so the per-pass overhead
        // does not dominate once the image is nearly converged (§9.2). The
        // first few of each size one at a time, so its first picture comes
        // after one sample rather than four: four at a still view's full
        // size took 0.8 s on the Headphones sample, as the camera stopped.
        let samples = if state.schedule.is_interactive() || state.framebuffer.min_samples() < 4 {
            1
        } else {
            4
        };

        if state.request.traces_nothing() {
            // The picture is the GPU's. The BVH above is still wanted, for
            // clicking on parts; tracing a frame nobody shows is not.
            wait_for_news(&shared, seen_request, seen_style, Duration::from_millis(100));
            continue;
        }
        if state.request.shading == Shading::Fast {
            // §9.2's resolution ladder does not apply here and using it was a
            // bug worth naming: the ladder climbs over about 300 ms of idle
            // time, a fast preview reaches its sample cap in about 200 ms, and
            // the loop then went to sleep at quarter resolution and stayed
            // there. The viewport showed a permanently blurry image and the
            // HUD said so, in a mode whose entire pitch is that it is instant.
            //
            // A fast frame is complete the moment it is drawn, so there is
            // nothing to climb: full resolution as soon as the pointer stops,
            // and half while it is moving, which is the only place the frame
            // rate is felt.
            let (width, height) = state.request.traced_size(false);
            let divisor = solid_divisor(width, height, state.request.interacting);
            if state.schedule.resolution_divisor != divisor {
                state.schedule.resolution_divisor = divisor;
                let (w, h) = state.schedule.render_resolution(width, height);
                state.framebuffer.resize(w, h);
                state.framebuffer.clear();
            }

            let cap = if state.request.interacting { 1 } else { Shading::FAST_SAMPLE_CAP };
            let completed = state.framebuffer.min_samples();
            if completed >= cap {
                // Finished, and nothing will change it until a request does.
                // Sleeping here is the point of the mode.
                wait_for_news(&shared, seen_request, seen_style, Duration::from_millis(100));
                continue;
            }
            crate::profile::time("render: solid trace", || preview_pass_checked(
                state.intersector.as_ref(),
                &mut state.framebuffer,
                &state.context,
                if completed == 0 { 1 } else { cap - completed },
                state.request.checker.as_ref().map(|(_, c)| c.as_ref()),
            ));
            // Shown even when the camera has already moved on. Throwing a
            // finished frame away for being one mouse-move old looked like
            // "only show what is current" and was the opposite: a mouse moves
            // the camera ~120 times a second and a frame takes tens of
            // milliseconds, so *every* frame was superseded before it was
            // done, and a drag showed nothing at all until the mouse stopped
            // (`solid_orbit_benchmark`: 0 images in 3 s). A frame one move
            // behind is the most current picture there is.
            // Never denoised: there is no noise, and a denoiser run over a
            // clean image only softens the edges the extra samples just built.
            let _publish = Timer::start("render: solid publish");
            publish(
                &shared,
                &mut finisher,
                state,
                style,
                &display,
                &selection,
                cpu_denoiser,
                false,
                tequila_scene::render::RenderEngine::Tequila,
            );
            continue;
        } else {
            // A still view's pass is given up as soon as anything else is
            // asked for: at the screen's own pixels it took a good part of a
            // second on a big model, and the first picture of a move waited
            // for it. A moving view's never is: the window asks for a new
            // camera every frame, and a pass longer than a frame - any, on a
            // busy computer - was given up for the next, and the next, and
            // the view showed nothing until the mouse stopped.
            let still = !state.schedule.is_interactive();
            let given_up = || still && (news(&shared, seen_request) || shared.style_generation.load(Ordering::Acquire) != seen_style);
            // On the graphics card, where the engine is Tequila's there and
            // the card draws this as the processor does (`docs/07` R4.3); on
            // the processor until the card is ready for the scene, set up
            // beside it (R4.4), and where the card would draw it otherwise
            // or failed, which the view says.
            let mut building = false;
            let size = (state.framebuffer.width, state.framebuffer.height);
            let on_card = state.request.engine == tequila_scene::render::RenderEngine::TequilaGpu && {
                match crate::profile::time("card: state", || card_view.state(&state.request.scene, &state.context, size, &state.request.devices)) {
                    crate::card::ViewCard::Draws => {
                        say(None);
                        true
                    }
                    // Said once it takes over a second: the first time on a
                    // machine, the card builds its kernel.
                    crate::card::ViewCard::Preparing(waited) => {
                        building = waited >= Duration::from_secs(1);
                        say(building.then(|| EngineNote::Preparing("Getting the graphics card ready".to_string())));
                        false
                    }
                    crate::card::ViewCard::Refused(why) => {
                        say(Some(EngineNote::FellBack { engine: tequila_scene::render::RenderEngine::TequilaGpu, why }));
                        false
                    }
                }
            };
            let whole = if on_card {
                // The card goes on from the processor's samples, past a pass
                // of the processor's given up or its adaptive sampling too:
                // each pixel from its own count, as the processor numbers
                // them (`GpuRenderer::render_pass`), and the pixels it
                // settled caught up where they wake. Started again, the
                // Headphones' view fell from 44 samples to 1 as the card
                // took over, 29 s in.
                if !state.card_kept {
                    state.card_shown = state.framebuffer.max_samples();
                }
                let held = match card_view.samples().filter(|_| state.card_kept) {
                    Some(held) => held,
                    None => state.framebuffer.max_samples(),
                };
                // Refining, the card settles pixels as the processor's
                // adaptive sampling does, from the same 16 samples
                // (`GpuRenderer::render_pass_settling`). Done: every pixel
                // settled, or as many samples as the view takes. The card
                // rests until something changes, the picture showing its
                // last samples, and the view goes on up its sizes.
                let settle = state.schedule.regime == tequila_render_core::scheduler::Regime::Refining;
                let settled = card_view.settled().filter(|_| state.card_kept && settle);
                let done = held >= CARD_VIEW_SAMPLES || settled.is_some_and(|settled| settled >= 1.0);
                if done && held == state.card_shown {
                    advance_schedule(state);
                    wait_for_news(&shared, seen_request, seen_style, Duration::from_millis(100));
                    continue;
                }
                // The sums stay on the card between calls and come back for a
                // picture: each of a moving view's and of a size's first few,
                // then as often as the Cycles view's - every 150 ms over its
                // first 32 samples and every second after - so that bringing
                // them back and denoising them takes little of the card's time.
                let samples = if done { 0 } else { card_view.next_samples(size.0 * size.1, held, !still, CARD_VIEW_SAMPLES - held) };
                let every = if held < 32 { CARD_VIEW_EARLY } else { CARD_VIEW_LATE };
                let read_back = done || !still || held < 4 || state.card_read.elapsed() >= every;
                let fresh = !state.card_kept;
                match crate::profile::time("render: card", || card_view.render(&state.request.scene, &mut state.framebuffer, &state.context, samples, fresh, read_back, settle)) {
                    Ok(_) => {
                        state.card = true;
                        state.card_kept = true;
                        if !read_back {
                            advance_schedule(state);
                            continue;
                        }
                        // A picture of these samples is due: the card brought
                        // them back for one, with which have settled.
                        state.card_due = true;
                        state.card_shown = card_view.samples().unwrap_or(held + samples);
                        true
                    }
                    Err(why) => {
                        eprintln!("Tequila: {why}, so the processor draws the view");
                        say(Some(EngineNote::FellBack { engine: tequila_scene::render::RenderEngine::TequilaGpu, why }));
                        // The processor goes on from the card's last picture,
                        // each pixel from its own count, as the card numbered
                        // them.
                        state.card_kept = false;
                        continue;
                    }
                }
            } else {
                state.card = false;
                state.card_kept = false;
                // While the driver builds the card's kernel, on a quarter of
                // the processor's threads: on all of them, the picture that
                // stands in for the card's doubled the wait for it (21 s for
                // 11 on a laptop, whose cores share their power). And a
                // sample at a time, so the card takes over once it is ready.
                let samples = if building { 1 } else { samples };
                let mut trace = || render_pass_until(state.intersector.as_ref(), &mut state.framebuffer, &state.context, &state.schedule, samples, &given_up);
                if building && few.is_none() {
                    few = rayon::ThreadPoolBuilder::new().num_threads((rayon::current_num_threads() / 4).max(1)).thread_name(|_| "tequila-stand-in".into()).build().ok();
                }
                crate::profile::time("render: trace", || match few.as_ref().filter(|_| building) {
                    Some(few) => few.install(trace),
                    None => trace(),
                })
            };
            if !whole {
                continue;
            }

            // Denoised as the viewport's switch says, at the cadence the
            // document asks, and always a size's first picture. Between two
            // denoised pictures, the clean one showing stays rather than a
            // noisier one going over it: with a cadence of four, a still
            // view flickered from clean to grainy and back.
            let samples_now = state.framebuffer.min_samples();
            let due = samples_now <= 1 || std::mem::take(&mut state.card_due) || state.schedule.should_denoise_every(samples_now, state.request.denoise_cadence);
            let denoise = state.request.denoise && due;
            let tequila = made_by(&state.request, false, state.card);
            let still = !state.schedule.is_interactive() && state.schedule.resolution_divisor == 1;
            if state.request.denoise && !due && state.clean {
                // Kept as it is.
            } else if let (true, true, Some(gpu)) = (denoise, still, gpu_denoiser.as_ref()) {
                // A still picture, on the denoising thread, given up the
                // moment the camera moves: at a large view's size it takes
                // a fifth of a second, which the move's first picture waited for.
                let began = Instant::now();
                let (buffers, settings) = crate::profile::time("publish: guides", || denoise_input(state));
                let finished = crate::profile::time("publish: denoise", || finisher.denoise(gpu.clone(), buffers, settings, &given_up));
                let Ok(denoised) = finished else {
                    crate::view_timing::trace(format_args!("denoise given up after {:.1} ms", began.elapsed().as_secs_f64() * 1000.0));
                    continue;
                };
                state.clean = denoised.is_some();
                crate::profile::time("publish: picture", || publish_denoised(&shared, &mut finisher, state, style, &display, &selection, denoised, tequila, began));
                state.card_read = Instant::now();
                // The smaller sizes the next move and stop will want, made
                // ready now while the view is still: committing a size's
                // filters took a third of a second, which the first move of
                // the session waited for.
                let key = (state.request.width, state.request.height, state.sharp);
                if warmed != Some(key) {
                    warmed = Some(key);
                    let ladder = |traced: (usize, usize), d: u32| ProgressiveSchedule { resolution_divisor: d, ..ProgressiveSchedule::default() }.render_resolution(traced.0, traced.1);
                    let sizes = [
                        ladder(state.request.traced_size(false), tequila_render_core::scheduler::RESOLUTION_LADDER[0]),
                        ladder(state.request.traced_size(state.sharp), tequila_render_core::scheduler::RESOLUTION_LADDER[0]),
                        ladder(state.request.traced_size(state.sharp), tequila_render_core::scheduler::RESOLUTION_LADDER[1]),
                    ];
                    finisher.warm(gpu.clone(), &sizes, settings);
                }
            } else {
                // The camera already elsewhere, the card goes on to its next
                // picture while this one is denoised and put up beside it.
                // One after the other, the card rested a third of the time,
                // and ran the slower for it.
                finisher.settle();
                let moved_on = shared.request_generation.load(Ordering::Acquire) != seen_request;
                if AHEAD && denoise && state.card && state.schedule.is_interactive() && moved_on && finisher.idle() {
                    if let Some(gpu) = gpu_denoiser.as_ref().filter(|gpu| !gpu.is_busy()) {
                        if hand_over(&shared, &mut finisher, state, style, &display, &selection, gpu.clone(), tequila) {
                            #[cfg(test)]
                            shared.handed_over.fetch_add(1, Ordering::AcqRel);
                            state.card_read = Instant::now();
                            advance_schedule(state);
                            continue;
                        }
                    }
                }
                // On the graphics card where it can: at a Retina viewport's size
                // 71 ms a frame against 311 ms on the processor (Balanced, an M3
                // Max), and the processor's cores left to the path tracer. On
                // the processor while the card finishes a still picture given
                // up or makes a size ready, rather than waiting for it.
                let view_denoiser = match &gpu_denoiser {
                    Some(gpu) if state.request.shading == Shading::Rendered && !gpu.is_busy() => Some(gpu.as_ref() as &dyn tequila_denoise::Denoise),
                    _ => cpu_denoiser,
                };
                publish(&shared, &mut finisher, state, style, &display, &selection, view_denoiser, denoise, tequila);
                state.clean = denoise && view_denoiser.is_some();
                state.card_read = Instant::now();
            }
        }

        advance_schedule(state);
    }
    // Nothing still denoises on the graphics card as Tequila ends.
    finisher.settle();
}

/// Advance the progressive schedule. While the user is interacting the
/// schedule is pinned to the fast path; once they stop, it climbs the
/// resolution ladder.
fn advance_schedule(state: &mut Built) {
    if state.request.interacting {
        state.schedule.interrupt();
    } else {
        let idle = state.started.elapsed().as_millis() as u64;
        let previous = state.schedule.resolution_divisor;
        state.schedule.update(idle);
        if state.schedule.resolution_divisor != previous {
            // A resolution step restarts accumulation, which §9.2 notes is
            // cheap: only a few samples are lost.
            let (width, height) = state.request.traced_size(state.sharp);
            let (w, h) = state.schedule.render_resolution(width, height);
            state.framebuffer.resize(w, h);
            state.framebuffer.clear();
            state.clean = false;
            state.card_kept = false;
            state.card_shown = 0;
        }
    }
}

impl Shared {
    /// Wake the render loop. The lock is taken first so the wake-up cannot
    /// fall between the loop's check and its wait; see [`wait_for_news`].
    fn wake(&self) {
        let _guard = self.wakeup_lock.lock().unwrap();
        self.wakeup.notify_all();
    }
}

/// How long the Cycles view is kept, paused, once the viewport shows
/// something else: long enough for a look at Solid or Material Preview and
/// back, which keeps its picture and costs nothing, and no longer, since it
/// holds gigabytes on the graphics card. Coming back after it has gone costs
/// starting Cycles again: its kernels are cached, and the scene is sent again
/// (three seconds for a model of a million triangles on an M-series Mac).
const CYCLES_KEPT: Duration = if cfg!(test) { Duration::from_millis(500) } else { Duration::from_secs(10) };

/// How long a scene stands still in another view before Tequila's renderer on
/// the card is got ready for it (`CardView::get_ahead`).
const GET_AHEAD: Duration = if cfg!(test) { Duration::from_millis(50) } else { Duration::from_secs(2) };

/// How often a still Rendered view drawn on the graphics card brings its
/// sums back for a picture, over its first 32 samples and after, as the
/// Cycles view's pictures come (`cycles_wait`): each costs 166 MB from the
/// card at 1920 x 1080, and a denoise.
const CARD_VIEW_EARLY: Duration = Duration::from_millis(150);
const CARD_VIEW_LATE: Duration = Duration::from_secs(1);

/// Whether the card draws a moving view's next picture while the last is
/// denoised ([`hand_over`]). Not on a Mac, where the two share the one card
/// in another way and it has not been measured.
const AHEAD: bool = cfg!(not(target_os = "macos"));

/// The most samples the graphics card adds to a still Rendered view: it
/// rests here, or once every pixel has settled.
const CARD_VIEW_SAMPLES: u32 = 4096;

/// Sleep until a request or a style change arrives, or `timeout` passes.
///
/// The check is made under the lock every notifier takes before notifying,
/// which is what makes it safe. Checking first and then waiting — as this
/// used to — leaves a gap: a request landing between the check and the wait
/// sends its wake-up to nobody, and the renderer sleeps the full timeout with
/// work queued.
///
/// `timeout` is the least it waits, and on Windows it can be 16 ms more: a wait
/// for something ends with the system's clock tick there. Not for a picture
/// the hand is waiting for ([`a_moment`]).
fn wait_for_news(shared: &Shared, seen_request: u64, seen_style: u64, timeout: Duration) {
    let guard = shared.wakeup_lock.lock().unwrap();
    let news = shared.request_generation.load(Ordering::Acquire) != seen_request
        || shared.style_generation.load(Ordering::Acquire) != seen_style
        || !shared.running.load(Ordering::Acquire);
    if !news {
        let _ = shared.wakeup.wait_timeout(guard, timeout).unwrap();
    }
}

/// A millisecond, and at most two: what to let go by before looking again for
/// a picture that is due. A sleep, which Windows ends on time, rather than a
/// wait: one of 3 ms took 8 there, and one in ten took 16.
fn a_moment() {
    std::thread::sleep(Duration::from_millis(1));
}

/// Whether the render thread has been asked for something since it took
/// request `seen`, or told to pause or stop: what a long piece of work for
/// a still picture is given up for.
fn news(shared: &Shared, seen: u64) -> bool {
    shared.request_generation.load(Ordering::Acquire) != seen || shared.paused.load(Ordering::Acquire) || !shared.running.load(Ordering::Acquire)
}

/// Rebuild whatever the new request invalidated.
fn solid_divisor(width: usize, height: usize, interacting: bool) -> u32 {
    if !interacting { return 1; }
    let mut divisor = 2u32;
    while (width / divisor as usize) * (height / divisor as usize) > 300_000 { divisor += 1; }
    divisor
}

/// Records the time until it is dropped.
struct Timer(&'static str, Instant);

impl Timer {
    fn start(stage: &'static str) -> Timer {
        Timer(stage, Instant::now())
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        crate::profile::record(self.0, self.1.elapsed().as_secs_f64() * 1000.0);
    }
}

/// `idle` is how long the view counts as still already: none, unless a drag
/// has just been let go of.
fn rebuild(mut previous: Option<Built>, request: RenderRequest, device: &Arc<Device>, sharp: bool, idle: Duration) -> Built {
    let mut framebuffer = previous.as_mut().map(|p| std::mem::replace(&mut p.framebuffer, Framebuffer::new(0, 0)));
    let scene_changed = previous
        .as_ref()
        .is_none_or(|p| !Arc::ptr_eq(&p.request.scene, &request.scene));

    let intersector = match previous {
        Some(p) if !scene_changed => p.intersector,
        Some(p) => {
            // `docs/01` §9.3: an instance transform change rebuilds the TLAS and
            // nothing else. A gizmo drag issues one per frame, and rebuilding
            // every per-mesh BLAS each time is what makes dragging a large
            // assembly unusable. `update_transforms` refuses anything that is
            // not purely a re-placement, so the fallback is still correct for
            // every other kind of edit.
            let mut intersector = p.intersector;
            let updated =
                Arc::get_mut(&mut intersector).is_some_and(|i| i.update_transforms(&request.scene));
            if updated {
                intersector
            } else {
                // Parts came, went or were hidden: the meshes that are
                // still here keep the BVHs they have.
                Arc::new(
                    EmbreeIntersector::build_from(device, (*request.scene).clone(), Some(&intersector))
                        .expect("failed to build the scene BVH"),
                )
            }
        }
        None => Arc::new(
            EmbreeIntersector::build(device, (*request.scene).clone())
                .expect("failed to build the scene BVH"),
        ),
    };

    let mut schedule = ProgressiveSchedule::default();
    if !request.interacting {
        schedule.update(idle.as_millis() as u64);
    }
    let (width, height) = request.traced_size(sharp);
    if request.shading == Shading::Fast {
        schedule.resolution_divisor = solid_divisor(width, height, request.interacting);
    }
    let (w, h) = schedule.render_resolution(width, height);
    let mut framebuffer = framebuffer.take().unwrap_or_else(|| Framebuffer::new(w, h));
    framebuffer.resize(w, h);
    framebuffer.clear();

    Built {
        context: RenderContext {
            camera: request.camera,
            config: request.config.clone(),
            scene_seed: 0,
            reject_fireflies: request.reject_fireflies,
            clamp_indirect: request.clamp_indirect,
            clamp_direct: request.clamp_direct,
            region: None,
            ..Default::default()
        },
        framebuffer,
        schedule,
        started: Instant::now() - idle,
        first_pixel_ms: None,
        asked: request.submitted,
        clean: false,
        card: false,
        card_kept: false,
        card_read: Instant::now(),
        card_due: false,
        card_shown: 0,
        request,
        sharp,
        intersector,
    }
}

/// Ring the selected instances in the developed image.
///
/// Drawn from the per-pixel instance id rather than from projected geometry,
/// which is what makes it a true silhouette: it follows the shape, it is
/// correct through a hole in a bracket, and a part hidden behind another is
/// not outlined because none of its pixels are on screen. A projected bounding
/// box would be cheaper and would answer a different question.
///
/// Two pixels wide and drawn *outside* the selection — on the background side
/// of the boundary rather than over the part — so selecting something never
/// hides the edge of the thing being selected. That is also why it goes on
/// after the develop: it is an annotation, not part of the picture, and must
/// not be graded, tone-mapped or denoised with it. `density` is the image's
/// pixels per point, one or more. Returns what it drew over, each pixel's
/// index and colour ([`DisplayImage::under_outline`]).
fn outline_selection(
    pixels: &mut [u8],
    fb: &Framebuffer,
    width: usize,
    height: usize,
    density: f32,
    selected: &[u32],
) -> Vec<(u32, [u8; 3])> {
    outline_parts(pixels, &|i| fb.pixels()[i].first_instance, width, height, density, selected)
}

/// [`outline_selection`], `part` the instance each pixel shows.
fn outline_parts(
    pixels: &mut [u8],
    part: &dyn Fn(usize) -> u32,
    width: usize,
    height: usize,
    density: f32,
    selected: &[u32],
) -> Vec<(u32, [u8; 3])> {
    let mut under = Vec::new();
    if selected.is_empty() || width == 0 || height == 0 {
        return under;
    }
    // Which pixels are the selection, asked once each — and the box they
    // fill, since a ring can only be near them. Asking every neighbour of
    // every pixel instead (a search through the selection each time) cost
    // 35 ms per published frame at viewport size.
    let mut mask = vec![false; width * height];
    let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
    for y in 0..height {
        for x in 0..width {
            let id = part(y * width + x);
            if id != u32::MAX && selected.binary_search(&id).is_ok() {
                mask[y * width + x] = true;
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
        }
    }
    if x0 == usize::MAX {
        return under;
    }

    // The accent: no material is that saturated a teal, so the ring never
    // reads as part of the object it is around.
    let accent = crate::theme::p().accent;
    let ring = [accent.r(), accent.g(), accent.b()];
    // Measured in points: a Retina frame ringed two of its own pixels wide
    // had half the ring Solid draws around the same part.
    let points = (width as f32 / density).min(height as f32 / density);
    let radius = ((if points > 700.0 { 2.0 } else { 1.0 }) * density).round() as usize;

    // A background pixel within `radius` of a selected one, both ways: the
    // square neighbourhood is a row pass and then a column pass.
    let (bx0, bx1) = (x0.saturating_sub(radius), (x1 + radius).min(width - 1));
    let (by0, by1) = (y0.saturating_sub(radius), (y1 + radius).min(height - 1));
    let mut across = vec![false; width * height];
    for y in y0..=y1 {
        for x in bx0..=bx1 {
            let (lo, hi) = (x.saturating_sub(radius), (x + radius).min(width - 1));
            across[y * width + x] = mask[y * width + lo..=y * width + hi].iter().any(|m| *m);
        }
    }
    for y in by0..=by1 {
        let (lo, hi) = (y.saturating_sub(radius), (y + radius).min(height - 1));
        for x in bx0..=bx1 {
            if mask[y * width + x] {
                continue;
            }
            if (lo..=hi).any(|k| across[k * width + x]) {
                let i = (y * width + x) * 4;
                under.push(((y * width + x) as u32, [pixels[i], pixels[i + 1], pixels[i + 2]]));
                pixels[i] = ring[0];
                pixels[i + 1] = ring[1];
                pixels[i + 2] = ring[2];
            }
        }
    }
    under
}

/// Tone-map the accumulation buffer and hand it to the UI.
/// The engine a frame for `request` is made by: the one asked for when it
/// is Cycles and Cycles is running, or Tequila's on the graphics card and
/// the card made it (`on_card`), otherwise Tequila's on the processor.
fn made_by(request: &RenderRequest, on_cycles: bool, on_card: bool) -> tequila_scene::render::RenderEngine {
    use tequila_scene::render::RenderEngine;
    let rendered = request.shading == Shading::Rendered;
    if on_cycles && rendered && request.engine.is_cycles() {
        request.engine
    } else if on_card && rendered && request.engine == RenderEngine::TequilaGpu {
        RenderEngine::TequilaGpu
    } else {
        RenderEngine::Tequila
    }
}

/// What the denoiser is given for `state`'s picture: its colour and guides,
/// and how to filter them.
fn denoise_input(state: &Built) -> (tequila_render_core::framebuffer::DenoiserBuffers, DenoiseSettings) {
    let fb = &state.framebuffer;
    let samples = fb.min_samples();
    let settings = DenoiseSettings {
        // One quality to a size, so the graphics card's denoiser
        // keeps its filters committed for each (`GpuDenoiser`):
        // a reduced picture, which is soon replaced, the quick
        // filter, and a full-size one the careful filter it
        // settles with. Switching a size's quality made the
        // filters again - 110 to 330 ms on an M3 Max at a
        // 1448x814 view, against 72 to 84 ms to denoise - and a
        // Cycles view did that each time the camera stopped and
        // again at its 32nd sample, under the hand.
        quality: if state.schedule.resolution_divisor > 1 { Quality::Fast } else { Quality::Balanced },
        strength: state.request.denoise_strength,
        // Automatic unless the user said otherwise: guides are
        // themselves noisy early on and clean later, so the sample
        // count is the right judge right up until someone
        // disagrees with it. A frame of fewer than four samples,
        // as each one after a move is, has them filtered anyway.
        prefilter_guides: tequila_denoise::prefilter_guides(state.request.prefilter_guides.unwrap_or(samples < 32), samples),
    };
    (fb.to_denoiser_buffers(), settings)
}

/// The denoiser on a thread of its own, for a still picture the render
/// thread can then stop waiting for. A Cycles view's full-size picture
/// takes 80 ms and more on the graphics card, beside Cycles' own work, and
/// a move begun as one was denoised waited for it before its first picture.
struct Finisher {
    jobs: std::sync::mpsc::Sender<FinisherJob>,
    done: std::sync::mpsc::Receiver<(u64, Option<tequila_denoise::DenoisedImage>)>,
    next: u64,
    /// The last job heard to be done, and the last picture handed over
    /// ([`Finisher::hand_over`]).
    heard: u64,
    handed: u64,
}

/// What is done with a picture handed over once it is denoised, or as it
/// was given where the denoiser failed.
type PutUp = Box<dyn FnOnce(tequila_render_core::framebuffer::DenoiserBuffers, Option<tequila_denoise::DenoisedImage>) + Send>;

struct FinisherJob {
    id: u64,
    denoiser: Arc<dyn tequila_denoise::Denoise>,
    buffers: tequila_render_core::framebuffer::DenoiserBuffers,
    settings: DenoiseSettings,
    /// Put up by the denoising thread itself, rather than given back.
    put_up: Option<PutUp>,
}

impl Finisher {
    fn new() -> Finisher {
        let (jobs, inbox) = std::sync::mpsc::channel::<FinisherJob>();
        let (outbox, done) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("tequila-denoise".into())
            .spawn(move || {
                for job in inbox {
                    let b = &job.buffers;
                    let denoise = || job.denoiser.denoise(b.width, b.height, &b.color, &b.albedo, &b.normal, job.settings).ok();
                    let image = match job.put_up {
                        Some(put_up) => {
                            let image = crate::profile::time("publish: denoise", denoise);
                            put_up(job.buffers, image);
                            None
                        }
                        None => denoise(),
                    };
                    if outbox.send((job.id, image)).is_err() {
                        break;
                    }
                }
            })
            .expect("failed to spawn the denoising thread");
        Finisher { jobs, done, next: 0, heard: 0, handed: 0 }
    }

    /// Whether nothing is being denoised, nor waits to be.
    fn idle(&mut self) -> bool {
        while let Ok((done, _)) = self.done.try_recv() {
            self.heard = done;
        }
        self.heard == self.next
    }

    /// `buffers` denoised and then put up by `put_up`, on the denoising
    /// thread, while this one goes on: a moving view's picture, as the
    /// graphics card draws the next. Only with nothing before it
    /// ([`Finisher::idle`]), and whatever puts up another picture, or lets
    /// go of what this one uses, waits for it first ([`Finisher::settle`]).
    /// Says whether it was taken: not where the thread is gone.
    fn hand_over(&mut self, denoiser: Arc<dyn tequila_denoise::Denoise>, buffers: tequila_render_core::framebuffer::DenoiserBuffers, settings: DenoiseSettings, put_up: PutUp) -> bool {
        self.next += 1;
        let taken = self.jobs.send(FinisherJob { id: self.next, denoiser, buffers, settings, put_up: Some(put_up) }).is_ok();
        if taken {
            self.handed = self.next;
        }
        taken
    }

    /// Wait for the picture handed over last to be up.
    fn settle(&mut self) {
        while self.heard < self.handed {
            match self.done.recv() {
                Ok((done, _)) => self.heard = done,
                // The thread is gone: nothing more will come.
                Err(_) => self.heard = self.handed,
            }
        }
    }

    /// Have `denoiser` make its filters for these sizes, at `settings`'
    /// quality for reduced pictures, while nothing waits for them: what
    /// each picture comes to is thrown away.
    fn warm(&mut self, denoiser: Arc<dyn tequila_denoise::Denoise>, sizes: &[(usize, usize)], settings: DenoiseSettings) {
        for &(width, height) in sizes {
            self.next += 1;
            let n = width * height * 3;
            let buffers = tequila_render_core::framebuffer::DenoiserBuffers { width, height, color: vec![0.0; n], albedo: vec![0.0; n], normal: vec![0.0; n] };
            let settings = DenoiseSettings { quality: Quality::Fast, ..settings };
            let _ = self.jobs.send(FinisherJob { id: self.next, denoiser: denoiser.clone(), buffers, settings, put_up: None });
        }
    }

    /// `buffers` denoised, or `None` if `abandon` said so first (or the
    /// denoiser failed); a denoise given up on finishes on its own and is
    /// thrown away.
    fn denoise(
        &mut self,
        denoiser: Arc<dyn tequila_denoise::Denoise>,
        buffers: tequila_render_core::framebuffer::DenoiserBuffers,
        settings: DenoiseSettings,
        abandon: &dyn Fn() -> bool,
    ) -> Result<Option<tequila_denoise::DenoisedImage>, ()> {
        self.next += 1;
        let id = self.next;
        if self.jobs.send(FinisherJob { id, denoiser, buffers, settings, put_up: None }).is_err() {
            return Ok(None);
        }
        loop {
            match self.done.try_recv() {
                Ok((done, image)) => {
                    self.heard = done;
                    if done == id {
                        return Ok(image);
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    if abandon() {
                        return Err(());
                    }
                    a_moment();
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => return Ok(None),
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn publish(
    shared: &Arc<Shared>,
    finisher: &mut Finisher,
    state: &mut Built,
    style: ImageStyle,
    display: &DisplayPipeline,
    selection: &[u32],
    denoiser: Option<&dyn tequila_denoise::Denoise>,
    denoise: bool,
    engine: tequila_scene::render::RenderEngine,
) {
    let began = Instant::now();
    // The denoiser is free again, and the picture before this one up.
    finisher.settle();
    // Denoise for display only. §13: "Denoising is applied for display and for
    // output, never into the accumulation buffer." Accumulating a denoised
    // result would poison convergence, and the API here makes that impossible
    // — the denoised pixels never travel back.
    let denoised = crate::profile::time("publish: denoise", || {
        denoise.then_some(denoiser).flatten().filter(|_| state.framebuffer.width > 0 && state.framebuffer.height > 0).and_then(|denoiser| {
            let (buffers, settings) = denoise_input(state);
            denoiser.denoise(buffers.width, buffers.height, &buffers.color, &buffers.albedo, &buffers.normal, settings).ok()
        })
    });
    publish_denoised(shared, finisher, state, style, display, selection, denoised, engine, began);
}

/// [`publish`] with the picture already denoised, or not to be.
#[allow(clippy::too_many_arguments)]
fn publish_denoised(
    shared: &Arc<Shared>,
    finisher: &mut Finisher,
    state: &mut Built,
    style: ImageStyle,
    display: &DisplayPipeline,
    selection: &[u32],
    denoised: Option<tequila_denoise::DenoisedImage>,
    engine: tequila_scene::render::RenderEngine,
    began: Instant,
) {
    let fb = &state.framebuffer;
    let (width, height) = (fb.width, fb.height);
    // Solid on the graphics card: the view is the card's, and this
    // framebuffer was never traced into. A selection develops the picture
    // again to ring it, and put up this one: empty, at a pixel a point, it
    // became the viewport's picture, and the size at the window's bottom
    // right went to half the screen's pixels on a Retina screen and stayed.
    if width == 0 || height == 0 || state.request.traces_nothing() {
        return;
    }
    // Never before a picture asked for earlier.
    finisher.settle();
    let denoised = denoised.filter(|image| image.width == width && image.height == height);

    // Gathered first, then developed as one image. The photographic style's
    // bloom, sharpening, vignette and chromatic aberration are defined over a
    // neighbourhood, and a per-pixel loop cannot express any of them however it
    // is called — a viewport that developed pixel by pixel would silently drop
    // four controls the Image tab offers.
    //
    // A row per task: this walks every pixel of the accumulation buffer, which
    // is about 80 bytes each, and done on one core it was most of the cost
    // of showing a Solid frame — 8 of every 11 ms.
    use rayon::prelude::*;
    let source = fb.pixels();
    let mut scene_linear = vec![tequila_core::spectrum::Spectrum::ZERO; width * height];
    scene_linear.par_chunks_mut(width).enumerate().for_each(|(y, row)| {
        for (x, out) in row.iter_mut().enumerate() {
            let color = match &denoised {
                Some(image) => {
                    let i = (y * width + x) * 3;
                    tequila_core::spectrum::Spectrum::from_rendering_rgb(Vec3 {
                        x: image.data[i],
                        y: image.data[i + 1],
                        z: image.data[i + 2],
                    })
                }
                None => source[y * width + x].mean(),
            };
            *out = color.sanitized();
        }
    });
    let parts = |i: usize| fb.pixels()[i].first_instance;
    let picture = Picture::of(state, engine, began);
    let first = put_up(shared, &picture, style, display, &scene_linear, denoised.is_some(), &parts, selection);
    state.first_pixel_ms.get_or_insert(first);
}

/// What goes up with a picture besides its colours, taken from the view it
/// is of: the view can go on to its next while this one is made ready.
struct Picture {
    width: usize,
    height: usize,
    samples: u32,
    converged_fraction: f32,
    shading: Shading,
    /// The image's own pixels per point: a Retina screen's for a full-size
    /// Cycles frame, and one for Tequila's, which traces the points.
    density: f32,
    triangles: usize,
    instances: usize,
    resolution_divisor: u32,
    started: Instant,
    first_pixel_ms: Option<f64>,
    asked: Instant,
    engine: tequila_scene::render::RenderEngine,
    began: Instant,
}

impl Picture {
    fn of(state: &Built, engine: tequila_scene::render::RenderEngine, began: Instant) -> Picture {
        let fb = &state.framebuffer;
        Picture {
            width: fb.width,
            height: fb.height,
            samples: fb.min_samples(),
            // Another walk over every pixel, and a question only a progressive
            // render asks.
            converged_fraction: match state.request.shading {
                Shading::Fast => 1.0,
                Shading::Rendered => fb.converged_fraction(),
            },
            shading: state.request.shading,
            density: (fb.width as f32 * state.request.pixels_per_point / state.request.width.max(1) as f32).max(1.0),
            triangles: state.intersector.scene().triangle_count(),
            instances: state.intersector.scene().instances.len(),
            resolution_divisor: state.schedule.resolution_divisor,
            started: state.started,
            first_pixel_ms: state.first_pixel_ms,
            asked: state.asked,
            engine,
            began,
        }
    }
}

/// Develop `scene_linear` and put it up as `picture`'s, `part` the instance
/// each pixel shows. Gives how long the view's first picture took.
#[allow(clippy::too_many_arguments)]
fn put_up(
    shared: &Shared,
    picture: &Picture,
    style: ImageStyle,
    display: &DisplayPipeline,
    scene_linear: &[tequila_core::spectrum::Spectrum],
    denoised: bool,
    part: &dyn Fn(usize) -> u32,
    selection: &[u32],
) -> f64 {
    let &Picture { width, height, samples, .. } = picture;
    // A fast frame is display-referred already and carries no physical
    // radiance, so it is published through a plain sRGB transform with the
    // grade left at neutral. Running the user's exposure and their filmic
    // curve over it would be applying a photographic look to something that is
    // not a photograph — which is what turned the first version of this mode
    // into flat grey mush.
    let (style, display) = match picture.shading {
        Shading::Fast => (
            ImageStyle::default(),
            &DisplayPipeline::Builtin(tequila_color::DisplayTransform::Srgb),
        ),
        Shading::Rendered => (style, display),
    };
    let mut pixels = crate::profile::time("publish: develop", || style.develop_through(width, height, scene_linear, display));
    let under_outline = crate::profile::time("publish: outline", || outline_parts(&mut pixels, part, width, height, picture.density, selection));

    crate::view_timing::trace(format_args!(
        "published {width}x{height}{} in {:.1} ms",
        if denoised { " denoised" } else { "" },
        picture.began.elapsed().as_secs_f64() * 1000.0
    ));
    let elapsed = picture.started.elapsed().as_secs_f64();
    let first = picture.first_pixel_ms.unwrap_or(elapsed * 1000.0);

    let mut slot = shared.image.lock().unwrap();
    *slot = DisplayImage {
        width,
        height,
        pixels,
        samples,
        converged_fraction: picture.converged_fraction,
        samples_per_second: if elapsed > 0.0 {
            (samples as f64 * (width * height) as f64) / elapsed
        } else {
            0.0
        },
        triangles: picture.triangles,
        instances: picture.instances,
        milliseconds_to_first_pixel: first,
        denoised,
        elapsed_seconds: elapsed,
        resolution_divisor: picture.resolution_divisor,
        shading: picture.shading,
        engine: picture.engine,
        under_outline,
        asked: Some(picture.asked),
    };
    drop(slot);
    shared.image_generation.fetch_add(1, Ordering::Release);
    let waker = shared.waker.lock().unwrap().clone();
    if let Some(wake) = waker {
        wake();
    }
    first
}

/// Hand `state`'s picture to the denoising thread, to be denoised and put
/// up there. It takes what it needs with it. Says whether it was taken.
#[allow(clippy::too_many_arguments)]
fn hand_over(
    shared: &Arc<Shared>,
    finisher: &mut Finisher,
    state: &Built,
    style: ImageStyle,
    display: &DisplayPipeline,
    selection: &[u32],
    denoiser: Arc<dyn tequila_denoise::Denoise>,
    engine: tequila_scene::render::RenderEngine,
) -> bool {
    let began = Instant::now();
    let (buffers, settings) = denoise_input(state);
    let picture = Picture::of(state, engine, began);
    let parts: Vec<u32> = if selection.is_empty() { Vec::new() } else { state.framebuffer.pixels().iter().map(|p| p.first_instance).collect() };
    let (shared, display, selection) = (shared.clone(), display.clone(), selection.to_vec());
    finisher.hand_over(
        denoiser,
        buffers,
        settings,
        Box::new(move |given, image| {
            let colours = image.as_ref().map_or(&given.color, |image| &image.data);
            let scene_linear: Vec<_> = colours
                .chunks_exact(3)
                .map(|c| tequila_core::spectrum::Spectrum::from_rendering_rgb(Vec3 { x: c[0], y: c[1], z: c[2] }).sanitized())
                .collect();
            put_up(&shared, &picture, style, &display, &scene_linear, image.is_some(), &|i| parts[i], &selection);
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_preserves_samples_and_defers_new_requests() {
        fn until(mut ready: impl FnMut() -> bool) {
            let deadline = Instant::now() + Duration::from_secs(30);
            while !ready() {
                assert!(Instant::now() < deadline, "renderer did not reach the expected state");
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        let renderer = Orchestrator::new();
        let mut req = request();
        req.width = 32;
        req.height = 24;
        req.denoise = false;
        req.config.adaptive_sampling_threshold = 0.0;
        renderer.submit(req.clone());
        until(|| {
            let image = renderer.shared.image.lock().unwrap();
            image.resolution_divisor == 1 && image.samples >= 8
        });
        renderer.set_paused(true);
        until(|| renderer.shared.parked.load(Ordering::Acquire));
        let before = renderer.shared.image.lock().unwrap().clone();
        let generation = renderer.shared.image_generation.load(Ordering::Acquire);
        std::thread::sleep(Duration::from_millis(220));
        assert_eq!(generation, renderer.shared.image_generation.load(Ordering::Acquire));

        // Exposure still updates the displayed image without taking a sample.
        let mut style = ImageStyle::default();
        style.exposure = 1.0;
        renderer.set_style(style);
        until(|| renderer.shared.image_generation.load(Ordering::Acquire) > generation);
        assert_eq!(before.samples, renderer.shared.image.lock().unwrap().samples);
        renderer.set_paused(false);
        until(|| renderer.shared.image.lock().unwrap().samples > before.samples);

        renderer.set_paused(true);
        until(|| renderer.shared.parked.load(Ordering::Acquire));
        req.width = 48;
        renderer.submit(req);
        std::thread::sleep(Duration::from_millis(220));
        assert_eq!(renderer.shared.image.lock().unwrap().width, 32);
        renderer.set_paused(false);
        until(|| renderer.shared.image.lock().unwrap().width == 48);
    }

    /// The viewport's denoise switch keeps the samples so far: it changes
    /// the picture shown, put up again at once, and not the render. Any
    /// other change still starts again.
    #[test]
    fn switching_the_viewports_denoising_keeps_the_samples() {
        fn until(mut ready: impl FnMut() -> bool) {
            let deadline = Instant::now() + Duration::from_secs(30);
            while !ready() {
                assert!(Instant::now() < deadline, "renderer did not reach the expected state");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        let mut req = request();
        let mut toggled = req.clone();
        toggled.denoise = !req.denoise;
        assert!(req.differs_only_in_denoise(&toggled));
        assert!(!req.differs_only_in_denoise(&req.clone()), "the same request is not a switch");
        toggled.width += 8;
        assert!(!req.differs_only_in_denoise(&toggled), "a new size is more than the switch");

        let renderer = Orchestrator::new();
        req.width = 32;
        req.height = 24;
        req.denoise = false;
        req.config.adaptive_sampling_threshold = 0.0;
        renderer.submit(req.clone());
        until(|| {
            let image = renderer.shared.image.lock().unwrap();
            image.resolution_divisor == 1 && image.samples >= 16
        });
        let before = renderer.shared.image.lock().unwrap().samples;
        req.denoise = true;
        renderer.submit(req.clone());
        let denoiser = Denoiser::shared().is_ok() || tequila_denoise::GpuDenoiser::shared().is_ok();
        // Shown denoised, where there is a denoiser to show it with, and
        // never starting again from the first samples on the way. Waited
        // for rather than given a fixed time: the first denoise at a size
        // makes the graphics card's filters for it, a third of a second on
        // a quiet Mac and more on a busy one, which missed a window of 400 ms.
        let started = Instant::now();
        let mut shown_denoised = false;
        while !shown_denoised && started.elapsed() < Duration::from_secs(if denoiser { 30 } else { 1 }) {
            let image = renderer.shared.image.lock().unwrap().clone();
            assert!(image.resolution_divisor == 1 && image.samples >= before, "the switch started the render again: {before} -> {}", image.samples);
            shown_denoised |= image.denoised;
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(shown_denoised || !denoiser, "switched on, the picture was never shown denoised");
        req.width = 40;
        renderer.submit(req);
        until(|| renderer.shared.image.lock().unwrap().width == 40);
    }

    #[test]
    fn solid_starts_by_default_and_bounds_interactive_work() {
        assert_eq!(Shading::default(), Shading::Fast);
        for (w, h) in [(1920, 1080), (3840, 2160), (7680, 4320)] {
            let divisor = solid_divisor(w, h, true) as usize;
            assert!((w / divisor) * (h / divisor) <= 300_000);
            assert_eq!(solid_divisor(w, h, false), 1);
        }
    }

    #[test]
    fn camera_updates_reuse_the_accumulation_storage() {
        let device = Device::shared().unwrap();
        let mut req = request();
        req.shading = Shading::Fast;
        let first = rebuild(None, req.clone(), &device, false, Duration::ZERO);
        let storage = first.framebuffer.pixels().as_ptr();
        req.camera = Camera::look_at(Vec3::splat(5.0), Vec3::ZERO, Vec3::Y);
        let second = rebuild(Some(first), req, &device, false, Duration::ZERO);
        assert_eq!(storage, second.framebuffer.pixels().as_ptr());
        assert_eq!(second.framebuffer.min_samples(), 0);
    }

    /// What the Solid viewport actually shows while the camera is being
    /// dragged: a mouse moves the camera ~120 times a second, and this counts
    /// how many images come out the other end.
    ///
    /// Ignored by default (it takes a few seconds and wants a real scene):
    ///
    /// ```text
    /// TEQUILA_BENCH_SCENE=path/to/scene.tequila \
    ///   cargo test --release -p tequila-app solid_orbit_benchmark -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore]
    fn solid_orbit_benchmark() {
        let (scene, center, radius) = match std::env::var("TEQUILA_BENCH_SCENE") {
            Ok(path) => {
                let loaded = tequila_format::load(std::path::Path::new(&path)).expect("the scene loads");
                let bounds = tequila_scene::snapshot::visible_bounds(&loaded.document);
                let project = crate::project::Project::with_document(
                    loaded.document,
                    Arc::new(tequila_scene::demo::studio_environment()),
                );
                let center = (bounds.min + bounds.max) * 0.5;
                (project.scene(), center, (bounds.max - bounds.min).length() * 1.2)
            }
            Err(_) => (request().scene, Vec3::ZERO, 6.0),
        };
        let (width, height) = (1400, 800);
        let camera_at = |angle: f32| {
            let eye = center + Vec3 { x: angle.cos() * radius, y: radius * 0.4, z: angle.sin() * radius };
            Camera::look_at(eye, center, Vec3::Y)
        };
        let mut req = request();
        req.scene = scene;
        req.width = width;
        req.height = height;
        req.shading = Shading::Fast;
        req.interacting = true;

        let orchestrator = Orchestrator::new();
        req.camera = camera_at(0.0);
        orchestrator.submit(req.clone());
        let mut seen = 0u64;
        let warm = Instant::now();
        while orchestrator.take_image(&mut seen).is_none() {
            assert!(warm.elapsed() < Duration::from_secs(60), "no first image");
            std::thread::sleep(Duration::from_millis(5));
        }
        println!("first image after {:.0} ms (BVH build included)", warm.elapsed().as_secs_f64() * 1000.0);

        // Drag: a new camera every 1/120 s for three seconds.
        let started = Instant::now();
        let mut shown = 0;
        let mut frames = 0u32;
        while started.elapsed() < Duration::from_secs(3) {
            frames += 1;
            req.camera = camera_at(frames as f32 * 0.01);
            orchestrator.submit(req.clone());
            let tick = Instant::now();
            while tick.elapsed() < Duration::from_micros(8_333) {
                if orchestrator.take_image(&mut seen).is_some() {
                    shown += 1;
                }
                std::thread::sleep(Duration::from_micros(500));
            }
        }
        let seconds = started.elapsed().as_secs_f64();
        println!(
            "while dragging: {frames} camera moves, {shown} images shown = {:.1} images/s",
            shown as f64 / seconds
        );
    }

    /// What a Retina viewport costs: the same view at a pixel per point and
    /// at a Retina screen's pixels (an M3 Max MacBook's at the Compact text
    /// size, 889 x 908 points at 1.84 pixels a point), on Tequila's renderer
    /// and on Cycles on the graphics card - and Tequila's renderer tracing
    /// all the Retina pixels too, which is why it does not. For each: how
    /// long a camera move takes to come back denoised at full size, the
    /// samples a second after it, the pictures a second while orbiting and
    /// how wide they are, and how long letting go takes to come back clean.
    ///
    /// Ignored by default (it takes a minute or two). Cycles is measured when
    /// it is found; `TEQUILA_BENCH_SCENE` measures a scene of your own:
    ///
    /// ```text
    /// TEQUILA_CYCLES=path/to/cycles/build/bin \
    ///   cargo test --release -p tequila-app retina_viewport_benchmark -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore]
    fn retina_viewport_benchmark() {
        use tequila_scene::render::RenderEngine;
        let document = match std::env::var("TEQUILA_BENCH_SCENE") {
            Ok(path) => tequila_format::load(std::path::Path::new(&path)).expect("the scene loads").document,
            Err(_) => crate::starter_document(),
        };
        let bounds = tequila_scene::snapshot::visible_bounds(&document);
        let project = crate::project::Project::with_document(document, Arc::new(tequila_scene::demo::studio_environment()));
        let center = (bounds.min + bounds.max) * 0.5;
        let radius = (bounds.max - bounds.min).length() * 1.2;
        let camera_at = |angle: f32| {
            let eye = center + Vec3 { x: angle.sin() * radius, y: radius * 0.4, z: angle.cos() * radius };
            Camera::look_at(eye, center, Vec3::Y)
        };
        // As the application asks, from the document's settings.
        let settings = project.render_settings().clone();
        let base = RenderRequest {
            camera: camera_at(0.0),
            width: 0,
            height: 0,
            config: project.integrator_config(),
            scene: project.scene(),
            scene_generation: project.generation(),
            denoise: settings.denoise,
            denoise_strength: settings.denoise_strength,
            denoise_cadence: settings.denoise_cadence,
            prefilter_guides: Some(settings.prefilter_guides),
            reject_fireflies: settings.reject_fireflies,
            clamp_indirect: settings.clamp_indirect,
            clamp_direct: settings.clamp_direct,
            interacting: false,
            gpu_solid: false,
            shading: Shading::Rendered,
            engine: RenderEngine::Tequila,
            devices: Default::default(),
            pixels_per_point: 1.0,
            checker: None,
            submitted: Instant::now(),
        };
        let mut engines = vec![RenderEngine::Tequila];
        match tequila_render_cycles::available() {
            Ok(()) => engines.push(RenderEngine::CyclesGpu),
            Err(why) => println!("Cycles not measured: {why}"),
        }
        // The first picture at full size and denoised, and how long it took.
        let clean = |orchestrator: &Orchestrator, seen: &mut u64, width: usize, within: Duration| {
            let started = Instant::now();
            loop {
                if let Some(image) = orchestrator.take_image(seen) {
                    if image.width == width && image.denoised {
                        return Some((started.elapsed(), image));
                    }
                }
                if started.elapsed() > within {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        println!(
            "{:<10} {:>10} {:>10} {:>9} {:>8} {:>8} {:>10} {:>11} {:>10}",
            "engine", "asked", "traced", "clean ms", "spp/s", "Msamp/s", "orbit fps", "orbit width", "let go ms"
        );
        for engine in engines {
            let mut sizes = vec![(889, 908, 1.0), (1636, 1671, 1.84)];
            if engine == RenderEngine::Tequila {
                sizes.push((1636, 1671, 1.0));
            }
            for (width, height, pixels_per_point) in sizes {
                let orchestrator = Orchestrator::new();
                let mut seen = 0u64;
                let mut req = RenderRequest { width, height, engine, pixels_per_point, ..base.clone() };
                // What comes back: Tequila traces the points, Cycles the pixels.
                let (full, tall) = if engine == RenderEngine::Tequila { req.traced_size(tequila_denoise::GpuDenoiser::shared().is_ok()) } else { (width, height) };
                orchestrator.submit(req.clone());
                // Cycles starting, the denoiser made and the BVH built are
                // the same at either size: paid here, not measured.
                clean(&orchestrator, &mut seen, full, Duration::from_secs(600)).expect("no clean picture at first");

                req.camera = camera_at(0.6);
                orchestrator.submit(req.clone());
                let moved = Instant::now();
                let (first, mut latest) =
                    clean(&orchestrator, &mut seen, full, Duration::from_secs(60)).expect("no clean picture after a move");
                while moved.elapsed() < Duration::from_secs(5) {
                    if let Some(image) = orchestrator.take_image(&mut seen) {
                        latest = image;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                let spp = latest.samples as f64 / latest.elapsed_seconds.max(1e-3);

                // Orbiting: a new camera every 1/60 s for three seconds.
                req.interacting = true;
                let orbit = Instant::now();
                let (mut moves, mut widths) = (0u32, Vec::new());
                while orbit.elapsed() < Duration::from_secs(3) {
                    moves += 1;
                    req.camera = camera_at(0.6 + moves as f32 * 0.01);
                    orchestrator.submit(req.clone());
                    let tick = Instant::now();
                    while tick.elapsed() < Duration::from_micros(16_667) {
                        if let Some(image) = orchestrator.take_image(&mut seen) {
                            widths.push(image.width);
                        }
                        std::thread::sleep(Duration::from_micros(500));
                    }
                }
                let fps = widths.len() as f64 / orbit.elapsed().as_secs_f64();
                widths.sort_unstable();
                let typical = widths.get(widths.len() / 2).copied().unwrap_or(0);
                req.interacting = false;
                orchestrator.submit(req.clone());
                let (released, _) =
                    clean(&orchestrator, &mut seen, full, Duration::from_secs(60)).expect("no clean picture after letting go");
                println!(
                    "{:<10} {:>10} {:>10} {:>9.0} {:>8.1} {:>8.1} {:>10.1} {:>11} {:>10.0}",
                    format!("{engine:?}"),
                    format!("{width}x{height}"),
                    format!("{full}x{tall}"),
                    ms(first),
                    spp,
                    spp * (full * tall) as f64 / 1e6,
                    fps,
                    typical,
                    ms(released)
                );
            }
        }
    }

    /// The Solid pass runs each material's program pruned to what Solid
    /// shading reads; on a real textured scene, every pixel must come out
    /// exactly as it would from the full program.
    #[test]
    #[ignore]
    fn pruned_solid_programs_do_not_change_the_picture() {
        use tequila_render_core::preview;
        let path = std::env::var("TEQUILA_BENCH_SCENE").expect("set TEQUILA_BENCH_SCENE to a textured scene");
        let loaded = tequila_format::load(std::path::Path::new(&path)).expect("the scene loads");
        let bounds = tequila_scene::snapshot::visible_bounds(&loaded.document);
        let project = crate::project::Project::with_document(loaded.document, Arc::new(tequila_scene::demo::studio_environment()));
        let scene = project.scene();
        let textured = scene.programs.iter().flatten().filter(|p| !p.instructions.is_empty()).count();
        assert!(textured > 0, "the scene has no textured material to test with");
        let intersector = EmbreeIntersector::build(&Device::shared().unwrap(), (*scene).clone()).unwrap();
        let center = (bounds.min + bounds.max) * 0.5;
        let camera = Camera::look_at(center + Vec3 { x: 0.4, y: 0.3, z: 0.5 }, center, Vec3::Y);
        let rig = preview::Rig::for_view(camera.forward(), Vec3::Y);
        let pruned = preview::SolidPrograms::for_scene(&scene);
        let mut registers = tequila_render_core::shade::Registers::new();
        let mut scratch = tequila_render_core::material::Material::default();
        let (w, h) = (320, 200);
        let mut hits = 0;
        for y in 0..h {
            for x in 0..w {
                let film = tequila_core::math::Vec2 { x: (x as f32 + 0.5) / w as f32, y: (y as f32 + 0.5) / h as f32 };
                let ray = camera.pick_ray(film, w as f32 / h as f32);
                let full = preview::shade_ray(&intersector, ray, film, &rig, &mut registers, &mut scratch);
                let fast = preview::shade_ray_with(&intersector, ray, film, &rig, Some(&pruned), &mut registers, &mut scratch);
                assert_eq!(full.radiance, fast.radiance, "pixel ({x}, {y})");
                assert_eq!(full.albedo, fast.albedo, "pixel ({x}, {y})");
                hits += (!full.escaped) as usize;
            }
        }
        assert!(hits > w * h / 10, "the camera missed the model ({hits} hits)");
        println!("{} pixels identical, {hits} on the model, {textured} textured materials", w * h);
    }

    /// The viewport renders with the document's firefly rejection and
    /// indirect clamp, as the final render does. It always rejected and never
    /// clamped, so either setting changed the saved image and not the
    /// preview of it.
    #[test]
    fn the_viewport_renders_with_the_documents_firefly_settings() {
        let device = Device::shared().expect("an Embree device");
        let built = rebuild(
            None,
            RenderRequest { reject_fireflies: false, clamp_indirect: Some(4.0), ..request() },
            &device,
            false,
            Duration::ZERO,
        );
        assert!(!built.context.reject_fireflies, "fireflies rejected though the document says not to");
        assert_eq!(built.context.clamp_indirect, Some(4.0), "the document's clamp was ignored");
    }

    /// Tequila's renderer, still, with the document's cadence of four: each
    /// size's first picture comes after one sample and denoised, and a
    /// denoised picture is never covered by a noisier one of the same size
    /// before the next denoise. With the viewport's switch off, nothing is
    /// denoised.
    #[test]
    fn a_still_view_shows_each_size_after_one_sample_and_never_flickers() {
        if Denoiser::shared().is_err() && tequila_denoise::GpuDenoiser::shared().is_err() {
            eprintln!("skipped: no denoiser");
            return;
        }
        let renderer = Orchestrator::new();
        let mut req = request();
        req.width = 320;
        req.height = 240;
        req.denoise_cadence = 4;
        req.config.adaptive_sampling_threshold = 0.0;
        renderer.submit(req.clone());
        let mut seen = 0;
        let mut last: Option<DisplayImage> = None;
        let mut firsts = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(30);
        while last.as_ref().is_none_or(|i| i.resolution_divisor != 1 || i.samples < 12) {
            assert!(Instant::now() < deadline, "the still view never reached twelve samples at its size");
            if let Some(image) = renderer.take_image(&mut seen) {
                let same_size = last.as_ref().is_some_and(|l| (l.width, l.height) == (image.width, image.height));
                if !same_size {
                    firsts.push((image.width, image.samples, image.denoised));
                } else if let Some(before) = &last {
                    assert!(image.denoised || !before.denoised, "a {}x{} picture of {} samples went up noisy over a denoised one of {}", image.width, image.height, image.samples, before.samples);
                }
                last = Some(image);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let (_, samples, denoised) = *firsts.last().unwrap();
        assert_eq!(samples, 1, "the full size's first picture is of one sample: {firsts:?}");
        assert!(denoised, "and denoised: {firsts:?}");

        req.denoise = false;
        req.width = 200;
        renderer.submit(req);
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(500) {
            if let Some(image) = renderer.take_image(&mut seen) {
                assert!(!image.denoised || image.width != 200, "denoised with the viewport's denoising off");
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Tequila's renderer, the camera moving faster than it can trace a
    /// picture - a new one every millisecond, as a busy computer sees a
    /// mouse - still shows pictures of the move as it goes: a moving view's
    /// pass is never given up for the next camera. Given up, no picture of
    /// the move is ever shown, however long the camera goes on moving.
    ///
    /// The camera moves till five have been shown, not for a set time: on a
    /// computer shared with hundreds of other tests a picture can take half
    /// a second, and two seconds of moving showed three (GitHub's Windows
    /// runner) or four (its Mac) where a quiet computer shows dozens.
    #[test]
    fn a_moving_view_shows_pictures_however_fast_the_camera_moves() {
        let renderer = Orchestrator::new();
        let mut req = request();
        req.width = 1280;
        req.height = 960;
        // The passes alone, not the denoiser getting ready.
        req.denoise = false;
        req.interacting = true;
        let mut seen = 0;
        renderer.submit(req.clone());
        let deadline = Instant::now() + Duration::from_secs(30);
        while renderer.take_image(&mut seen).is_none() {
            assert!(Instant::now() < deadline, "the view never drew");
            std::thread::sleep(Duration::from_millis(5));
        }
        // Only pictures of the move count: each of a camera asked for after
        // it began, as the window stamps its requests, and not one more of
        // the first camera's coming in late.
        let (started, mut moves, mut shown) = (Instant::now(), 0u32, 0u32);
        let deadline = started + Duration::from_secs(30);
        while shown < 5 {
            assert!(Instant::now() < deadline, "{shown} pictures in {:.0} s of a camera moving every millisecond ({moves} moves)", started.elapsed().as_secs_f64());
            moves += 1;
            let a = moves as f32 * 0.002;
            req.camera = Camera::look_at(Vec3 { x: 4.0 * a.cos(), y: 4.0, z: 4.0 * a.sin() }, Vec3::ZERO, Vec3::Y);
            req.submitted = Instant::now();
            renderer.submit(req.clone());
            if renderer.take_image(&mut seen).is_some_and(|image| image.width > 0 && image.asked.is_some_and(|asked| asked >= started)) {
                shown += 1;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// The denoising thread gives a denoise up as soon as it is told to,
    /// and the next one gets its own picture, not the one given up.
    #[test]
    fn a_denoise_is_given_up_when_asked() {
        struct Slow;
        impl tequila_denoise::Denoise for Slow {
            fn denoise(&self, width: usize, height: usize, color: &[f32], _: &[f32], _: &[f32], _: DenoiseSettings) -> Result<tequila_denoise::DenoisedImage, String> {
                std::thread::sleep(Duration::from_millis(if color[0] == 1.0 { 400 } else { 1 }));
                Ok(tequila_denoise::DenoisedImage { width, height, data: color.to_vec() })
            }
        }
        let buffers = |value: f32| tequila_render_core::framebuffer::DenoiserBuffers { width: 2, height: 1, color: vec![value; 6], albedo: vec![0.0; 6], normal: vec![0.0; 6] };
        let mut finisher = Finisher::new();
        let started = Instant::now();
        let given_up = finisher.denoise(Arc::new(Slow), buffers(1.0), DenoiseSettings::default(), &|| started.elapsed() > Duration::from_millis(20));
        assert!(given_up.is_err());
        assert!(started.elapsed() < Duration::from_millis(200), "given up {:?} after asking", started.elapsed());
        let next = finisher.denoise(Arc::new(Slow), buffers(2.0), DenoiseSettings::default(), &|| false).expect("finished").expect("denoised");
        assert_eq!(next.data[0], 2.0, "the picture asked for, not the one given up");
    }

    /// A picture handed over to the denoising thread is put up there, while
    /// the one who handed it over goes on; waited for, it is up. One the
    /// denoiser fails on goes up as it was given.
    #[test]
    fn a_picture_handed_over_is_up_once_waited_for() {
        struct Slow;
        impl tequila_denoise::Denoise for Slow {
            fn denoise(&self, width: usize, height: usize, color: &[f32], _: &[f32], _: &[f32], _: DenoiseSettings) -> Result<tequila_denoise::DenoisedImage, String> {
                std::thread::sleep(Duration::from_millis(200));
                if color[0] == 3.0 {
                    return Err("a test's".into());
                }
                Ok(tequila_denoise::DenoisedImage { width, height, data: color.iter().map(|c| c + 10.0).collect() })
            }
        }
        let buffers = |value: f32| tequila_render_core::framebuffer::DenoiserBuffers { width: 2, height: 1, color: vec![value; 6], albedo: vec![0.0; 6], normal: vec![0.0; 6] };
        let up: Arc<Mutex<Vec<(f32, bool)>>> = Arc::default();
        let put_up = || -> PutUp {
            let up = up.clone();
            Box::new(move |given, image| up.lock().unwrap().push((image.as_ref().map_or(given.color[0], |i| i.data[0]), image.is_some())))
        };
        let mut finisher = Finisher::new();
        assert!(finisher.idle(), "nothing asked of it yet");
        finisher.settle();
        let started = Instant::now();
        finisher.hand_over(Arc::new(Slow), buffers(1.0), DenoiseSettings::default(), put_up());
        assert!(started.elapsed() < Duration::from_millis(100), "handing over took {:?}", started.elapsed());
        assert!(!finisher.idle(), "a picture is being denoised");
        finisher.settle();
        assert_eq!(*up.lock().unwrap(), [(11.0, true)]);
        assert!(finisher.idle());
        // Pictures stay in the order they were asked for, whichever way.
        finisher.hand_over(Arc::new(Slow), buffers(3.0), DenoiseSettings::default(), put_up());
        let after = finisher.denoise(Arc::new(Slow), buffers(2.0), DenoiseSettings::default(), &|| false).expect("finished").expect("denoised");
        assert_eq!(after.data[0], 12.0);
        assert_eq!(*up.lock().unwrap(), [(11.0, true), (3.0, false)], "the picture handed over first is up first");
        assert!(finisher.idle());
        // One given up on is still being denoised: not idle, though no
        // picture handed over is waited for.
        assert!(finisher.denoise(Arc::new(Slow), buffers(4.0), DenoiseSettings::default(), &|| true).is_err());
        assert!(!finisher.idle());
        let started = Instant::now();
        finisher.settle();
        assert!(started.elapsed() < Duration::from_millis(100), "waited {:?} for a picture nobody wants", started.elapsed());

        // The thread gone, with a denoiser that panicked: a picture is not
        // taken, for whoever has it to put up another way, and nothing waits.
        struct Broken;
        impl tequila_denoise::Denoise for Broken {
            fn denoise(&self, _: usize, _: usize, _: &[f32], _: &[f32], _: &[f32], _: DenoiseSettings) -> Result<tequila_denoise::DenoisedImage, String> {
                panic!("a test's denoiser")
            }
        }
        assert!(finisher.hand_over(Arc::new(Broken), buffers(5.0), DenoiseSettings::default(), put_up()));
        finisher.settle();
        assert!(!finisher.hand_over(Arc::new(Slow), buffers(6.0), DenoiseSettings::default(), put_up()), "taken by a thread that is gone");
        finisher.settle();
    }

    /// A still Rendered view on Tequila's renderer on the processor keeps
    /// adding samples past 16, where adaptive sampling begins: each picture
    /// it puts up has more than the one before.
    ///
    /// The Headphones sample stopped there. A pixel that settled at 16 and
    /// was woken by a noisy neighbour came back with its 16, and was given
    /// only as many more each pass as the pixels that never settled: the
    /// count shown, the fewest any pixel still sampling has, said 16 for as
    /// long as anyone watched (nine passes, 12 s, at the window's 1920x1079),
    /// while the picture refined under it, and trailed the picture by 20
    /// samples and more after. Woken pixels now catch up with the rest in
    /// the pass that wakes them (`tequila_render_cpu::render_pass`).
    ///
    /// The sample itself, small: the demo scene settles no pixel at all. The
    /// renderer is deterministic, so where its pixels wake is the same each
    /// run - here, seven pictures of 16 in a row before the fix.
    #[test]
    fn a_still_rendered_view_on_the_processor_keeps_adding_samples_past_16() {
        let mut req = headphones_request(320, 180);
        assert!(req.config.adaptive_sampling_threshold > 0.0, "the sample is lit to sample adaptively");
        // A picture after every pass: denoised, only those a denoise is due
        // for would go up.
        req.denoise = false;
        let renderer = Orchestrator::new();
        renderer.submit(req);
        let mut seen = 0;
        let mut shown: Vec<u32> = Vec::new();
        let mut settled = 0.0;
        let deadline = Instant::now() + Duration::from_secs(60);
        while shown.last().is_none_or(|&samples| samples < 48) {
            assert!(Instant::now() < deadline, "the view did not get to 48 samples: {shown:?}");
            if let Some(image) = renderer.take_image(&mut seen).filter(|image| image.resolution_divisor == 1) {
                shown.push(image.samples);
                settled = image.converged_fraction;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(shown.windows(2).all(|pair| pair[1] > pair[0]), "a picture with no more samples than the one before it: {shown:?}");
        assert!(settled > 0.3, "adaptive sampling settled {:.0}% of the pixels, too few for this to say anything", settled * 100.0);
    }

    /// The Headphones sample's still Rendered view as `docs/07` R4 times
    /// it, at 1920 x 1079, on each engine `TEQUILA_TIMED` names (`card`,
    /// `cycles`; both by default): the samples its full-size pictures show
    /// and how much has settled, each second for `TEQUILA_SECONDS` (20) after
    /// it is asked for. `TEQUILA_SOLID_FIRST` has Solid show for that many
    /// seconds first; `TEQUILA_GPU_COLD=<a new number>` has the card meet
    /// its kernels for the first time. Run by hand.
    #[test]
    #[ignore = "times the Headphones sample's Rendered view, for a person to read"]
    fn the_headphones_view_timed() {
        use tequila_scene::render::RenderEngine;
        let seconds: u64 = std::env::var("TEQUILA_SECONDS").ok().and_then(|s| s.parse().ok()).unwrap_or(20);
        let runs = std::env::var("TEQUILA_TIMED").unwrap_or_else(|_| "card,cycles".to_string());
        let _turn = CardTurn::take();
        for run in runs.split(',').map(str::trim) {
            let engine = match run {
                "card" => RenderEngine::TequilaGpu,
                "cycles" => RenderEngine::CyclesGpu,
                other => panic!("TEQUILA_TIMED: no run {other}"),
            };
            let renderer = Orchestrator::new();
            let mut req = RenderRequest { engine, ..headphones_request(1920, 1079) };
            if let Some(solid) = std::env::var("TEQUILA_SOLID_FIRST").ok().and_then(|s| s.parse().ok()) {
                renderer.submit(RenderRequest { shading: Shading::Fast, ..req.clone() });
                std::thread::sleep(Duration::from_secs_f64(solid));
                req.submitted = Instant::now();
            }
            let asked = Instant::now();
            renderer.submit(req);
            let mut seen = 0u64;
            let mut shown: Option<(u32, f32, f64, RenderEngine)> = None;
            let mut said = 1;
            while said <= seconds {
                if let Some(image) = renderer.take_image(&mut seen).filter(|image| image.resolution_divisor == 1 && image.width == 1920) {
                    if shown.is_none_or(|(_, _, _, drawn)| drawn != image.engine) {
                        println!("{run}: {:?}'s first full-size picture {:.2} s after it was asked for, {} samples", image.engine, asked.elapsed().as_secs_f64(), image.samples);
                    }
                    shown = Some((image.samples, image.converged_fraction, asked.elapsed().as_secs_f64(), image.engine));
                }
                if asked.elapsed() >= Duration::from_secs(said) {
                    if let Some((samples, settled, at, _)) = shown {
                        println!("{run} at {said:2} s: {samples:5} samples, {:5.1}% settled (shown at {at:.2} s)", settled * 100.0);
                    }
                    said += 1;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }

    /// The Headphones sample's Rendered view on the card as a colour is
    /// dragged, a part moved and the sky turned (`docs/07` R4.3): from each
    /// edit's scene asked for, the shapes and the sky it left shared with
    /// the last, to the first picture of it, and whose that is; the next
    /// asked for as it comes. Pictures not denoised, 1920 x 1079. Run by
    /// hand.
    #[test]
    #[ignore = "times edits in the Headphones sample's Rendered view, for a person to read"]
    fn the_headphones_edits_timed() {
        use tequila_scene::command::{Command, CommandBus};
        use tequila_scene::render::RenderEngine;
        let edits: usize = std::env::var("TEQUILA_EDITS").ok().and_then(|s| s.parse().ok()).unwrap_or(30);
        let _turn = CardTurn::take();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates/tequila-format/tests/data/first_headphones.tequila");
        let mut document = tequila_format::load(&path).expect("the first headphones").document;
        let (mut environments, mut meshes, mut bus) = (tequila_scene::environment::EnvironmentCache::new(), tequila_scene::snapshot::MeshCache::new(), CommandBus::new());
        let mut scene = |document: &tequila_scene::SceneDocument| {
            let environment = environments.environment(&document.environment);
            let (mut scene, _) = tequila_scene::snapshot::snapshot(document, environment, &mut meshes);
            scene.background = environments.background(&document.environment);
            Arc::new(scene)
        };
        let mut req = RenderRequest { engine: RenderEngine::TequilaGpu, denoise: false, ..headphones_request(1920, 1079) };
        req.scene = scene(&document);
        let renderer = Orchestrator::new();
        renderer.submit(req.clone());
        pictures_until(&renderer, 120, |i| i.engine == RenderEngine::TequilaGpu && i.width == 1920 && i.samples >= 16);
        let part = document.tree.iter().find(|n| n.mesh().is_some()).expect("a part").id;
        let material = document.tree.get(part).and_then(|n| n.material).expect("its material");
        for what in ["a colour dragged", "a part moved", "the sky turned"] {
            let (mut first, mut cards, mut last_card) = (Vec::new(), Vec::new(), Vec::new());
            for k in 0..edits {
                let t = k as f32 / edits as f32;
                match what {
                    "a colour dragged" => {
                        let mut graph = Box::new(document.materials.get(material).expect("the material").graph.clone());
                        graph.material_mut().base_color = tequila_core::spectrum::Spectrum { r: 0.2 + 0.6 * t, g: 0.3, b: 0.8 - 0.6 * t };
                        bus.apply(&mut document, Command::SetGraph { material, graph }).expect("the colour");
                    }
                    "a part moved" => {
                        let moved = tequila_core::math::Transform::translation(tequila_core::math::vec3(0.0005, 0.0, 0.0)) * document.tree.get(part).expect("the part").transform;
                        bus.apply(&mut document, Command::set_transform(part, moved)).expect("the part moved");
                    }
                    _ => document.environment.rotation += 0.02,
                }
                // A slider's drag is a still view's edits; a part's, in the
                // viewport, a moving one's.
                (req.scene, req.interacting) = (scene(&document), what == "a part moved");
                req.scene_generation += 1;
                req.submitted = Instant::now();
                let asked = req.submitted;
                renderer.submit(req.clone());
                let (picture, _) = pictures_until(&renderer, 60, |i| i.asked.is_some_and(|a| a >= asked) && i.samples > 0);
                first.push(asked.elapsed().as_secs_f64() * 1000.0);
                cards.push(picture.engine == RenderEngine::TequilaGpu);
            }
            // The drag let go of: how long the view takes to be the card's,
            // sharp, with 16 samples.
            req.interacting = false;
            let asked = Instant::now();
            req.submitted = asked;
            renderer.submit(req.clone());
            pictures_until(&renderer, 120, |i| i.engine == RenderEngine::TequilaGpu && i.width == 1920 && i.samples >= 16);
            last_card.push(asked.elapsed().as_secs_f64() * 1000.0);
            first.sort_by(f64::total_cmp);
            println!(
                "{what}: the first picture {:.0} ms after the edit in the middle, {:.0} ms at the most, {} of {edits} the card's; let go, 16 samples a pixel in {:.0} ms",
                first[first.len() / 2],
                first[first.len() - 1],
                cards.iter().filter(|&&c| c).count(),
                last_card[0],
            );
        }
    }

    /// The Headphones sample as the window asks for it in a still Rendered
    /// view on Tequila's renderer: its scene, camera and lighting.
    fn headphones_request(width: usize, height: usize) -> RenderRequest {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates/tequila-format/tests/data/first_headphones.tequila");
        let document = tequila_format::load(&path).expect("the first headphones").document;
        let mut environments = tequila_scene::environment::EnvironmentCache::new();
        let environment = environments.environment(&document.environment);
        let (mut scene, _) = tequila_scene::snapshot::snapshot(&document, environment, &mut tequila_scene::snapshot::MeshCache::new());
        scene.background = environments.background(&document.environment);
        let mut config = document.lighting.config();
        config.spectral = document.render.spectral;
        RenderRequest {
            camera: document.cameras.active().camera,
            width,
            height,
            config,
            scene: Arc::new(scene),
            reject_fireflies: document.render.reject_fireflies,
            clamp_indirect: document.render.clamp_indirect,
            clamp_direct: document.render.clamp_direct,
            ..request()
        }
    }

    fn request() -> RenderRequest {
        // The demo scene, which is still the fastest way to get real geometry
        // in front of the renderer in a test.
        let scene =
            tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2);
        RenderRequest {
            camera: Camera::look_at(Vec3::splat(4.0), Vec3::ZERO, Vec3::Y),
            width: 160,
            height: 120,
            config: IntegratorConfig::product(),
            scene: Arc::new(scene),
            scene_generation: 1,
            denoise: true,
            denoise_strength: 1.0,
            denoise_cadence: 1,
            prefilter_guides: None,
            reject_fireflies: true,
            clamp_indirect: None,
            clamp_direct: None,
            interacting: false,
            gpu_solid: false,
            shading: Shading::Rendered,
            // Tequila's own renderer, which these tests are about: the
            // default engine is Cycles on the graphics card, and every test
            // starting a card session of its own at once left one without.
            engine: tequila_scene::render::RenderEngine::Tequila,
            devices: Default::default(),
            pixels_per_point: 1.0,
            checker: None,
            submitted: Instant::now(),
        }
    }

    /// Whether this computer has no card Tequila's renderer can use there,
    /// which skips a test of the view on it, said; unless
    /// `TEQUILA_REQUIRE_RAY_QUERIES` asks for one.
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

    /// The view's tests on the card one at a time: they set how its set-up
    /// and its calls behave (`crate::card::VIEW_SETUP_DELAY`,
    /// `VIEW_SETUP_HELD`, `VIEW_SETUP_FAILS`, `VIEW_FAILS`).
    static CARD_VIEW_TESTS: Mutex<()> = Mutex::new(());

    /// A view test's turn on the card, which puts how the card behaves back
    /// as it was however the test ends.
    struct CardTurn(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

    impl CardTurn {
        fn take() -> CardTurn {
            let turn = CardTurn(CARD_VIEW_TESTS.lock().unwrap_or_else(|e| e.into_inner()));
            turn.reset();
            turn
        }

        fn reset(&self) {
            *crate::card::VIEW_SETUP_DELAY.lock().unwrap_or_else(|e| e.into_inner()) = None;
            crate::card::VIEW_SETUP_HELD.store(false, Ordering::Release);
            crate::card::VIEW_FAILS.store(false, Ordering::Release);
            crate::card::VIEW_SETUP_FAILS.store(false, Ordering::Release);
            crate::card::VIEW_FREE.store(u64::MAX, Ordering::Release);
        }
    }

    impl Drop for CardTurn {
        fn drop(&mut self) {
            self.reset();
        }
    }

    /// The demo scene in a Rendered view of Tequila's renderer on the card,
    /// denoising off, so its pictures are the samples' own.
    fn card_request() -> RenderRequest {
        let mut req = request();
        req.width = 96;
        req.height = 64;
        req.denoise = false;
        req.engine = tequila_scene::render::RenderEngine::TequilaGpu;
        req
    }

    /// The mean of a picture's colour, as displayed.
    fn mean_level(image: &DisplayImage) -> f64 {
        image.pixels.chunks_exact(4).map(|p| f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2])).sum::<f64>() / (image.pixels.len() / 4 * 3).max(1) as f64
    }

    /// The pictures of `renderer` until `done` says so of one, which is
    /// handed back, with every one before it.
    fn pictures_until(renderer: &Orchestrator, seconds: u64, done: impl Fn(&DisplayImage) -> bool) -> (DisplayImage, Vec<(Instant, DisplayImage)>) {
        let mut seen = 0;
        let mut before = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(seconds);
        loop {
            if let Some(image) = renderer.take_image(&mut seen) {
                if done(&image) {
                    return (image, before);
                }
                before.push((Instant::now(), image));
            }
            assert!(Instant::now() < deadline, "no such picture in {seconds} s; the last {:?}, the note {:?}", before.last().map(|(_, i)| (i.engine, i.samples, i.width)), renderer.engine_note());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Tequila's renderer on the card draws the Rendered view (`docs/07`
    /// R4.3), and its picture is the processor's: the demo scene still at
    /// its full size, the mean level of each against the other's.
    #[test]
    fn the_card_draws_the_rendered_view() {
        if no_card() {
            return;
        }
        let _turn = CardTurn::take();
        let renderer = Orchestrator::new();
        renderer.submit(card_request());
        let (card, _) = pictures_until(&renderer, 120, |i| i.engine == tequila_scene::render::RenderEngine::TequilaGpu && i.width == 96 && i.samples >= 64);
        assert_eq!(renderer.view_devices(), crate::card::card_here().clone().unwrap(), "the view names the card it is drawn on");
        drop(renderer);
        let processor = Orchestrator::new();
        let mut req = card_request();
        req.engine = tequila_scene::render::RenderEngine::Tequila;
        processor.submit(req);
        let (on_processor, _) = pictures_until(&processor, 120, |i| i.width == 96 && i.samples >= 64);
        let (a, b) = (mean_level(&card), mean_level(&on_processor));
        println!("the card's view {a:.2} at {} samples, the processor's {b:.2} at {}", card.samples, on_processor.samples);
        assert!((a - b).abs() < 1.5, "the card's view is not the processor's picture: {a:.2} against {b:.2}");
    }

    /// While the camera moves, the card draws the next picture as the last
    /// is denoised (`hand_over`): the pictures come in the order their
    /// cameras were asked for, each denoised, with the selection ringed; the
    /// camera stopped, the view settles on the picture it has without a
    /// move before it; and paused, no late picture comes in.
    #[test]
    fn a_moving_views_pictures_come_in_order_beside_the_next() {
        if no_card() || tequila_denoise::GpuDenoiser::shared().is_err() {
            return;
        }
        let _turn = CardTurn::take();
        let on_card = tequila_scene::render::RenderEngine::TequilaGpu;
        let mut req = card_request();
        (req.width, req.height, req.denoise) = (640, 400, true);
        req.config.adaptive_sampling_threshold = 0.0;
        let turned = |a: f32| Camera::look_at(Vec3 { x: 4.0 * a.cos(), y: 2.0, z: 4.0 * a.sin() }, Vec3::ZERO, Vec3::Y);
        let renderer = Orchestrator::new();
        renderer.set_selection(vec![0]);
        renderer.submit(req.clone());
        // The denoiser's filters are made for the moving size too by the
        // time a still picture has been up a while.
        pictures_until(&renderer, 120, |i| i.engine == on_card && i.width == 640 && i.samples >= 16);
        std::thread::sleep(Duration::from_millis(1500));
        let (started, mut seen, mut moves, mut shown) = (Instant::now(), 0, 0u32, Vec::new());
        renderer.take_image(&mut seen);
        req.interacting = true;
        while shown.len() < 30 {
            assert!(started.elapsed() < Duration::from_secs(60), "{} pictures of a moving camera in a minute", shown.len());
            moves += 1;
            req.camera = turned(moves as f32 * 0.002);
            req.submitted = Instant::now();
            renderer.submit(req.clone());
            shown.extend(renderer.take_image(&mut seen).filter(|i| i.asked.is_some_and(|asked| asked >= started)));
            std::thread::sleep(Duration::from_millis(1));
        }
        let beside = renderer.shared.handed_over.load(Ordering::Acquire);
        println!("{} pictures in {:.2} s, {beside} denoised beside the next", shown.len(), started.elapsed().as_secs_f64());
        assert!(!AHEAD || beside >= 15, "only {beside} of {} pictures were denoised beside the next", shown.len());
        assert!(shown.windows(2).all(|two| two[0].asked <= two[1].asked), "a picture came in after a later camera's");
        assert!(shown.iter().all(|i| i.engine == on_card && i.denoised), "a picture of the move was not the card's, denoised");
        assert!(shown.iter().filter(|i| i.width > 100).all(|i| !i.under_outline.is_empty()), "the selection was not ringed");

        // Paused as it moves: once parked, nothing more comes in.
        req.camera = turned(1.0);
        renderer.submit(req.clone());
        renderer.set_paused(true);
        while !renderer.shared.parked.load(Ordering::Acquire) {
            assert!(started.elapsed() < Duration::from_secs(90), "the renderer did not pause");
            std::thread::sleep(Duration::from_millis(1));
        }
        let up = renderer.shared.image_generation.load(Ordering::Acquire);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(renderer.shared.image_generation.load(Ordering::Acquire), up, "a picture came in after the pause");
        renderer.set_paused(false);

        // Still again: the same picture as a view that never moved. Kept
        // from settling at the same moment, both are looked at once their
        // samples are all in.
        (req.interacting, req.denoise) = (false, false);
        req.submitted = Instant::now();
        renderer.submit(req.clone());
        let last = req.submitted;
        let full = |i: &DisplayImage| i.engine == on_card && i.width == 640 && i.samples >= 256;
        let (moved, _) = pictures_until(&renderer, 120, |i| full(i) && i.asked >= Some(last));
        drop(renderer);
        let fresh = Orchestrator::new();
        fresh.set_selection(vec![0]);
        fresh.submit(req);
        let (still, _) = pictures_until(&fresh, 120, full);
        let (a, b) = (mean_level(&moved), mean_level(&still));
        println!("after the move {a:.3} at {} samples, without one {b:.3} at {}", moved.samples, still.samples);
        assert!((a - b).abs() < 0.2, "a move before it changed the still picture: {a:.3} against {b:.3}");
        assert_eq!(moved.under_outline.len(), still.under_outline.len());
    }

    /// Never a silent wait (`docs/07` R4.4): with the card a long while
    /// getting ready, the processor's picture is up within a second, the
    /// view says the card is being got ready once it has taken over one,
    /// and the card takes the view over when it is.
    #[test]
    fn the_processor_draws_the_view_while_the_card_gets_ready() {
        if no_card() {
            return;
        }
        let _turn = CardTurn::take();
        *crate::card::VIEW_SETUP_DELAY.lock().unwrap() = Some(Duration::from_secs(3));
        // Large enough that the processor has work left when the card comes:
        // at 96 x 64 a laptop had all 4 096 samples of the picture within
        // the three seconds once in a while, and the card nothing to draw.
        let mut wanted = card_request();
        (wanted.width, wanted.height) = (480, 270);
        let renderer = Orchestrator::new();
        let asked = Instant::now();
        renderer.submit(wanted);
        let (first, _) = pictures_until(&renderer, 30, |i| i.samples > 0);
        let waited = asked.elapsed();
        // The card is asked for as the first picture is begun, which is some
        // time after the request: the denoiser on the card is made first,
        // half a second or more on a laptop. Looked at a second and a half
        // after the request, the second the card is given had as often as not
        // not passed.
        let drawing = Instant::now();
        assert_eq!(first.engine, tequila_scene::render::RenderEngine::Tequila, "the first picture is the processor's");
        assert!(waited < Duration::from_secs(1), "the first picture took {waited:?}");
        let (_, before) = pictures_until(&renderer, 30, |i| {
            assert_eq!(i.engine, tequila_scene::render::RenderEngine::Tequila, "the card took over and nothing had been said of it");
            matches!(renderer.engine_note(), Some(EngineNote::Preparing(_)))
        });
        let said = drawing.elapsed();
        assert!(!before.is_empty());
        assert!(said < Duration::from_secs(2), "the view said nothing of the card for {said:?} after its first picture");
        let (card, _) = pictures_until(&renderer, 120, |i| i.engine == tequila_scene::render::RenderEngine::TequilaGpu);
        assert!(asked.elapsed() >= Duration::from_secs(3), "the card drew before it was ready");
        assert!(card.samples >= 1);
        assert_eq!(renderer.engine_note(), None, "the card draws, and the note stays up");
    }

    /// The card takes the view over from the processor's samples, past its
    /// adaptive sampling too: held back until the processor's picture has
    /// settled in places, its pixels holding several counts, the card's
    /// first picture has more samples than the processor's last. Started
    /// again, the Headphones' view fell from 44 samples to 1 as the card
    /// took over. Held for as long as that takes rather than for a set
    /// time: with the other tests busy, two seconds' work settled nowhere.
    #[test]
    fn the_card_goes_on_from_the_processors_samples() {
        if no_card() {
            return;
        }
        let _turn = CardTurn::take();
        crate::card::VIEW_SETUP_HELD.store(true, Ordering::Release);
        let renderer = Orchestrator::new();
        renderer.submit(card_request());
        let gpu = tequila_scene::render::RenderEngine::TequilaGpu;
        let (settled, _) = pictures_until(&renderer, 300, |i| i.engine != gpu && i.width == 96 && i.converged_fraction > 0.0);
        crate::card::VIEW_SETUP_HELD.store(false, Ordering::Release);
        let (card, before) = pictures_until(&renderer, 120, |i| i.engine == gpu);
        let last = before.iter().rev().map(|(_, i)| i).find(|i| i.width == 96).unwrap_or(&settled);
        println!(
            "the processor's last picture: {} samples, {:.0}% settled; the card's first: {} samples",
            last.samples,
            last.converged_fraction * 100.0,
            card.samples
        );
        assert_eq!(card.width, 96);
        assert!(card.samples > last.samples, "the card started the picture again: {} samples after the processor's {}", card.samples, last.samples);
    }

    /// The request `req` with its scene edited: the ball's colour, the
    /// shapes and the sky the scene's own.
    fn recoloured(req: &RenderRequest, red: f32) -> RenderRequest {
        let mut materials = req.scene.materials.clone();
        materials[0].base_color = tequila_core::spectrum::Spectrum { r: red, g: 0.1, b: 0.6 };
        let scene = tequila_render_core::scene::SceneSnapshot::new(req.scene.meshes.clone(), req.scene.instances.clone(), materials, req.scene.environment.clone());
        RenderRequest { scene: Arc::new(scene), scene_generation: req.scene_generation + 1, submitted: Instant::now(), ..req.clone() }
    }

    /// A colour changed in the card's Rendered view is the card's to draw at
    /// once (`docs/07` R4.3): with its set-up held back, every picture of
    /// the edited scene is the card's, and it settles on the picture of a
    /// view opened on that scene.
    #[test]
    fn the_card_draws_an_edit_at_once() {
        if no_card() {
            return;
        }
        let _turn = CardTurn::take();
        let gpu = tequila_scene::render::RenderEngine::TequilaGpu;
        let renderer = Orchestrator::new();
        let mut req = card_request();
        renderer.submit(req.clone());
        let (first, _) = pictures_until(&renderer, 120, |i| i.engine == gpu && i.width == 96 && i.samples >= 64);
        crate::card::VIEW_SETUP_HELD.store(true, Ordering::Release);
        let taken = crate::card::VIEW_EDITED.load(Ordering::Acquire);
        for k in 0..5 {
            req = recoloured(&req, 0.2 * k as f32);
            let asked = req.submitted;
            renderer.submit(req.clone());
            let (edited, _) = pictures_until(&renderer, 20, |i| i.asked.is_some_and(|a| a >= asked));
            assert_eq!(edited.engine, gpu, "edit {k}'s first picture is not the card's");
        }
        assert_eq!(crate::card::VIEW_EDITED.load(Ordering::Acquire), taken + 5);
        let asked = req.submitted;
        let (edited, _) = pictures_until(&renderer, 60, |i| i.engine == gpu && i.width == 96 && i.samples >= 64 && i.asked.is_some_and(|a| a >= asked));
        crate::card::VIEW_SETUP_HELD.store(false, Ordering::Release);
        drop(renderer);
        let fresh = Orchestrator::new();
        fresh.submit(req);
        let (fresh, _) = pictures_until(&fresh, 120, |i| i.engine == gpu && i.width == 96 && i.samples >= 64);
        let (a, b, before) = (mean_level(&edited), mean_level(&fresh), mean_level(&first));
        println!("before the edits {before:.2}, after {a:.2}, opened on the edited scene {b:.2}");
        assert!((a - b).abs() < 0.3, "the edited view is not the picture of its scene: {a:.2} against {b:.2}");
        assert!((a - before).abs() > 1.0, "the edits did not change the picture, so this says nothing");
    }

    /// A scene the card fails to set up is the processor's: its picture goes
    /// on gathering samples to the full size, and the view says why.
    #[test]
    fn a_view_the_card_fails_to_set_up_is_the_processors() {
        if no_card() {
            return;
        }
        let _turn = CardTurn::take();
        crate::card::VIEW_SETUP_FAILS.store(true, Ordering::Release);
        let renderer = Orchestrator::new();
        renderer.submit(card_request());
        let (first, _) = pictures_until(&renderer, 30, |i| i.width == 96 && i.samples >= 4 && matches!(renderer.engine_note(), Some(EngineNote::FellBack { .. })));
        match renderer.engine_note() {
            Some(EngineNote::FellBack { engine, why }) => {
                assert_eq!(engine, tequila_scene::render::RenderEngine::TequilaGpu);
                assert!(why.contains("failed setting the scene up"), "{why}");
            }
            other => panic!("the card failed, and the view says {other:?}"),
        }
        let (later, _) = pictures_until(&renderer, 30, |i| i.samples >= (first.samples * 2).max(64));
        assert_eq!(later.engine, tequila_scene::render::RenderEngine::Tequila, "the processor draws the view");
        assert!(matches!(renderer.engine_note(), Some(EngineNote::FellBack { .. })), "why went away while the processor draws");
    }

    /// A scene the card's memory has no room for is the processor's, and the
    /// view says how much it needs and how much is free (`docs/07` R4.5);
    /// once there is room, the card's. The card only told it is full.
    #[test]
    fn a_view_the_card_has_no_room_for_is_the_processors_until_there_is() {
        if no_card() {
            return;
        }
        let _turn = CardTurn::take();
        let gpu = tequila_scene::render::RenderEngine::TequilaGpu;
        crate::card::VIEW_FREE.store(100 << 20, Ordering::Release);
        let renderer = Orchestrator::new();
        let req = card_request();
        renderer.submit(req.clone());
        let (_, _) = pictures_until(&renderer, 60, |i| i.width == 96 && i.samples >= 4 && renderer.engine_note().is_some());
        match renderer.engine_note() {
            Some(EngineNote::FellBack { engine, why }) => {
                assert_eq!(engine, gpu);
                assert!(why.contains("graphics card's memory, and 0.1 GB is free"), "{why}");
            }
            other => panic!("the card has no room for the scene, and the view says {other:?}"),
        }
        crate::card::VIEW_FREE.store(u64::MAX, Ordering::Release);
        pictures_until(&renderer, 60, |i| i.engine == gpu && i.width == 96);
        assert_eq!(renderer.engine_note(), None, "the card draws, and the note stays up");

        // An edit with the card full again: what the scene holds there is
        // its own to use, so the card goes on drawing.
        crate::card::VIEW_FREE.store(100 << 20, Ordering::Release);
        let req = recoloured(&req, 0.9);
        let asked = req.submitted;
        renderer.submit(req);
        let (edited, _) = pictures_until(&renderer, 20, |i| i.asked.is_some_and(|a| a >= asked));
        assert_eq!(edited.engine, gpu, "a colour changed on a full card is the card's to draw");
    }

    /// Edits made while the card is still being got ready for the first
    /// scene: what was set up for that goes on to the last, rather than each
    /// edit setting the card up from nothing again.
    #[test]
    fn a_scene_edited_while_the_card_gets_ready_is_drawn_from_what_was_set_up() {
        if no_card() {
            return;
        }
        let _turn = CardTurn::take();
        let gpu = tequila_scene::render::RenderEngine::TequilaGpu;
        crate::card::VIEW_SETUP_HELD.store(true, Ordering::Release);
        let taken = crate::card::VIEW_EDITED.load(Ordering::Acquire);
        let renderer = Orchestrator::new();
        let mut req = card_request();
        renderer.submit(req.clone());
        pictures_until(&renderer, 30, |i| i.samples > 0);
        for k in 1..4 {
            req = recoloured(&req, 0.2 * k as f32);
            let asked = req.submitted;
            renderer.submit(req.clone());
            let (picture, _) = pictures_until(&renderer, 30, |i| i.asked.is_some_and(|a| a >= asked));
            assert_ne!(picture.engine, gpu, "the card drew before it was ready");
        }
        crate::card::VIEW_SETUP_HELD.store(false, Ordering::Release);
        pictures_until(&renderer, 120, |i| i.engine == gpu && i.width == 96);
        assert_eq!(crate::card::VIEW_EDITED.load(Ordering::Acquire), taken + 1, "the first scene's set-up was not gone on from");
    }

    /// The card is got ready while Solid shows, where Tequila's renderer on
    /// it is what the Rendered view would use, so the first Rendered view of
    /// a session waits for neither the card nor its kernel; once, however
    /// long Solid stays, and not where another engine is chosen.
    #[test]
    fn the_card_is_got_ready_while_solid_shows() {
        if no_card() {
            return;
        }
        let _turn = CardTurn::take();
        let got = || crate::card::VIEW_GOT_AHEAD.load(Ordering::Acquire);
        let before = got();
        let others = Orchestrator::new();
        others.submit(RenderRequest { shading: Shading::Fast, engine: tequila_scene::render::RenderEngine::Tequila, ..card_request() });
        let renderer = Orchestrator::new();
        let solid = RenderRequest { shading: Shading::Fast, ..card_request() };
        renderer.submit(solid.clone());
        let deadline = Instant::now() + Duration::from_secs(300);
        while got() == before {
            assert!(Instant::now() < deadline, "Solid showed for five minutes and the card was not got ready");
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(CYCLES_KEPT + Duration::from_millis(300));
        assert_eq!(got(), before + 1, "once a session, and only for its own engine");
        renderer.submit(RenderRequest { shading: Shading::Rendered, submitted: Instant::now(), ..solid });
        pictures_until(&renderer, 120, |i| i.engine == tequila_scene::render::RenderEngine::TequilaGpu && i.width == 96);
    }

    /// A card lost while it draws the view - a reset, a driver that fails -
    /// hands the view to the processor, which goes on drawing it and says
    /// why (`docs/07` R4.4). The card lost at the first call after a camera
    /// move: a still view this small the card finishes within a second.
    #[test]
    fn a_card_lost_in_the_view_hands_it_to_the_processor() {
        if no_card() {
            return;
        }
        let _turn = CardTurn::take();
        let renderer = Orchestrator::new();
        let req = card_request();
        renderer.submit(req.clone());
        pictures_until(&renderer, 120, |i| i.engine == tequila_scene::render::RenderEngine::TequilaGpu && i.width == 96 && i.samples >= 8);
        crate::card::VIEW_FAILS.store(true, Ordering::Release);
        let mut moved = req;
        moved.camera = Camera::look_at(tequila_core::math::vec3(4.0, 4.2, 4.0), Vec3::ZERO, Vec3::Y);
        moved.scene_generation += 1;
        moved.submitted = Instant::now();
        renderer.submit(moved);
        let (first, _) = pictures_until(&renderer, 60, |i| i.engine == tequila_scene::render::RenderEngine::Tequila && i.width == 96);
        let (after, _) = pictures_until(&renderer, 60, |i| i.engine == tequila_scene::render::RenderEngine::Tequila && i.width == 96 && i.samples > first.samples + 8);
        match renderer.engine_note() {
            Some(EngineNote::FellBack { engine, why }) => {
                assert_eq!(engine, tequila_scene::render::RenderEngine::TequilaGpu);
                assert!(why.contains("lost"), "{why}");
            }
            other => panic!("the processor draws the view, and nothing is said: {other:?}"),
        }
        assert!(after.samples > first.samples, "the processor goes on drawing the view");
    }

    /// Photon caustics switched on in a view the card draws: the view goes
    /// on, drawn by the processor if it must be, while the card's kernels
    /// for them are made; and the card draws it again, the light a glass
    /// ball throws on the floor in it as in the processor's.
    #[test]
    fn a_view_goes_on_as_its_caustics_come_on() {
        use tequila_core::math::vec3;
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::light::{Light, LightKind, LightSet, PointLight};
        if no_card() {
            return;
        }
        let _turn = CardTurn::take();
        let on_card = tequila_scene::render::RenderEngine::TequilaGpu;
        let mut req = card_request();
        req.camera = Camera::look_at(vec3(2.2, 6.5, 3.5), vec3(0.9, 0.0, 0.2), Vec3::Y);
        let mut scene = (*req.scene).clone().with_lights(Arc::new(LightSet::new(vec![Light::new(LightKind::Point(PointLight {
            position: vec3(-5.0, 6.0, -1.0),
            intensity: Spectrum::splat(60.0),
            radius: 0.1,
        }))])));
        scene.environment = Arc::new(tequila_render_core::environment::Environment::uniform(Spectrum::splat(0.25)));
        scene.background = tequila_render_core::environment::Background::Color(Spectrum::splat(0.2));
        scene.instances[1].shadow_catcher = Some(Default::default());
        scene.materials[0] = tequila_render_core::material::Material { specular_roughness: 0.0, ..tequila_materials::material_type::MaterialType::GlassSolid.defaults() };
        scene.programs.clear();
        req.scene = Arc::new(scene);
        let renderer = Orchestrator::new();
        renderer.submit(req.clone());
        let (without, _) = pictures_until(&renderer, 120, |i| i.engine == on_card && i.width == 96 && i.samples >= 64);
        req.config.caustics = true;
        let asked = Instant::now();
        req.submitted = asked;
        renderer.submit(req.clone());
        let (card, before) = pictures_until(&renderer, 120, |i| i.engine == on_card && i.width == 96 && i.samples >= 64 && i.asked.is_some_and(|at| at >= asked));
        let first = before.iter().find(|(_, i)| i.asked.is_some_and(|at| at >= asked)).map_or(asked.elapsed(), |(at, _)| *at - asked);
        drop(renderer);
        let processor = Orchestrator::new();
        req.engine = tequila_scene::render::RenderEngine::Tequila;
        processor.submit(req);
        let (on_processor, _) = pictures_until(&processor, 120, |i| i.width == 96 && i.samples >= 64);
        // The brightest block of six pixels over the floor in the open.
        let spot = |image: &DisplayImage| {
            let mean = |bx: usize, by: usize| (0..36).map(|i| (by * 6 + i / 6) * image.width + bx * 6 + i % 6).map(|i| image.pixels[i * 4..i * 4 + 3].iter().map(|&v| f64::from(v)).sum::<f64>()).sum::<f64>() / 108.0;
            (0..10 * 16).map(|b| mean(b % 16, b / 16) - mean(0, 0)).fold(0.0, f64::max)
        };
        println!("the first picture with caustics after {:.2} s; the spot {:.1} on the card, {:.1} on the processor, {:.1} without", first.as_secs_f64(), spot(&card), spot(&on_processor), spot(&without));
        assert!(first < Duration::from_secs(10), "the view stood still for {:.1} s", first.as_secs_f64());
        assert!(spot(&card) > 20.0 && spot(&without) < 10.0, "no spot: {:.1}, {:.1} without", spot(&card), spot(&without));
        assert!((spot(&card) - spot(&on_processor)).abs() < 6.0);
        let (a, b) = (mean_level(&card), mean_level(&on_processor));
        assert!((a - b).abs() < 1.5, "the card's view is not the processor's picture: {a:.2} against {b:.2}");
    }

    /// A view from exactly in a floor - Front, turned about a plane added as
    /// one - is the processor's while the camera stays there, and says why;
    /// the card draws it once the camera leaves, and hands it back when it
    /// returns.
    #[test]
    fn a_view_from_in_a_floor_is_the_processors_until_the_camera_leaves() {
        use tequila_core::math::vec3;
        if no_card() {
            return;
        }
        let _turn = CardTurn::take();
        let renderer = Orchestrator::new();
        let from = |height: f32| {
            let mut req = card_request();
            req.camera = Camera::look_at(vec3(0.3, height, 4.0), vec3(0.0, 0.8, 0.0), Vec3::Y);
            req
        };
        let scene = from(0.0).scene;
        let show = |height: f32| renderer.submit(RenderRequest { scene: scene.clone(), ..from(height) });
        let on_card = |i: &DisplayImage| i.engine == tequila_scene::render::RenderEngine::TequilaGpu;
        let in_the_floor = || {
            show(0.0);
            pictures_until(&renderer, 30, |i| !on_card(i) && i.width == 96 && i.samples >= 32);
            match renderer.engine_note() {
                Some(EngineNote::FellBack { why, .. }) => assert!(why.contains("the camera is exactly in a surface"), "{why}"),
                note => panic!("the view says why the processor draws it: {note:?}"),
            }
        };
        in_the_floor();
        show(0.5);
        pictures_until(&renderer, 30, |i| on_card(i) && i.width == 96 && i.samples >= 32);
        assert_eq!(renderer.engine_note(), None);
        in_the_floor();
    }

    /// A view the card would draw otherwise than the processor - manifold
    /// caustics, which the card does not look for - is the processor's, and
    /// the view says why.
    #[test]
    fn a_view_the_card_draws_otherwise_is_the_processors() {
        if no_card() {
            return;
        }
        let _turn = CardTurn::take();
        let renderer = Orchestrator::new();
        let mut req = card_request();
        req.config.caustics = true;
        req.config.caustics_method = tequila_render_core::settings::CausticsMethod::Manifold;
        renderer.submit(req);
        let (picture, _) = pictures_until(&renderer, 60, |i| i.width == 96 && i.samples >= 8 && renderer.engine_note().is_some());
        assert_eq!(picture.engine, tequila_scene::render::RenderEngine::Tequila);
        match renderer.engine_note() {
            Some(EngineNote::FellBack { engine, why }) => {
                assert_eq!(engine, tequila_scene::render::RenderEngine::TequilaGpu);
                assert!(why.contains("caustic"), "{why}");
            }
            other => panic!("nothing said of the card: {other:?}"),
        }
    }

    /// A graphics card Cycles can open but not render on - older than the
    /// kernels shipped, or with a driver too old for them, as a work PC's can
    /// be - leaves the viewport on Tequila's renderer, saying why, rather
    /// than black and silent. Made with kernel files no card can load.
    ///
    /// Ignored, to run on its own (`-- --ignored a_card_that_cannot`):
    /// Cycles reads its kernel folder once per process, so the broken one
    /// would leak into every other Cycles test. Needs `TEQUILA_CYCLES` and
    /// `TEQUILA_TEST_CYCLES_GPU`.
    #[test]
    #[ignore]
    fn a_card_that_cannot_render_falls_back_and_says_why() {
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        if std::env::var_os("TEQUILA_TEST_CYCLES_GPU").is_none() {
            eprintln!("skipped: TEQUILA_TEST_CYCLES_GPU is not set");
            return;
        }
        let broken = std::env::temp_dir().join(format!("tequila-broken-kernels-app-{}", std::process::id()));
        std::fs::create_dir_all(broken.join("lib")).unwrap();
        for name in ["kernel_sm_75.cubin.zst", "kernel_compute_75.ptx.zst", "kernel_optix.ptx.zst", "kernel_optix_shader_raytrace.ptx.zst"] {
            std::fs::write(broken.join("lib").join(name), b"not a kernel").unwrap();
        }
        std::env::set_var("TEQUILA_CYCLES_KERNELS", &broken);

        let renderer = Orchestrator::new();
        let mut req = request();
        req.width = 64;
        req.height = 48;
        req.engine = tequila_scene::render::RenderEngine::CyclesGpu;
        renderer.submit(req);

        let mut seen = 0;
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let note = renderer.engine_note();
            if let Some(image) = renderer.take_image(&mut seen) {
                let mean = image.pixels.chunks_exact(4).map(|p| f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2])).sum::<f64>()
                    / (image.pixels.len() / 4 * 3).max(1) as f64;
                if image.samples >= 4 && mean > 20.0 {
                    match note {
                        Some(EngineNote::FellBack { engine, why }) => {
                            assert_eq!(engine, tequila_scene::render::RenderEngine::CyclesGpu);
                            assert!(!why.is_empty(), "it fell back without saying why");
                            println!("fell back: {why}");
                            return;
                        }
                        other => panic!("a picture, but nothing said about the card: {other:?}"),
                    }
                }
            }
            assert!(Instant::now() < deadline, "a minute of a black viewport; the note says {note:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// While the card's Cycles kernels are built the view stands in - the
    /// same cards through CUDA, or a Mac's processor - and moves to the
    /// card once they are (`tequila_render_cycles::prepare`). The stand-in's
    /// picture stays up until the card's has as many samples: never one of
    /// fewer over it, as the view moves. A change after is answered at
    /// once. Needs `TEQUILA_CYCLES`, `TEQUILA_TEST_CYCLES_GPU` and a card
    /// whose kernels are built here (OptiX, Metal); these are taken to be
    /// still building, whether they are or not.
    #[test]
    fn the_stand_ins_picture_stays_up_as_the_view_moves_to_the_card() {
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        if std::env::var_os("TEQUILA_TEST_CYCLES_GPU").is_none() {
            eprintln!("skipped: TEQUILA_TEST_CYCLES_GPU is not set");
            return;
        }
        let engine = tequila_scene::render::RenderEngine::CyclesGpu;
        let plan = crate::render_devices::cycles_plan(engine, &Default::default(), tequila_render_core::devices::Use::View);
        if !tequila_render_cycles::prepare::builds_kernels(&plan.device) {
            eprintln!("skipped: {} builds no kernels here, so the view never stands in", plan.device);
            return;
        }
        let renderer = Orchestrator::new();
        renderer.kernels_building(true);
        let mut req = request();
        req.width = 64;
        req.height = 48;
        req.denoise = false;
        req.engine = engine;
        renderer.submit(req.clone());
        let (standing_in, _) = pictures_until(&renderer, 120, |i| i.width == 64 && i.samples >= 256);
        assert!(matches!(renderer.engine_note(), Some(EngineNote::StandingIn(_))), "the view does not stand in: {:?}", renderer.engine_note());
        // Away to Solid and back, it still stands in, and still says so.
        let until = |what: &str, enough: &dyn Fn(Option<EngineNote>) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(30);
            while !enough(renderer.engine_note()) {
                assert!(Instant::now() < deadline, "{what}: the note is {:?}", renderer.engine_note());
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        renderer.submit(RenderRequest { shading: Shading::Fast, ..req.clone() });
        until("in Solid", &|note| note.is_none());
        renderer.submit(req.clone());
        until("back in Rendered", &|note| matches!(note, Some(EngineNote::StandingIn(_))));
        // Its picture up again, over the preview's.
        let (standing_in, _) = pictures_until(&renderer, 120, |i| i.width == 64 && i.samples >= standing_in.samples);
        // The kernels ready: every picture from here has at least the
        // samples of the one before, the card's first among them.
        renderer.kernels_building(false);
        let mut seen = 0;
        let mut last = standing_in.samples;
        let mut on_card_since: Option<Instant> = None;
        let deadline = Instant::now() + Duration::from_secs(120);
        let card = loop {
            let on_card = renderer.engine_note().is_none();
            if let Some(image) = renderer.take_image(&mut seen) {
                assert!(image.samples >= last, "a picture of {} samples went over one of {last} as the view moved to the card", image.samples);
                last = image.samples;
                if on_card_since.is_some() {
                    break image;
                }
            }
            if on_card && on_card_since.is_none() {
                on_card_since = Some(Instant::now());
            }
            assert!(Instant::now() < deadline, "the card's picture never came: {last} samples, the note {:?}", renderer.engine_note());
            std::thread::sleep(Duration::from_millis(2));
        };
        println!("the stand-in's picture: {} samples; the card's first put up: {}", standing_in.samples, card.samples);
        assert_eq!(renderer.engine_note(), None, "the view is on the card, and something is said");
        // A camera moved is answered at once, with the picture it makes.
        let mut moved = req;
        moved.camera = Camera::look_at(tequila_core::math::vec3(4.0, 4.2, 4.0), Vec3::ZERO, Vec3::Y);
        moved.submitted = Instant::now();
        let asked = Instant::now();
        renderer.submit(moved);
        let (answer, _) = pictures_until(&renderer, 30, |i| i.samples < card.samples);
        println!("a camera moved: a picture of {} samples in {:.0} ms", answer.samples, asked.elapsed().as_secs_f64() * 1000.0);
    }

    /// Under Cycles the viewport shows the floor's reflection too: Tequila's,
    /// laid over Cycles' frames as they come. On black, where Cycles' own
    /// catcher could show none, the sphere shows in the floor below it, and
    /// the floor away from it stays black. Skipped where Cycles is not
    /// installed (`TEQUILA_CYCLES`).
    #[test]
    fn the_cycles_viewport_shows_the_floor_reflection() {
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let shot = |reflections: f32| {
            let renderer = Orchestrator::new();
            let mut req = request();
            req.width = 64;
            req.height = 48;
            req.denoise = false;
            req.engine = tequila_scene::render::RenderEngine::CyclesCpu;
            let mut scene = (*req.scene).clone();
            scene.instances[1].shadow_catcher =
                Some(tequila_render_core::scene::ShadowCatcher { reflections, ..Default::default() });
            scene.background = tequila_render_core::environment::Background::Color(tequila_core::spectrum::Spectrum::ZERO);
            req.scene = Arc::new(scene);
            renderer.submit(req);
            let mut seen = 0;
            let deadline = Instant::now() + Duration::from_secs(90);
            loop {
                if let Some(image) = renderer.take_image(&mut seen) {
                    if image.samples >= 16 && image.width == 64 {
                        return image;
                    }
                }
                assert!(Instant::now() < deadline, "Cycles never drew the viewport");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        // The floor under the sphere: the bottom rows of the view.
        let floor = |image: &DisplayImage| {
            let mut total = 0.0f64;
            for y in 36..48 {
                for x in 0..64 {
                    let p = &image.pixels[(y * 64 + x) * 4..(y * 64 + x) * 4 + 3];
                    total += f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2]);
                }
            }
            total / (12.0 * 64.0 * 3.0)
        };
        let (plain, mirrored) = (floor(&shot(0.0)), floor(&shot(1.0)));
        assert!(mirrored > plain + 5.0, "the floor's reflection did not show under Cycles: {mirrored} against {plain} without");
    }

    /// The light a glass ball throws on the floor comes into a Cycles view by
    /// itself, a moment after the first picture; follows the ball; and goes
    /// with caustics switched off. An orbit traces none.
    #[test]
    fn the_cycles_viewport_shows_the_light_glass_throws_on_the_floor() {
        use tequila_core::math::vec3;
        use tequila_core::spectrum::Spectrum;
        use tequila_render_core::light::{Light, LightKind, LightSet, PointLight};
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let mut req = request();
        (req.width, req.height, req.denoise) = (96, 72, false);
        req.engine = tequila_scene::render::RenderEngine::CyclesCpu;
        req.config.caustics = true;
        req.camera = Camera::look_at(vec3(2.2, 6.5, 3.5), vec3(0.9, 0.0, 0.2), Vec3::Y);
        let mut scene = (*req.scene).clone().with_lights(Arc::new(LightSet::new(vec![Light::new(LightKind::Point(PointLight {
            position: vec3(-5.0, 6.0, -1.0),
            intensity: Spectrum::splat(60.0),
            radius: 0.1,
        }))])));
        scene.environment = Arc::new(tequila_render_core::environment::Environment::uniform(Spectrum::splat(0.25)));
        scene.background = tequila_render_core::environment::Background::Color(Spectrum::splat(0.2));
        scene.instances[1].shadow_catcher = Some(Default::default());
        scene.materials[0] =
            tequila_render_core::material::Material { specular_roughness: 0.0, ..tequila_materials::material_type::MaterialType::GlassSolid.defaults() };
        scene.programs.clear();
        req.scene = Arc::new(scene);
        // How much brighter than the floor in the open, in a corner, a block
        // of six pixels is; and the brightest of them.
        let above = |image: &DisplayImage, (bx, by): (usize, usize)| {
            let mean = |bx: usize, by: usize| {
                let of = |i: usize| (by * 6 + i / 6) * image.width + bx * 6 + i % 6;
                (0..36).map(|i| image.pixels[of(i) * 4..of(i) * 4 + 3].iter().map(|&v| f64::from(v)).sum::<f64>()).sum::<f64>() / 108.0
            };
            mean(bx, by) - mean(0, 0)
        };
        let spot = |image: &DisplayImage| {
            (0..12 * 16).map(|b| (b % 16, b / 16)).map(|b| (b, above(image, b))).fold(((0, 0), 0.0), |most, b| if b.1 > most.1 { b } else { most })
        };
        let settled = |image: &DisplayImage| image.width == 96 && image.samples >= 32;
        let renderer = Orchestrator::new();
        renderer.submit(req.clone());
        let (lit, _) = pictures_until(&renderer, 120, |i| settled(i) && spot(i).1 > 20.0);
        let first = spot(&lit).0;
        // The ball moved: the spot goes with it.
        let mut moved = (*req.scene).clone();
        moved.instances[0].transform = tequila_core::math::Transform::translation(vec3(-0.8, 1.0, 0.0));
        req.scene = Arc::new(moved);
        req.scene_generation += 1;
        renderer.submit(req.clone());
        let (after, _) = pictures_until(&renderer, 120, |i| settled(i) && spot(i).1 > 20.0 && spot(i).0 != first);
        let second = spot(&after).0;
        assert!(second.0 < first.0, "the ball went left and its light from {first:?} to {second:?}");
        // And with caustics off there is none: the glass's shadow is there.
        req.config.caustics = false;
        renderer.submit(req);
        let (dark, _) = pictures_until(&renderer, 120, |i| settled(i) && above(i, second) < 0.0);
        println!("the spot {:.1} brighter than the open floor at {first:?}, {:.1} at {second:?}, and without caustics {:.1}", spot(&lit).1, spot(&after).1, above(&dark, second));
    }

    /// With the Cycles engine, a Rendered viewport shows Cycles' frames, with
    /// Cycles' sample count, and a camera move brings a different picture.
    /// Skipped where Cycles is not installed (`TEQUILA_CYCLES`).
    #[test]
    fn the_cycles_engine_draws_the_viewport() {
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let renderer = Orchestrator::new();
        let mut req = request();
        req.width = 64;
        req.height = 48;
        // The processor by default, which every machine with Cycles has;
        // TEQUILA_TEST_CYCLES_GPU tries the graphics card as well.
        req.engine = if std::env::var_os("TEQUILA_TEST_CYCLES_GPU").is_some() {
            tequila_scene::render::RenderEngine::CyclesGpu
        } else {
            tequila_scene::render::RenderEngine::CyclesCpu
        };
        renderer.submit(req.clone());

        let mut seen = 0;
        let mut wait = |what: &str, enough: &dyn Fn(&DisplayImage) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(60);
            loop {
                if let Some(image) = renderer.take_image(&mut seen) {
                    if enough(&image) {
                        return image;
                    }
                }
                assert!(Instant::now() < deadline, "Cycles never drew the viewport {what}");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let first = wait("at first", &|image| image.samples >= 4 && image.width == 64);
        // The colour channels: alpha is 255 whatever the picture.
        let mean = |image: &DisplayImage| {
            image.pixels.chunks_exact(4).map(|p| f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2])).sum::<f64>()
                / (image.pixels.len() / 4 * 3) as f64
        };
        assert!(mean(&first) > 20.0, "the viewport came out black: {}", mean(&first));

        req.camera = Camera::look_at(Vec3 { x: -3.0, y: 1.0, z: 2.0 }, Vec3::ZERO, Vec3::Y);
        renderer.submit(req.clone());
        let moved = wait("after the camera moved", &|image| image.samples >= 4 && image.width == 64);
        let difference = first.pixels.iter().zip(&moved.pixels).map(|(a, b)| a.abs_diff(*b) as u64).sum::<u64>();
        assert!(
            difference > 64 * 48,
            "the camera moved and the picture did not: difference {difference}, samples {} then {}, means {} then {}",
            first.samples,
            moved.samples,
            mean(&first),
            mean(&moved)
        );

        // A part dragged with the gizmo: the same scene with the sphere
        // somewhere else, which moves Cycles' object rather than translating.
        let mut dragged = (*req.scene).clone();
        dragged.instances[0].transform = tequila_core::math::Transform::translation(Vec3 { x: 0.6, y: 1.0, z: 0.3 });
        req.scene = Arc::new(dragged);
        req.scene_generation += 1;
        renderer.submit(req);
        let shifted = wait("after the part moved", &|image| image.samples >= 4 && image.width == 64);
        let difference = moved.pixels.iter().zip(&shifted.pixels).map(|(a, b)| a.abs_diff(*b) as u64).sum::<u64>();
        assert!(difference > 64 * 48, "the part moved and the picture did not: difference {difference}");

        let _ = shifted;

        // Selecting the sphere rings it, from Cycles' object pass. Once the
        // render has settled, so the only difference between two pictures
        // is the selection, not more samples.
        let mut generation = renderer.shared.image_generation.load(Ordering::Acquire);
        let mut quiet = Instant::now();
        let deadline = Instant::now() + Duration::from_secs(60);
        while quiet.elapsed() < Duration::from_millis(1500) {
            let now = renderer.shared.image_generation.load(Ordering::Acquire);
            if now != generation {
                generation = now;
                quiet = Instant::now();
            }
            assert!(Instant::now() < deadline, "the render never settled");
            std::thread::sleep(Duration::from_millis(20));
        }
        // Both pictures through the same redraw - a selection change, which
        // develops the frame already there - first selecting an instance
        // that does not exist, then the sphere: only the ring differs.
        let redraw = |selection: Vec<u32>| {
            let before = renderer.shared.image_generation.load(Ordering::Acquire);
            renderer.set_selection(selection);
            let redraw_by = Instant::now() + Duration::from_secs(10);
            while renderer.shared.image_generation.load(Ordering::Acquire) == before {
                assert!(Instant::now() < redraw_by, "selecting did not redraw the view");
                std::thread::sleep(Duration::from_millis(10));
            }
            renderer.shared.image.lock().unwrap().clone()
        };
        let plain = redraw(vec![999]);
        let ringed = redraw(vec![0]);
        let changed = ringed.pixels.chunks_exact(4).zip(plain.pixels.chunks_exact(4)).filter(|(a, b)| a != b).count();
        assert!(changed > 20, "selecting the sphere drew no outline ({changed} pixels changed)");
    }

    /// Solid on the graphics card, on a Retina screen: the card draws the
    /// view and the render thread traces nothing, so nothing it does puts
    /// up a picture of its own - not a selection, which develops the
    /// picture again to ring it, nor a new look or the denoise switch. A
    /// selection did: the framebuffer never traced into, empty and at a
    /// pixel a point, became the viewport's picture, and the size in the
    /// status bar went to half the screen's pixels and stayed.
    #[test]
    fn solid_on_the_graphics_card_puts_up_no_picture_of_the_renderers() {
        let renderer = Orchestrator::new();
        let mut req = request();
        req.shading = Shading::Fast;
        req.gpu_solid = true;
        req.pixels_per_point = 2.0;
        renderer.submit(req.clone());
        // Built: what a click picks against is there.
        let built_by = Instant::now() + Duration::from_secs(60);
        while renderer.picker().is_none() {
            assert!(Instant::now() < built_by, "the scene was never built");
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut seen = 0;
        let mut put_up = |what: &str| {
            std::thread::sleep(Duration::from_millis(500));
            if let Some(image) = renderer.take_image(&mut seen) {
                panic!("{what} put up the renderer's picture over the card's: {} x {}, {} samples", image.width, image.height, image.samples);
            }
        };
        put_up("building the scene");
        renderer.set_selection(vec![0]);
        put_up("selecting a part");
        renderer.set_selection(Vec::new());
        put_up("selecting nothing");
        renderer.set_style(ImageStyle { exposure: 1.0, ..ImageStyle::default() });
        put_up("a new look");
        req.denoise = !req.denoise;
        renderer.submit(req);
        put_up("the denoise switch");
        assert!(renderer.picker().is_some(), "a click still picks");
    }

    /// Tequila's renderer in the Rendered view on a Retina screen (two pixels
    /// a point here): a pixel per point while the view moves, and the
    /// screen's own pixels once it is still, where the graphics card can
    /// denoise them; a pixel per point throughout where it cannot. Stretched
    /// at rest, the picture was soft beside the panels around it.
    #[test]
    fn a_still_rendered_view_traces_the_screens_own_pixels() {
        let renderer = Orchestrator::new();
        let mut req = request();
        req.width = 128;
        req.height = 96;
        req.pixels_per_point = 2.0;
        req.shading = Shading::Rendered;
        req.engine = tequila_scene::render::RenderEngine::Tequila;
        let sharp = tequila_denoise::GpuDenoiser::shared().is_ok();
        let mut seen = 0;
        // The full width a picture stands for: interactive ones come a step
        // or two smaller still.
        let mut widths = |renderer: &Orchestrator, want: usize| {
            let deadline = Instant::now() + Duration::from_secs(60);
            loop {
                if let Some(image) = renderer.take_image(&mut seen) {
                    if image.width * image.resolution_divisor as usize == want {
                        return;
                    }
                }
                assert!(Instant::now() < deadline, "no picture {want} wide came back");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        req.interacting = true;
        renderer.submit(req.clone());
        widths(&renderer, 64);
        req.interacting = false;
        renderer.submit(req.clone());
        widths(&renderer, if sharp { 128 } else { 64 });
        assert_eq!(req.traced_size(sharp), if sharp { (128, 96) } else { (64, 48) });
        assert_eq!(RenderRequest { shading: Shading::Fast, ..req.clone() }.traced_size(sharp), (64, 48), "Solid stays a pixel per point");
    }

    /// The Cycles view is kept while the viewport shows something else for
    /// a moment, let go once it has for `CYCLES_KEPT` (half a second under
    /// test), with everything it held on the device, and made again when the
    /// viewport shows Rendered again. Kept paused, it held gigabytes on the
    /// graphics card for as long as Tequila ran. Skipped where Cycles is not
    /// installed (`TEQUILA_CYCLES`).
    /// A final render starting lets the viewport's Cycles view go at once,
    /// while the viewport is paused for it, rather than holding it beside
    /// the render's own; shown again afterwards, the view starts Cycles
    /// again and draws. Skipped where Cycles is not installed.
    #[test]
    fn a_final_render_starting_lets_the_cycles_view_go() {
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let renderer = Orchestrator::new();
        let mut req = request();
        req.width = 64;
        req.height = 48;
        req.engine = tequila_scene::render::RenderEngine::CyclesCpu;
        let mut seen = 0;
        let deadline = Instant::now() + Duration::from_secs(60);
        renderer.submit(req.clone());
        while !renderer.take_image(&mut seen).is_some_and(|image| image.samples >= 2 && image.width == 64) {
            assert!(Instant::now() < deadline, "Cycles never drew the viewport");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(renderer.keeps_cycles());
        // As the window does when a render begins: paused, and let go.
        renderer.set_paused(true);
        renderer.let_go();
        let deadline = Instant::now() + Duration::from_secs(2);
        while renderer.keeps_cycles() {
            assert!(Instant::now() < deadline, "the Cycles view was held through the final render");
            std::thread::sleep(Duration::from_millis(5));
        }
        renderer.set_paused(false);
        req.camera = Camera::look_at(Vec3::splat(4.5), Vec3::ZERO, Vec3::Y);
        renderer.submit(req);
        let deadline = Instant::now() + Duration::from_secs(60);
        while !renderer.take_image(&mut seen).is_some_and(|image| image.width == 64 && image.engine.is_cycles()) {
            assert!(Instant::now() < deadline, "the view never drew again");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(renderer.keeps_cycles(), "a Cycles view made again");
    }

    #[test]
    fn the_cycles_view_is_let_go_after_the_viewport_leaves_it() {
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let renderer = Orchestrator::new();
        let mut req = request();
        req.width = 64;
        req.height = 48;
        req.engine = tequila_scene::render::RenderEngine::CyclesCpu;
        req.shading = Shading::Rendered;
        let mut seen = 0;
        let drawn = |renderer: &Orchestrator, seen: &mut u64| {
            let deadline = Instant::now() + Duration::from_secs(60);
            loop {
                if renderer.take_image(seen).is_some_and(|image| image.samples >= 4 && image.width == 64) {
                    return;
                }
                assert!(Instant::now() < deadline, "Cycles never drew the viewport");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        renderer.submit(req.clone());
        drawn(&renderer, &mut seen);
        assert!(renderer.keeps_cycles());

        req.shading = Shading::Fast;
        renderer.submit(req.clone());
        std::thread::sleep(Duration::from_millis(100));
        assert!(renderer.keeps_cycles(), "let go at once: a look at Solid and back would start Cycles again");
        let deadline = Instant::now() + Duration::from_secs(10);
        while renderer.keeps_cycles() {
            assert!(Instant::now() < deadline, "the Cycles view was kept after the viewport left it");
            std::thread::sleep(Duration::from_millis(20));
        }

        // Back to Rendered: a view made again, and its picture.
        req.shading = Shading::Rendered;
        req.scene_generation += 1;
        renderer.submit(req.clone());
        let deadline = Instant::now() + Duration::from_secs(30);
        while !renderer.keeps_cycles() {
            assert!(Instant::now() < deadline, "no Cycles view was made again");
            std::thread::sleep(Duration::from_millis(10));
        }
        // The Solid pictures published before the switch, passed over.
        while renderer.take_image(&mut seen).is_some() {}
        drawn(&renderer, &mut seen);
    }

    /// A material changed in a Cycles viewport - a colour picked, a label
    /// resized - builds that material's shader again and nothing else, and a
    /// part dragged moves it: neither translates the scene again. Both did,
    /// at every step of the mouse, because each snapshot's lights and
    /// textures were new allocations and were compared by pointer; on a
    /// 200 MB model on a Mac, resizing a label closed Tequila. Skipped where
    /// Cycles is not installed (`TEQUILA_CYCLES`).
    #[test]
    fn a_material_edit_rebuilds_only_its_shader_in_the_cycles_viewport() {
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let mut view = crate::cycles_view::CyclesView::new(tequila_scene::render::RenderEngine::CyclesCpu).expect("a Cycles session");
        let mut req = request();
        req.width = 64;
        req.height = 48;
        req.engine = tequila_scene::render::RenderEngine::CyclesCpu;
        let mut framebuffer = tequila_render_core::framebuffer::Framebuffer::new(64, 48);
        // Red over green in the middle of the frame, where the sphere is, once
        // Cycles has some samples of the scene it was last given.
        let mut redness = |view: &mut crate::cycles_view::CyclesView, req: &RenderRequest| {
            let deadline = Instant::now() + Duration::from_secs(60);
            while !view.sync(req).expect("synced") {
                assert!(Instant::now() < deadline, "Cycles never took the change");
                view.take_frame(&mut framebuffer);
                std::thread::sleep(Duration::from_millis(10));
            }
            loop {
                // Asked again while waiting, as the render thread asks: a
                // view still after an edit goes on from its one-sample
                // picture.
                view.sync(req).expect("synced");
                if let Some(frame) = view.take_frame(&mut framebuffer) {
                    if frame.samples >= 8 && frame.width == 64 {
                        let pixels = framebuffer.pixels();
                        let (r, g) = (18..30)
                            .flat_map(|y| (24..40).map(move |x| y * 64 + x))
                            .fold((0.0f64, 0.0f64), |(r, g), i| (r + f64::from(pixels[i].sum.r), g + f64::from(pixels[i].sum.g)));
                        return r / g.max(1e-9);
                    }
                }
                assert!(Instant::now() < deadline, "Cycles never drew the change");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let before = redness(&mut view, &req);
        assert_eq!(view.translations(), 1);

        // The sphere painted red: one shader again, the meshes left alone.
        let mut painted = (*req.scene).clone();
        let material = painted.instances[0].material.index();
        painted.materials[material].base_color = tequila_core::spectrum::Spectrum { r: 0.8, g: 0.02, b: 0.02 };
        // Rebuilt around the same things, as the application's snapshots are.
        painted.lights = Arc::new((*painted.lights).clone());
        painted.textures = Arc::new((*painted.textures).clone());
        req.scene = Arc::new(painted);
        req.scene_generation += 1;
        let after = redness(&mut view, &req);
        assert!(after > before * 1.5, "the sphere did not turn red: red over green {before} then {after}");
        assert_eq!(view.translations(), 1, "a colour change translated the scene again");

        // And dragged: Cycles' object moves.
        let mut dragged = (*req.scene).clone();
        dragged.instances[0].transform = tequila_core::math::Transform::translation(Vec3 { x: 0.6, y: 1.0, z: 0.3 });
        dragged.lights = Arc::new((*dragged.lights).clone());
        req.scene = Arc::new(dragged);
        req.scene_generation += 1;
        redness(&mut view, &req);
        assert_eq!(view.translations(), 1, "a dragged part translated the scene again");
    }

    /// A library material with rounded edges dropped on a part while the
    /// Rendered view shows Cycles: the view's kernels are not loaded again,
    /// and the picture of the change comes. The Bevel that rounds the edges
    /// needs Cycles' kernels for shaders that trace rays, which with OptiX
    /// are a second program compiled for the card - five minutes on an RTX
    /// 2060, the view black or frozen on the picture before until it ended.
    /// Those kernels are now loaded with the view's first picture
    /// (`translate::keep_raytrace_kernels`). Driven on the processor, where
    /// loading them is quick but counted the same. Skipped where Cycles is
    /// not installed (`TEQUILA_CYCLES`) or counts no loads.
    #[test]
    fn a_material_with_rounded_edges_loads_no_kernels_in_the_cycles_viewport() {
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let mut view = crate::cycles_view::CyclesView::new(tequila_scene::render::RenderEngine::CyclesCpu).expect("a Cycles session");
        let mut req = request();
        req.width = 64;
        req.height = 48;
        req.engine = tequila_scene::render::RenderEngine::CyclesCpu;
        let mut framebuffer = tequila_render_core::framebuffer::Framebuffer::new(64, 48);
        // Synced as the render thread syncs, until a picture of the change
        // with some samples is in.
        let mut picture = |view: &mut crate::cycles_view::CyclesView, req: &RenderRequest| {
            let deadline = Instant::now() + Duration::from_secs(60);
            while !view.sync(req).expect("synced") {
                assert!(Instant::now() < deadline, "Cycles never took the change");
                view.take_frame(&mut framebuffer);
                std::thread::sleep(Duration::from_millis(10));
            }
            loop {
                view.sync(req).expect("synced");
                if view.take_frame(&mut framebuffer).is_some_and(|frame| frame.samples >= 4 && frame.width == 64) {
                    return;
                }
                assert!(Instant::now() < deadline, "no picture of the change");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        picture(&mut view, &req);
        let Some(loads) = view.kernel_loads() else {
            eprintln!("skipped: this Cycles library counts no kernel loads");
            return;
        };
        assert_eq!(loads, 1, "the view's first picture loads its kernels once");

        // Dropped from the library: a material of its own, with rounded
        // edges, the part's now - the whole scene is translated again.
        let mut dropped = (*req.scene).clone();
        let mut rounded = dropped.materials[dropped.instances[0].material.index()].clone();
        rounded.edge_radius = 0.01;
        dropped.materials.push(rounded);
        dropped.programs.resize(dropped.materials.len(), None);
        dropped.bumps.resize(dropped.materials.len(), None);
        dropped.instances[0].material = tequila_core::ids::MaterialId(dropped.materials.len() as u32 - 1);
        req.scene = Arc::new(dropped);
        req.scene_generation += 1;
        picture(&mut view, &req);
        assert_eq!(view.kernel_loads(), Some(1), "a material with rounded edges made Cycles load its kernels again");

        // And taken off again.
        let mut back = (*req.scene).clone();
        back.instances[0].material = tequila_core::ids::MaterialId(0);
        req.scene = Arc::new(back);
        req.scene_generation += 1;
        picture(&mut view, &req);
        assert_eq!(view.kernel_loads(), Some(1), "a material without rounded edges made Cycles load its kernels again");
    }

    /// Parts imported into a Cycles viewport on a card with memory of its
    /// own go into a session made afresh, the old one ended first, and the
    /// view shows them; a part deleted, the same; a colour picked keeps the
    /// session. Rebuilt inside the running session, an import or a delete
    /// ended on CUDA in an illegal-address error and the view fell back to
    /// the processor. Driven here on the processor, the renewal forced, as
    /// no NVIDIA card is at hand. Skipped where Cycles is not installed
    /// (`TEQUILA_CYCLES`).
    /// While the camera moves, Cycles is asked for a smaller picture, sized
    /// to how long pictures take; still a moment, its full size again,
    /// without anything new being asked.
    #[test]
    fn a_moving_camera_gets_a_smaller_picture_and_a_still_one_its_full_size() {
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let mut view = crate::cycles_view::CyclesView::new(tequila_scene::render::RenderEngine::CyclesCpu).expect("a Cycles session");
        let mut req = request();
        req.width = 1000;
        req.height = 750;
        req.engine = tequila_scene::render::RenderEngine::CyclesCpu;
        let mut framebuffer = tequila_render_core::framebuffer::Framebuffer::new(1000, 750);
        let deadline = Instant::now() + Duration::from_secs(120);
        // Synced, then the first picture after it.
        let picture = |view: &mut crate::cycles_view::CyclesView, req: &RenderRequest, framebuffer: &mut tequila_render_core::framebuffer::Framebuffer| {
            while !view.sync(req).expect("synced") {
                assert!(Instant::now() < deadline, "Cycles never took the change");
                view.take_frame(framebuffer);
                std::thread::sleep(Duration::from_millis(5));
            }
            loop {
                if let Some(frame) = view.take_frame(framebuffer) {
                    return frame;
                }
                assert!(Instant::now() < deadline, "Cycles never drew the change");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        // Cycles' own first picture after a restart may be coarser; the
        // view asks it for its full size.
        picture(&mut view, &req, &mut framebuffer);
        assert_eq!(view.size(), (1000, 750), "a still view renders at its size");
        assert!(!view.navigating());

        // Orbiting: the first move asks for a smaller picture; later ones
        // are sized to how long pictures take, which on this tiny scene can
        // be its full size again.
        for step in 1..=4 {
            let a = step as f32 * 0.15;
            req.camera = Camera::look_at(Vec3 { x: 4.0 * a.cos(), y: 4.0, z: 4.0 * a.sin() }, Vec3::ZERO, Vec3::Y);
            let moving = picture(&mut view, &req, &mut framebuffer);
            assert!(view.navigating(), "step {step}: moving");
            assert_eq!(view.traced_samples(), 1, "step {step}: a moving picture is one sample");
            let (w, h) = view.size();
            if step == 1 {
                assert!(w < 1000 && h < 750, "a moving view asks for a smaller picture, not {w}x{h}");
            }
            assert!(w <= 1000 && h <= 750 && moving.width <= w && moving.height <= h);
        }

        // Still a moment: the view's own size again, without a new request.
        std::thread::sleep(Duration::from_millis(250));
        let settled = picture(&mut view, &req, &mut framebuffer);
        let mut last = settled;
        while last.width != 1000 {
            assert!(Instant::now() < deadline, "the still view never went back to its size");
            std::thread::sleep(Duration::from_millis(5));
            if let Some(frame) = view.take_frame(&mut framebuffer) {
                last = frame;
            }
        }
        assert!(!view.navigating(), "still, it is not following a camera");
        assert_eq!(view.size(), (1000, 750), "and asks for its full size");
        assert!(view.traced_samples() > 1, "and goes on sampling");
    }

    /// A material edited, as a slider dragged edits it, is followed like a
    /// moving camera: a smaller picture of one sample, now that Cycles no
    /// longer makes one of its own after every change, and the view's size
    /// again a moment later. Skipped where Cycles is not installed
    /// (`TEQUILA_CYCLES`).
    #[test]
    fn an_edit_gets_a_smaller_picture_and_its_full_size_again() {
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let mut view = crate::cycles_view::CyclesView::new(tequila_scene::render::RenderEngine::CyclesCpu).expect("a Cycles session");
        let mut req = request();
        req.width = 1000;
        req.height = 750;
        req.engine = tequila_scene::render::RenderEngine::CyclesCpu;
        let mut framebuffer = tequila_render_core::framebuffer::Framebuffer::new(1000, 750);
        let deadline = Instant::now() + Duration::from_secs(120);
        let mut picture = |view: &mut crate::cycles_view::CyclesView, req: &RenderRequest| loop {
            if view.sync(req).expect("synced") {
                loop {
                    if let Some(frame) = view.take_frame(&mut framebuffer) {
                        return frame;
                    }
                    assert!(Instant::now() < deadline, "Cycles never drew the change");
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            assert!(Instant::now() < deadline, "Cycles never took the change");
            view.take_frame(&mut framebuffer);
            std::thread::sleep(Duration::from_millis(5));
        };
        picture(&mut view, &req);
        assert!(!view.navigating());

        let mut painted = (*req.scene).clone();
        let material = painted.instances[0].material.index();
        painted.materials[material].base_color = tequila_core::spectrum::Spectrum { r: 0.8, g: 0.02, b: 0.02 };
        painted.lights = Arc::new((*painted.lights).clone());
        painted.textures = Arc::new((*painted.textures).clone());
        req.scene = Arc::new(painted);
        req.scene_generation += 1;
        picture(&mut view, &req);
        assert!(view.navigating(), "an edit is followed like a moving camera");
        let (w, h) = view.size();
        assert!(w < 1000 && h < 750, "an edit asks for a smaller picture, not {w}x{h}");
        assert_eq!(view.traced_samples(), 1, "of one sample");

        // Still a moment: the view's size again, and on from one sample.
        std::thread::sleep(Duration::from_millis(250));
        picture(&mut view, &req);
        assert_eq!(view.size(), (1000, 750), "the edited view goes back to its size");
        assert!(view.traced_samples() > 1, "and goes on sampling");
    }

    /// A view too small to be divided still moves with one-sample pictures,
    /// and once still goes on to a still view's samples at the same size:
    /// nothing about the picture changed but how far Cycles takes it.
    /// Skipped where Cycles is not installed (`TEQUILA_CYCLES`).
    #[test]
    fn a_small_moving_view_is_one_sample_and_goes_on_once_still() {
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let mut view = crate::cycles_view::CyclesView::new(tequila_scene::render::RenderEngine::CyclesCpu).expect("a Cycles session");
        let mut req = request();
        req.width = 64;
        req.height = 48;
        req.engine = tequila_scene::render::RenderEngine::CyclesCpu;
        let mut framebuffer = tequila_render_core::framebuffer::Framebuffer::new(64, 48);
        let deadline = Instant::now() + Duration::from_secs(120);
        let mut picture = |view: &mut crate::cycles_view::CyclesView, req: &RenderRequest| loop {
            if view.sync(req).expect("synced") {
                loop {
                    if let Some(frame) = view.take_frame(&mut framebuffer) {
                        return frame;
                    }
                    assert!(Instant::now() < deadline, "Cycles never drew the change");
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            assert!(Instant::now() < deadline, "Cycles never took the change");
            view.take_frame(&mut framebuffer);
            std::thread::sleep(Duration::from_millis(5));
        };
        picture(&mut view, &req);
        req.camera = Camera::look_at(Vec3 { x: 4.0, y: 3.0, z: 3.0 }, Vec3::ZERO, Vec3::Y);
        picture(&mut view, &req);
        assert!(view.navigating());
        assert_eq!(view.size(), (64, 48), "too small to be divided");
        assert_eq!(view.traced_samples(), 1, "a moving picture is one sample");
        // Still a moment: Cycles goes on, at the same size, without anything
        // new being asked.
        std::thread::sleep(Duration::from_millis(250));
        picture(&mut view, &req);
        assert_eq!(view.size(), (64, 48));
        assert!(view.traced_samples() > 1, "a still view goes on sampling");
    }

    #[test]
    fn parts_imported_or_deleted_go_into_a_fresh_cycles_session() {
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let mut view = crate::cycles_view::CyclesView::new(tequila_scene::render::RenderEngine::CyclesCpu).expect("a Cycles session");
        view.renew_on_new_parts = true;
        let mut req = request();
        req.width = 64;
        req.height = 48;
        req.engine = tequila_scene::render::RenderEngine::CyclesCpu;
        let mut framebuffer = tequila_render_core::framebuffer::Framebuffer::new(64, 48);
        // Synced, and a picture of some samples drawn of it.
        let mut shown = |view: &mut crate::cycles_view::CyclesView, req: &RenderRequest| {
            let deadline = Instant::now() + Duration::from_secs(60);
            while !view.sync(req).expect("synced") {
                assert!(Instant::now() < deadline, "Cycles never took the change");
                view.take_frame(&mut framebuffer);
                std::thread::sleep(Duration::from_millis(10));
            }
            loop {
                // Asked again while waiting, as the render thread asks.
                view.sync(req).expect("synced");
                if view.take_frame(&mut framebuffer).is_some_and(|frame| frame.samples >= 4 && frame.width == 64) {
                    return;
                }
                assert!(Instant::now() < deadline, "Cycles never drew the change");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        shown(&mut view, &req);
        assert_eq!(view.renewals(), 0, "the first scene is the session's own");

        // A second sphere, as an import adds parts.
        let mut imported = (*req.scene).clone();
        let mut copy = imported.instances[0].clone();
        copy.id = tequila_core::ids::InstanceId(imported.instances.len() as u32);
        copy.transform = tequila_core::math::Transform::translation(Vec3 { x: 0.8, y: 1.0, z: 0.0 });
        imported.instances.push(copy);
        req.scene = Arc::new(imported);
        req.scene_generation += 1;
        shown(&mut view, &req);
        assert_eq!(view.renewals(), 1, "the import went into the running session");

        // Painted: the same session.
        let mut painted = (*req.scene).clone();
        let material = painted.instances[0].material.index();
        painted.materials[material].base_color = tequila_core::spectrum::Spectrum { r: 0.8, g: 0.02, b: 0.02 };
        painted.lights = Arc::new((*painted.lights).clone());
        painted.textures = Arc::new((*painted.textures).clone());
        req.scene = Arc::new(painted);
        req.scene_generation += 1;
        shown(&mut view, &req);
        assert_eq!(view.renewals(), 1, "a colour change made a new session");

        // The second sphere deleted.
        let mut deleted = (*req.scene).clone();
        deleted.instances.pop();
        deleted.lights = Arc::new((*deleted.lights).clone());
        req.scene = Arc::new(deleted);
        req.scene_generation += 1;
        shown(&mut view, &req);
        assert_eq!(view.renewals(), 2, "the delete went into the running session");
    }

    /// Hiding a part, showing it, deleting it, importing one, giving one
    /// another material, adding a lamp, moving it and undoing any of it change
    /// Cycles' scene in place, on the session there is: the scene translated
    /// again took a second and a half on 2,000 parts, and a card with memory
    /// of its own had a new session made for it first. What the session still holds of the hidden
    /// and deleted parts is let go by a session made afresh when the scene is
    /// next translated. Skipped where Cycles is not installed
    /// (`TEQUILA_CYCLES`).
    #[test]
    fn parts_and_lamps_that_come_go_or_change_stay_in_the_running_cycles_session() {
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        use tequila_core::math::{vec3, Transform};
        use tequila_core::spectrum::Spectrum;
        use tequila_materials::material_type::MaterialType;
        use tequila_render_core::material::Material;
        use tequila_scene::command::Command;
        use tequila_scene::material::MaterialDefinition;
        let plastic = |name: &str, r: f32, b: f32| MaterialDefinition::new(name, MaterialType::Plastic, Material::plastic(Spectrum { r, g: 0.1, b }, 0.3));
        let ball = |x: f32, material: usize| (tequila_scene::demo::uv_sphere(0.5, 32, 16), Transform::translation(vec3(x, 0.5, 0.0)), material);
        let document = tequila_scene::demo::document_of(vec![plastic("Red", 0.8, 0.1), plastic("Blue", 0.1, 0.8)], &[ball(-1.2, 0), ball(0.0, 1), ball(1.2, 0)]);
        let parts: Vec<_> = document.tree.iter().filter(|n| n.mesh().is_some()).map(|n| n.id).collect();
        let mut project = crate::project::Project::with_document(document, Arc::new(tequila_scene::demo::studio_environment()));

        let mut view = crate::cycles_view::CyclesView::new(tequila_scene::render::RenderEngine::CyclesCpu).expect("a Cycles session");
        view.renew_on_new_parts = true;
        let mut req = request();
        (req.width, req.height) = (64, 48);
        req.camera = Camera::look_at(Vec3 { x: 0.0, y: 1.0, z: 5.0 }, Vec3 { x: 0.0, y: 0.5, z: 0.0 }, Vec3::Y);
        req.engine = tequila_scene::render::RenderEngine::CyclesCpu;
        let mut framebuffer = tequila_render_core::framebuffer::Framebuffer::new(64, 48);
        // Synced, and a picture of the view at its size: which instances are
        // in it, by how many pixels each has.
        let mut shown = |view: &mut crate::cycles_view::CyclesView, project: &crate::project::Project| {
            req.scene = project.scene();
            req.scene_generation += 1;
            let deadline = Instant::now() + Duration::from_secs(60);
            while !view.sync(&req).expect("synced") {
                assert!(Instant::now() < deadline, "Cycles never took the change");
                view.take_frame(&mut framebuffer);
                std::thread::sleep(Duration::from_millis(10));
            }
            loop {
                view.sync(&req).expect("synced");
                if view.take_frame(&mut framebuffer).is_some_and(|frame| frame.samples >= 4 && frame.width == 64) {
                    break;
                }
                assert!(Instant::now() < deadline, "Cycles never drew the change");
                std::thread::sleep(Duration::from_millis(10));
            }
            parts
                .iter()
                .map(|part| match project.mapping().instance_of(*part) {
                    Some(instance) => framebuffer.pixels().iter().filter(|pixel| pixel.first_instance == instance.0).count(),
                    None => 0,
                })
                .collect::<Vec<usize>>()
        };

        let all = shown(&mut view, &project);
        assert!(all.iter().all(|&pixels| pixels > 20), "every ball is in the picture: {all:?}");
        let made = (view.translations(), view.renewals());

        project.apply(Command::set_visibility(parts[0], false)).expect("hidden");
        let hidden = shown(&mut view, &project);
        assert_eq!(hidden[0], 0, "the hidden ball is still there: {hidden:?}");
        assert_eq!(hidden[1..], all[1..], "the others moved, or are called each other");
        project.undo();
        assert_eq!(shown(&mut view, &project), all, "undone, the picture is not the one before");
        project.redo();
        assert_eq!(shown(&mut view, &project), hidden, "done again, the picture is not the one before");
        project.apply(Command::set_visibility_of([parts[1], parts[2]], false)).expect("hidden");
        project.apply(Command::set_visibility_of(parts.clone(), true)).expect("shown");
        assert_eq!(shown(&mut view, &project), all, "shown again, the picture is not the one before");
        assert_eq!((view.translations(), view.renewals()), made, "a part hidden or shown translated the scene again");

        // A lamp added while a part is hidden, moved, and gone again.
        project.apply(Command::set_visibility(parts[0], false)).expect("hidden");
        shown(&mut view, &project);
        project.apply(Command::AddLight { parent: None, name: "Lamp".into(), settings: Box::default() }).expect("a lamp");
        assert_eq!(shown(&mut view, &project), hidden, "a lamp moved the balls, or stands for one");
        let lamp = project.document().tree.iter().find(|n| n.light().is_some()).expect("the lamp").id;
        project.apply(Command::set_transform(lamp, Transform::translation(vec3(0.0, 3.0, 0.0)))).expect("moved");
        assert_eq!(shown(&mut view, &project), hidden, "a lamp moved the balls, or stands for one");
        project.undo();
        project.undo();
        shown(&mut view, &project);
        project.redo();
        project.redo();
        shown(&mut view, &project);
        assert_eq!((view.translations(), view.renewals()), made, "a lamp added or moved translated the scene again");

        // The lamp kept to one part, which Cycles is told as the scene is
        // translated: it is again, and as the session holds a part it no
        // longer has, in a new one.
        let to = |project: &crate::project::Project, nodes: Vec<tequila_scene::tree::NodeId>| {
            let mut settings = project.document().tree.get(lamp).and_then(|n| n.light()).expect("the lamp").clone();
            settings.links = (!nodes.is_empty()).then(|| tequila_scene::lighting::LightLinking { nodes, ..Default::default() });
            Command::SetLight { node: lamp, settings: Box::new(settings) }
        };
        let linked = to(&project, vec![parts[1]]);
        project.apply(linked).expect("linked");
        shown(&mut view, &project);
        assert_eq!((view.translations(), view.renewals()), (made.0 + 1, made.1 + 1), "the hidden ball went in the running session");
        // And with none hidden since, in the one there is.
        let free = to(&project, Vec::new());
        project.apply(free).expect("not linked");
        shown(&mut view, &project);
        assert_eq!((view.translations(), view.renewals()), (made.0 + 2, made.1 + 1), "a lamp no longer linked made a new session");
        // Deleted, imported or given another material, a part comes and goes
        // in place as well.
        let made = (view.translations(), view.renewals());
        project.undo();
        project.redo();
        let before = shown(&mut view, &project);
        assert_eq!((view.translations(), view.renewals()), made, "a step undone and done again translated the scene again");
        project.apply(Command::DeleteNodes { nodes: vec![parts[1]] }).expect("deleted");
        let deleted = shown(&mut view, &project);
        assert_eq!((deleted[1], deleted[2]), (0, before[2]), "the deleted ball is still there, or took another with it");
        project.undo();
        assert_eq!(shown(&mut view, &project), before, "undone, the picture is not the one before");
        let import = tequila_scene::demo::import_of(project.document(), vec![plastic("Green", 0.1, 0.1)], &[ball(-1.2, 0)]);
        project.apply(import).expect("imported");
        let imported = shown(&mut view, &project);
        assert_eq!(imported[1..], before[1..], "the others moved, or are called each other");
        let blue = project.document().tree.get(parts[1]).and_then(|n| n.material).expect("a material");
        project.apply(Command::AssignMaterial { nodes: vec![parts[2]], material: blue }).expect("in another material");
        assert_eq!(shown(&mut view, &project), imported, "a part in another material is another part, or elsewhere");
        assert_eq!((view.translations(), view.renewals()), made, "a part that came, went or changed translated the scene again");
        // The lamp linked again, and what is left of them is let go.
        let linked = to(&project, vec![parts[2]]);
        project.apply(linked).expect("linked");
        shown(&mut view, &project);
        assert_eq!((view.translations(), view.renewals()), (made.0 + 1, made.1 + 1), "what is left of a part went into the running session");
    }

    /// Orbiting a Cycles viewport shows Cycles' pictures as it goes, each a
    /// picture of the view. It showed none until the mouse stopped: every
    /// move restarted Cycles before its picture of the last was made, and the
    /// first picture after a restart was thrown away as having no samples,
    /// which it had. Skipped where Cycles is not installed (`TEQUILA_CYCLES`).
    #[test]
    fn the_cycles_viewport_shows_pictures_while_orbiting() {
        if let Err(why) = tequila_render_cycles::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let renderer = Orchestrator::new();
        let mut req = request();
        // Big enough that Cycles, on the processor, navigates with pictures
        // smaller than the view.
        req.width = 640;
        req.height = 480;
        // The processor by default, as in the test above.
        req.engine = if std::env::var_os("TEQUILA_TEST_CYCLES_GPU").is_some() {
            tequila_scene::render::RenderEngine::CyclesGpu
        } else {
            tequila_scene::render::RenderEngine::CyclesCpu
        };
        let camera_at = |angle: f32| Camera::look_at(Vec3 { x: 4.0 * angle.sin(), y: 2.0, z: 4.0 * angle.cos() }, Vec3::ZERO, Vec3::Y);
        req.camera = camera_at(0.0);
        renderer.submit(req.clone());
        let mut seen = 0;
        // Cycles starting and the scene translated are not what is tested.
        let deadline = Instant::now() + Duration::from_secs(120);
        while renderer.take_image(&mut seen).is_none() {
            assert!(Instant::now() < deadline, "Cycles never drew the viewport");
            std::thread::sleep(Duration::from_millis(10));
        }

        // A mouse turning the view sixty times a second, till five pictures
        // of the turn have come in: each of a camera asked for after it
        // began, as the window stamps its requests, not a still one of where
        // it began. Not for a set time: three seconds showed fewer on a
        // computer busy with other tests. A view that restarted Cycles at
        // every move shows none, however long the mouse goes on.
        req.interacting = true;
        let (started, mut moves, mut shown) = (Instant::now(), 0u32, Vec::new());
        let deadline = started + Duration::from_secs(60);
        while shown.len() < 5 {
            assert!(Instant::now() < deadline, "{} pictures in {:.0} s of orbiting ({moves} moves)", shown.len(), started.elapsed().as_secs_f64());
            moves += 1;
            req.camera = camera_at(moves as f32 * 0.01);
            req.submitted = Instant::now();
            renderer.submit(req.clone());
            let tick = Instant::now();
            while tick.elapsed() < Duration::from_micros(16_667) {
                if let Some(image) = renderer.take_image(&mut seen) {
                    if image.asked.is_some_and(|asked| asked >= started) {
                        shown.push(image);
                    }
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        // Each next camera went to Cycles as a picture came in, before the
        // picture was put up: Cycles rendered while Tequila drew.
        assert!(renderer.handed_early() > 0, "no camera went to Cycles before the picture in hand was put up");

        // Each a picture of the view at its own size, not a smaller picture
        // read as a larger one: block by block, near a settled one of where
        // the orbit ended.
        req.interacting = false;
        renderer.submit(req);
        let deadline = Instant::now() + Duration::from_secs(60);
        let settled = loop {
            if let Some(image) = renderer.take_image(&mut seen) {
                if image.width == 640 && image.samples >= 16 {
                    break image;
                }
            }
            assert!(Instant::now() < deadline, "the view never settled after the orbit");
            std::thread::sleep(Duration::from_millis(10));
        };
        let blocks = |image: &DisplayImage| -> Vec<f64> {
            let (w, h) = (image.width, image.height);
            let mut sums = vec![0.0; 8 * 6];
            for y in 0..h {
                for x in 0..w {
                    let p = &image.pixels[(y * w + x) * 4..(y * w + x) * 4 + 3];
                    sums[(y * 6 / h) * 8 + x * 8 / w] += (f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2])) / 3.0;
                }
            }
            sums.iter().map(|s| s / (w * h / 48) as f64).collect()
        };
        let reference = blocks(&settled);
        for image in shown.iter().rev().take(3) {
            let off = blocks(image).iter().zip(&reference).map(|(a, b)| (a - b).abs()).sum::<f64>() / 48.0;
            assert!(off < 30.0, "a {}x{} picture from the orbit is {off:.0} away from the view", image.width, image.height);
        }
    }

    /// The core contract of §9.1: the UI must get an image without ever
    /// blocking on the renderer.
    #[test]
    fn the_orchestrator_produces_images_without_blocking() {
        let orchestrator = Orchestrator::new();
        orchestrator.submit(request());

        let mut seen = 0u64;
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut image = None;
        while Instant::now() < deadline {
            if let Some(i) = orchestrator.take_image(&mut seen) {
                if i.samples > 0 {
                    image = Some(i);
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let image = image.expect("no image arrived within 30 s");
        assert!(image.width > 0 && image.height > 0);
        assert_eq!(image.pixels.len(), image.width * image.height * 4);
        assert!(image.triangles > 1000, "scene did not build");
        // The image must not be uniformly black: something has to have been lit.
        let lit = image
            .pixels
            .chunks(4)
            .filter(|p| p[0] > 8 || p[1] > 8)
            .count();
        assert!(
            lit > image.width * image.height / 20,
            "only {lit} pixels received any light"
        );
        // Alpha must be opaque for display.
        assert!(image.pixels.chunks(4).all(|p| p[3] == 255));
    }

    /// Accumulation must actually progress: a second look must be further
    /// converged than the first.
    #[test]
    fn accumulation_progresses_over_time() {
        let orchestrator = Orchestrator::new();
        orchestrator.submit(request());

        let mut seen = 0u64;
        let mut first = 0u32;
        let mut last = 0u32;
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if let Some(i) = orchestrator.take_image(&mut seen) {
                if first == 0 && i.samples > 0 {
                    first = i.samples;
                }
                last = last.max(i.samples);
                if last > first && first > 0 {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(first > 0, "never rendered anything");
        assert!(last > first, "accumulation stalled at {first} samples");
    }

    /// The outline goes *outside* the selection.
    ///
    /// Which side of the boundary it lands on is the whole design of the
    /// thing: painted inside, it covers the silhouette of the part being
    /// selected, and the one moment a person most needs to see an edge clearly
    /// is the moment they have just clicked it.
    #[test]
    fn the_outline_rings_the_selection_without_covering_it() {
        // A 9x9 image with a 3x3 block of instance 1 in the middle.
        let (w, h) = (9usize, 9usize);
        let mut fb = Framebuffer::new(w, h);
        for y in 3..6 {
            for x in 3..6 {
                fb.pixel_mut(x, y).first_instance = 1;
            }
        }
        let mut pixels = vec![0u8; w * h * 4];
        outline_selection(&mut pixels, &fb, w, h, 1.0, &[1]);

        let ringed = |x: usize, y: usize| pixels[(y * w + x) * 4] > 0;
        // Every pixel of the selection itself is untouched.
        for y in 3..6 {
            for x in 3..6 {
                assert!(!ringed(x, y), "the ring covered the part at ({x}, {y})");
            }
        }
        // The pixels immediately around it are ringed.
        for x in 2..7 {
            assert!(ringed(x, 2), "no ring above the part at x={x}");
            assert!(ringed(x, 6), "no ring below the part at x={x}");
        }
        // And it does not spread across the whole image.
        assert!(
            !ringed(0, 0),
            "the ring reached the far corner of the image"
        );
    }

    /// The ring is as wide in points on a Retina frame as on a standard one.
    /// Ringed in its own pixels, a Cycles frame at the screen's pixels had
    /// half the ring Solid draws around the same part.
    #[test]
    fn the_outline_is_as_wide_in_points_on_a_retina_frame() {
        let ring = |density: f32| {
            let (w, h) = (400usize, 300usize);
            let mut fb = Framebuffer::new(w, h);
            for y in 140..160 {
                for x in 190..210 {
                    fb.pixel_mut(x, y).first_instance = 1;
                }
            }
            let mut pixels = vec![0u8; w * h * 4];
            outline_selection(&mut pixels, &fb, w, h, density, &[1]);
            // Ringed pixels on the row through the middle, left of the part.
            (0..200).filter(|&x| pixels[(150 * w + x) * 4] > 0).count()
        };
        assert_eq!(ring(1.0), 1);
        assert_eq!(ring(2.0), 2);
        assert_eq!(ring(1.84), 2);
    }

    /// The ring is the square neighbourhood of the selection, exactly — the
    /// same pixels the brute-force search over every neighbour found, on a
    /// selection with holes, edges and two separate pieces, at both radii.
    #[test]
    fn the_outline_matches_a_search_of_every_neighbour() {
        for (w, h) in [(40usize, 30usize), (720, 710)] {
            let mut fb = Framebuffer::new(w, h);
            let mut state = 12345u32;
            for y in 0..h {
                for x in 0..w {
                    state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                    // Two blobs, one against the image's edge, and noise.
                    let blob = ((x as i32 - w as i32 / 3).pow(2) + (y as i32 - h as i32 / 2).pow(2)) < (w as i32 / 6).pow(2);
                    let edge = x < w / 10 && y > h / 2;
                    fb.pixel_mut(x, y).first_instance = if blob || edge { 4 } else if state >> 28 == 0 { 9 } else { 2 };
                }
            }
            let selected = [4u32, 9];
            let mut fast = vec![0u8; w * h * 4];
            outline_selection(&mut fast, &fb, w, h, 1.0, &selected);

            let radius = if w.min(h) > 700 { 2i32 } else { 1i32 };
            let is_selected = |x: i32, y: i32| selected.contains(&fb.pixel(x as usize, y as usize).first_instance);
            for y in 0..h as i32 {
                for x in 0..w as i32 {
                    let near = !is_selected(x, y)
                        && (-radius..=radius).any(|dy| {
                            (-radius..=radius).any(|dx| {
                                let (nx, ny) = (x + dx, y + dy);
                                nx >= 0 && ny >= 0 && nx < w as i32 && ny < h as i32 && is_selected(nx, ny)
                            })
                        });
                    let ringed = fast[(y as usize * w + x as usize) * 4] > 0;
                    assert_eq!(ringed, near, "({x}, {y}) in a {w}x{h} image");
                }
            }
        }
    }

    /// Nothing selected, nothing drawn. Worth its own test because the
    /// alternative — a boundary check that treats "no ids" as "every id" — is
    /// a one-character mistake that fills the frame with the ring colour.
    #[test]
    fn an_empty_selection_draws_nothing() {
        let (w, h) = (8usize, 8usize);
        let mut fb = Framebuffer::new(w, h);
        for y in 2..6 {
            for x in 2..6 {
                fb.pixel_mut(x, y).first_instance = 3;
            }
        }
        let mut pixels = vec![0u8; w * h * 4];
        outline_selection(&mut pixels, &fb, w, h, 1.0, &[]);
        assert!(pixels.iter().all(|b| *b == 0), "something was drawn");
    }

    /// Selecting a part must not restart the render.
    ///
    /// This is the reason the selection has a channel of its own instead of a
    /// field on the request. Request equality is what decides whether to
    /// restart, so a selection carried there would throw away every
    /// accumulated sample each time someone clicked a part — and clicking
    /// parts is what a person does constantly while assigning materials.
    #[test]
    fn selecting_does_not_restart_the_render() {
        let orchestrator = Orchestrator::new();
        orchestrator.submit(request());

        // Wait for the top of the resolution ladder, not merely for four
        // samples, and that is the whole reason this loop looks the way it
        // does. §9.2's ladder climbs on elapsed time and clears the
        // accumulation buffer at each rung, so a sample count read partway up
        // it falls again a moment later through no fault of the selection —
        // the renderer is simply filling a bigger buffer now. Waiting for
        // `resolution_divisor == 1` waits for the last rung: `update` clamps
        // there, so nothing can clear the buffer again until a *request*
        // does, which is exactly the thing this test is about. Keyed off four
        // samples alone the assertion below instead measured how loaded the
        // machine was, and failed under a parallel workspace run.
        let mut seen = 0u64;
        let mut before = 0u32;
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if let Some(i) = orchestrator.take_image(&mut seen) {
                if i.resolution_divisor == 1 && i.samples >= 4 {
                    before = i.samples;
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(before >= 4, "never got four samples at full resolution");

        let generation = orchestrator
            .shared
            .request_generation
            .load(Ordering::Acquire);
        orchestrator.set_selection(vec![0]);
        std::thread::sleep(Duration::from_millis(120));

        assert_eq!(
            orchestrator
                .shared
                .request_generation
                .load(Ordering::Acquire),
            generation,
            "selecting bumped the request generation, which restarts the render"
        );
        let image = orchestrator.take_image(&mut seen);
        // Asserted separately so that a ladder that somehow stepped again
        // says so, rather than surfacing as a baffling drop in samples.
        let divisor = image.as_ref().map_or(1, |i| i.resolution_divisor);
        assert_eq!(
            divisor, 1,
            "the resolution ladder stepped after it had already topped out"
        );
        let after = image.map_or(before, |i| i.samples);
        assert!(
            after >= before,
            "samples fell from {before} to {after} after a selection change"
        );
    }

    /// Dropping the orchestrator must stop and join the render thread rather
    /// than leaving it running.
    #[test]
    fn dropping_the_orchestrator_stops_the_thread() {
        let orchestrator = Orchestrator::new();
        orchestrator.submit(request());
        std::thread::sleep(Duration::from_millis(50));
        drop(orchestrator); // joins; would hang if the loop ignored `running`
    }

    /// Only a new camera on the same scene is a camera move: a scene edit, a
    /// resized view or another setting with it is not.
    #[test]
    fn a_camera_move_is_told_from_other_changes() {
        let req = request();
        let mut moved = req.clone();
        moved.camera = Camera::look_at(Vec3 { x: 4.0, y: 3.0, z: 3.0 }, Vec3::ZERO, Vec3::Y);
        moved.scene_generation += 1;
        assert!(req.differs_only_in_camera(&moved), "a new camera, the document's generation bumped with it");
        assert!(!req.differs_only_in_camera(&req.clone()), "nothing changed");
        let mut resized = moved.clone();
        resized.width += 1;
        assert!(!req.differs_only_in_camera(&resized), "and resized");
        let mut edited = moved.clone();
        edited.scene = Arc::new((*req.scene).clone());
        assert!(!req.differs_only_in_camera(&edited), "and the scene edited");
        let mut denoised = moved;
        denoised.denoise = !req.denoise;
        assert!(!req.differs_only_in_camera(&denoised), "and the denoiser switched");
    }

    #[test]
    fn resubmitting_an_identical_request_is_a_no_op() {
        let orchestrator = Orchestrator::new();
        orchestrator.submit(request());
        let generation = orchestrator
            .shared
            .request_generation
            .load(Ordering::Acquire);
        orchestrator.submit(request());
        assert_eq!(
            orchestrator
                .shared
                .request_generation
                .load(Ordering::Acquire),
            generation,
            "an identical request bumped the generation and would restart the render"
        );
    }

    /// Style changes must not go through the request path, or every exposure
    /// slider drag would throw the accumulated image away.
    #[test]
    fn style_changes_do_not_touch_the_render_request() {
        let orchestrator = Orchestrator::new();
        orchestrator.submit(request());
        let generation = orchestrator
            .shared
            .request_generation
            .load(Ordering::Acquire);
        orchestrator.set_style(ImageStyle {
            exposure: 1.5,
            ..Default::default()
        });
        assert_eq!(
            orchestrator
                .shared
                .request_generation
                .load(Ordering::Acquire),
            generation,
            "a style change restarted the render"
        );
    }

    /// A drag issues a transform change per frame. Rebuilding every per-mesh
    /// BLAS each time is what makes dragging a large assembly stutter, so the
    /// rebuild path has to take the in-place route — and the test asserts it
    /// by identity, since a rebuild would produce a different allocation.
    #[test]
    fn moving_an_instance_updates_the_bvh_rather_than_rebuilding_it() {
        let device = Device::shared().expect("Embree");
        let first = request();
        let built = rebuild(None, first.clone(), &device, false, Duration::ZERO);
        let original = Arc::as_ptr(&built.intersector);

        let mut moved_scene = (*first.scene).clone();
        for instance in &mut moved_scene.instances {
            instance.transform = tequila_core::math::Transform::translation(Vec3::splat(1.0));
        }
        let moved = RenderRequest {
            scene: Arc::new(moved_scene),
            scene_generation: first.scene_generation + 1,
            ..first.clone()
        };

        let after = rebuild(Some(built), moved, &device, false, Duration::ZERO);
        assert_eq!(
            Arc::as_ptr(&after.intersector),
            original,
            "a pure transform change rebuilt the whole BVH"
        );
    }

    /// And a change that is not merely a re-placement still rebuilds, or the
    /// BVH would describe geometry that is no longer there.
    #[test]
    fn changing_the_geometry_still_rebuilds() {
        let device = Device::shared().expect("Embree");
        let first = request();
        let built = rebuild(None, first.clone(), &device, false, Duration::ZERO);
        let original = Arc::as_ptr(&built.intersector);

        // One fewer instance is structural.
        let mut smaller = (*first.scene).clone();
        smaller.instances.truncate(1);
        let changed = RenderRequest {
            scene: Arc::new(smaller),
            scene_generation: first.scene_generation + 1,
            ..first.clone()
        };

        let after = rebuild(Some(built), changed, &device, false, Duration::ZERO);
        assert_ne!(
            Arc::as_ptr(&after.intersector),
            original,
            "a structural change was applied in place"
        );
    }
}
