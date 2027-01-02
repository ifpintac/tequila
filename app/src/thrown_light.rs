//! The light a product's glass and metal throw on the floor, traced beside a
//! live view ([`tequila_render_core::integrator::floor_light`]).
//!
//! It is the same from wherever it is seen, so an orbit needs none traced:
//! only a change to the scene or to how it is lit does. That takes a second or
//! so, on threads that give way to the view's own, and the view goes on with
//! the light it has until there is newer. One being traced is finished even if
//! the scene has changed again since: given up at each step of a slider, there
//! would be none to see until the hand let go.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::Arc;

use tequila_render_core::integrator::floor_light::{Detail, FloorLight};
use tequila_render_core::scene::SceneSnapshot;
use tequila_render_core::settings::IntegratorConfig;
use tequila_render_cpu::EmbreeIntersector;

/// The light on the floor of the scene a view shows, and the thread that
/// traces the next.
#[derive(Default)]
pub struct ThrownLight {
    /// What the newest was begun for.
    begun: Option<(Arc<SceneSnapshot>, IntegratorConfig, bool)>,
    tracing: Option<Tracing>,
    light: Option<Arc<FloorLight>>,
}

struct Tracing {
    done: Receiver<Option<FloorLight>>,
    stop: Arc<AtomicBool>,
}

/// Nobody is left to see it.
impl Drop for Tracing {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

impl ThrownLight {
    /// Bring it up to `scene` lit as `config` says, which `intersector` has or
    /// is about to: what is done is taken up, and what is missing begun.
    /// Never waits. `rough` as for
    /// [`tequila_render_core::integrator::floor_light::throws`].
    pub fn follow(&mut self, scene: &Arc<SceneSnapshot>, config: &IntegratorConfig, rough: bool, intersector: &Arc<EmbreeIntersector>) {
        if !config.photon_caustics() {
            self.clear();
            return;
        }
        if let Some(tracing) = &self.tracing {
            match tracing.done.try_recv() {
                Ok(light) => {
                    // The same light again, after a change that has nothing to
                    // do with it, is no news: whoever shows it starts its
                    // picture over for any that is.
                    if light.as_ref() != self.light.as_deref() {
                        self.light = light.map(Arc::new);
                    }
                    self.tracing = None;
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => self.tracing = None,
            }
        }
        if self.begun.as_ref().is_some_and(|(s, c, r)| Arc::ptr_eq(s, scene) && c == config && *r == rough) {
            return;
        }
        self.begun = Some((scene.clone(), config.clone(), rough));
        self.tracing = trace(scene.clone(), config.clone(), rough, intersector.clone());
    }

    /// The newest there is: `None` before the first, with caustics off, or
    /// where nothing throws any.
    pub fn light(&self) -> Option<&Arc<FloorLight>> {
        self.light.as_ref()
    }

    /// Let go of it all, and stop what is being traced.
    pub fn clear(&mut self) {
        *self = ThrownLight::default();
    }
}

/// Trace the light in `scene` on a thread of its own.
fn trace(scene: Arc<SceneSnapshot>, config: IntegratorConfig, rough: bool, like: Arc<EmbreeIntersector>) -> Option<Tracing> {
    let (send, done) = std::sync::mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let told = stop.clone();
    let work = move || {
        let started = std::time::Instant::now();
        let stopped = || told.load(Ordering::Acquire);
        let threads = std::thread::available_parallelism().map_or(2, |n| n.get()).saturating_sub(2).max(1);
        let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).thread_name(|i| format!("tequila-thrown-{i}")).start_handler(|_| crate::batch::set_priority(false)).build();
        let traced = || {
            // The view's own meshes in it, as they are; let go of at once, so
            // that a part being dragged moves in place (`rebuild`).
            let stage = tequila_render_cpu::floor_stage(&scene, rough, Some(&like));
            drop(like);
            Ok(match stage? {
                Some(stage) => FloorLight::trace(&scene, &stage, &config, rough, Detail::VIEW, 0, Some(&tequila_denoise::clean_light), &stopped),
                None => None,
            })
        };
        let light: Result<Option<FloorLight>, String> = match pool {
            Ok(pool) => pool.install(traced),
            Err(_) => traced(),
        };
        if stopped() {
            return;
        }
        crate::view_timing::trace(format_args!("the light thrown on the floor traced in {:.0} ms", started.elapsed().as_secs_f64() * 1000.0));
        let light = light.unwrap_or_else(|error| {
            eprintln!("Tequila: the light thrown on the floor could not be traced: {error}");
            None
        });
        let _ = send.send(light);
    };
    std::thread::Builder::new().name("tequila-thrown".into()).spawn(work).ok()?;
    Some(Tracing { done, stop })
}
