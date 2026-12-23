//! A graphics card's render kernels, built before anything waits for them.
//!
//! OptiX's kernels are compiled for the card by its driver, and Metal's from
//! source, the first time a version of Cycles meets the card: one program
//! for plain scenes, and a second, far larger one for shaders that trace
//! rays of their own - the Bevel that rounds a part's edges, which nearly
//! every library material asks for, and ambient occlusion. Measured from
//! nothing, the larger one kept the first Rendered view of a scene black
//! for five minutes on an RTX 2060 and a minute and a half on an M3 Max,
//! with the processor busy compiling and everything else slow beside it;
//! once built, both are cached, until the next version of Tequila brings
//! the next version of the kernels. CUDA and HIP ship their kernels built,
//! and the processor needs none.
//!
//! So the kernels of the card a view or a render is to use are built here,
//! on a thread of their own, by the library's `fsc_prepare_kernels`: the
//! card's device and nothing else, a fraction of the memory a session
//! takes, beside whatever renders meanwhile. Until they are ready the
//! Rendered view renders on a stand-in that needs no building
//! ([`stand_in`]) - the same NVIDIA cards through CUDA, or a Mac's
//! processor - and moves to the card once they are. A final render goes to
//! the same stand-in and is finished there, unless that is the processor:
//! then it waits for them ([`ready_or_stand_in`]).
//!
//! A library from before `fsc_prepare_kernels` builds them as it always
//! did, at the first render that needs them: every device is ready for it.

use std::collections::HashMap;
use std::sync::{Condvar, Mutex, OnceLock};

/// Where the kernels of a device stand.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Readiness {
    /// Built, or never needing to be: render on it.
    Ready,
    /// Being built now.
    Building,
    /// The build failed, with Cycles' reason. A session on the device
    /// tries again itself, and falls back as it always did.
    Failed(String),
}

/// Whether `device` (as [`crate::Session::live`] takes it: a kind, an id,
/// or a line each of several) renders with kernels built on this computer:
/// OptiX's, compiled for the card by its driver, or Metal's, compiled from
/// source. CUDA's and HIP's ship built, and the processor's are in the
/// library.
pub fn builds_kernels(device: &str) -> bool {
    device.lines().map(|line| line.trim().to_ascii_uppercase()).any(|line| line == "OPTIX" || line.ends_with("_OPTIX") || line.starts_with("METAL"))
}

/// What renders in `device`'s place while its kernels are built: the same
/// NVIDIA cards through CUDA, whose kernels ship built and include those for
/// rounded edges, or the processor where nothing else needs no building (a
/// Mac's Metal).
pub fn stand_in(device: &str) -> String {
    crate::devices::without_optix(device).filter(|cuda| !builds_kernels(cuda)).unwrap_or_else(|| "CPU".to_string())
}

/// `plan` with [`stand_in`] rendering in its place: the same cards through
/// CUDA, or the processor alone.
pub fn stand_in_plan(plan: &crate::devices::Plan) -> crate::devices::Plan {
    match stand_in(&plan.device) {
        cpu if cpu == "CPU" => crate::devices::Plan { notes: plan.notes.clone(), ..crate::devices::Plan::processor() },
        device => crate::devices::Plan { device, keys: plan.keys.clone(), kind: Some("CUDA".to_string()), notes: plan.notes.clone() },
    }
}

struct Builds {
    states: Mutex<HashMap<String, Readiness>>,
    /// When each build began.
    began: Mutex<HashMap<String, std::time::Instant>>,
    changed: Condvar,
}

fn builds() -> &'static Builds {
    static BUILDS: OnceLock<Builds> = OnceLock::new();
    BUILDS.get_or_init(|| Builds { states: Mutex::new(HashMap::new()), began: Mutex::new(HashMap::new()), changed: Condvar::new() })
}

/// Whether the installed library can build kernels ahead
/// (`fsc_prepare_kernels`).
pub fn can_prepare() -> bool {
    crate::ffi::api().is_ok_and(|api| api.fsc_prepare_kernels.is_some())
}

/// Where `device`'s kernels stand, their build started if it had not been:
/// [`Readiness::Ready`] at once for a device that builds none, or from a
/// library that cannot build them ahead.
pub fn readiness(device: &str) -> Readiness {
    if !builds_kernels(device) || !can_prepare() {
        return Readiness::Ready;
    }
    let shared = builds();
    let mut states = shared.states.lock().unwrap();
    if let Some(state) = states.get(device) {
        return state.clone();
    }
    states.insert(device.to_string(), Readiness::Building);
    shared.began.lock().unwrap().insert(device.to_string(), std::time::Instant::now());
    drop(states);
    let owned = device.to_string();
    let spawned = std::thread::Builder::new().name("tequila-cycles-kernels".to_string()).spawn(move || {
        let result = build(&owned);
        let state = match result {
            Ok(()) => Readiness::Ready,
            Err(why) => {
                eprintln!("Tequila: Cycles could not build the kernels for {owned} ahead ({why}); a render on it builds them itself");
                Readiness::Failed(why)
            }
        };
        let builds = builds();
        builds.states.lock().unwrap().insert(owned, state);
        builds.changed.notify_all();
    });
    if let Err(error) = spawned {
        let state = Readiness::Failed(error.to_string());
        shared.states.lock().unwrap().insert(device.to_string(), state.clone());
        return state;
    }
    Readiness::Building
}

/// Whether a view on `device` should render on [`stand_in`] for now: its
/// kernels are being built.
pub fn standing_in(device: &str) -> bool {
    readiness(device) == Readiness::Building
}

/// Wait for `device`'s kernels, their build started if it had not been,
/// until they are ready or failed, or `stop` says to give up (`None`).
pub fn wait(device: &str, stop: impl Fn() -> bool) -> Option<Readiness> {
    let builds = builds();
    loop {
        match readiness(device) {
            Readiness::Building => {}
            done => return Some(done),
        }
        if stop() {
            return None;
        }
        let states = builds.states.lock().unwrap();
        if states.get(device) == Some(&Readiness::Building) {
            let _ = builds.changed.wait_timeout(states, std::time::Duration::from_millis(200)).unwrap();
        }
    }
}

/// How long a card's kernels are given, from when their build began, before a
/// final render goes to the card through others: built once, they come out of
/// the driver's cache in about a second, or up to 3 s (an RTX 4070 Laptop
/// GPU). A build older than this is one from nothing, and no render waits.
const KEPT: std::time::Duration = std::time::Duration::from_secs(5);

/// What a final render on `plan` renders on: `plan` if its kernels are ready,
/// or are before long; otherwise the same cards through [`stand_in`]'s, for
/// all of the render. A person's first render after an update began only when
/// the kernels were built, a minute and a half later. CUDA makes the picture
/// OptiX does in the same time or up to a tenth more (four scenes), so
/// beginning again on OptiX partway would save nothing. Where only the
/// processor could stand in (a Mac), many times slower than its card, `plan`
/// is waited for. `None` when `stop` says to give up.
pub fn ready_or_stand_in(plan: crate::devices::Plan, stop: impl Fn() -> bool) -> Option<crate::devices::Plan> {
    let _ = readiness(&plan.device);
    let building_for = builds().began.lock().unwrap().get(&plan.device).map_or(std::time::Duration::ZERO, |began| began.elapsed());
    ready_or(plan, KEPT.saturating_sub(building_for), stop, |device, stop| wait(device, stop).is_some())
}

/// [`ready_or_stand_in`], waiting at most `kept` with `wait`, which says
/// whether the device came to be ready before it was told to stop.
fn ready_or(
    plan: crate::devices::Plan,
    kept: std::time::Duration,
    stop: impl Fn() -> bool,
    wait: impl Fn(&str, &dyn Fn() -> bool) -> bool,
) -> Option<crate::devices::Plan> {
    let stand_in = Some(stand_in_plan(&plan)).filter(|other| other.on_card());
    let asked = std::time::Instant::now();
    if wait(&plan.device, &|| stop() || (stand_in.is_some() && asked.elapsed() >= kept)) {
        return Some(plan);
    }
    stand_in.filter(|_| !stop())
}

fn build(device: &str) -> Result<(), String> {
    // For trying the stand-in where the kernels are long built: the build
    // takes this many seconds more.
    if let Some(seconds) = std::env::var("TEQUILA_CYCLES_KERNELS_SLOW").ok().and_then(|s| s.parse::<f64>().ok()) {
        std::thread::sleep(std::time::Duration::from_secs_f64(seconds.max(0.0)));
    }
    let api = crate::ffi::api()?;
    let prepare = api.fsc_prepare_kernels.ok_or("this Cycles cannot build kernels ahead")?;
    let kernels = crate::c(&crate::kernel_folder(api, None).to_string_lossy());
    let device = crate::c(device);
    let started = std::time::Instant::now();
    // SAFETY: two strings that outlive the call; the library copies what it
    // keeps.
    let ok = unsafe { prepare(device.as_ptr(), kernels.as_ptr()) };
    if ok == 0 {
        return Err(crate::ffi::last_error(api));
    }
    if std::env::var_os("TEQUILA_CYCLES_TRACE").is_some() {
        eprintln!("Tequila: Cycles' kernels for {} ready in {:.1} s", device.to_string_lossy(), started.elapsed().as_secs_f64());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optix_and_metal_build_their_kernels_here_and_the_rest_ship_built() {
        for built_here in ["OPTIX", "optix", "CUDA_NVIDIA GeForce RTX 2060_0000:01:00_OptiX", "METAL", "METAL_Apple M3 Max (GPU - 40 cores)", "CPU\nCUDA_NVIDIA GeForce RTX 3060_0000:01:00_OptiX"] {
            assert!(builds_kernels(built_here), "{built_here}");
        }
        for shipped in ["CPU", "CUDA", "HIP", "CUDA_NVIDIA GeForce GTX 1650_0000:02:00", "HIP_AMD Radeon RX 7900 XTX_0000:03:00", "CPU\nCUDA"] {
            assert!(!builds_kernels(shipped), "{shipped}");
        }
    }

    #[test]
    fn nvidia_cards_stand_in_through_cuda_and_a_mac_on_its_processor() {
        assert_eq!(stand_in("OPTIX"), "CUDA");
        assert_eq!(stand_in("CUDA_NVIDIA GeForce RTX 2060_0000:01:00_OptiX"), "CUDA_NVIDIA GeForce RTX 2060_0000:01:00");
        assert_eq!(
            stand_in("CUDA_NVIDIA GeForce RTX 3060_0000:01:00_OptiX\nCUDA_NVIDIA GeForce RTX 4090_0000:02:00_OptiX"),
            "CUDA_NVIDIA GeForce RTX 3060_0000:01:00\nCUDA_NVIDIA GeForce RTX 4090_0000:02:00"
        );
        assert_eq!(stand_in("METAL"), "CPU");
        assert_eq!(stand_in("METAL_Apple M3 Max (GPU - 40 cores)"), "CPU");
    }

    /// A final render goes to the card itself when its kernels are ready or
    /// soon are, and otherwise to the same card through CUDA rather than
    /// waiting for them; a Mac's waits, since only its processor could stand
    /// in. Here each look at the kernels takes a tenth of what a render waits.
    #[test]
    fn a_final_render_waits_a_moment_for_its_card_and_no_longer() {
        use std::cell::Cell;
        use std::time::Duration;
        let plan = |device: &str, kind: &str| crate::devices::Plan { device: device.into(), keys: vec!["card".into()], kind: Some(kind.into()), notes: vec!["a note".into()] };
        let kept = Duration::from_millis(100);
        // Ready at the look given, if ever; how many looks it took.
        let render = |plan: crate::devices::Plan, ready_at: usize, stop_at: usize| {
            let looks = Cell::new(0);
            let chosen = ready_or(plan, kept, || looks.get() >= stop_at, |_, stop| loop {
                if looks.get() >= ready_at {
                    return true;
                }
                if stop() {
                    return false;
                }
                looks.set(looks.get() + 1);
                std::thread::sleep(kept / 10);
            });
            (chosen, looks.get())
        };
        const NEVER: usize = usize::MAX;
        let (optix, metal) = (plan("OPTIX", "OPTIX"), plan("METAL", "METAL"));
        assert_eq!(render(optix.clone(), 0, NEVER).0.as_ref(), Some(&optix), "ready, and not used");
        assert_eq!(render(optix.clone(), 2, NEVER).0.as_ref(), Some(&optix), "ready in a moment, and not used");
        let (instead, looks) = render(optix.clone(), 1000, NEVER);
        assert_eq!(instead, Some(plan("CUDA", "CUDA")), "the same card through CUDA, its notes kept");
        assert!(looks <= 10, "waited {looks} looks, each a tenth of the wait");
        assert_eq!(ready_or(optix.clone(), Duration::ZERO, || false, |_, stop| !stop()), Some(plan("CUDA", "CUDA")), "a build from nothing is waited for again by each render");
        let (waited, looks) = render(metal.clone(), 30, NEVER);
        assert_eq!((waited.as_ref(), looks), (Some(&metal), 30), "a Mac's render left its card for the processor");
        assert_eq!(render(optix, NEVER, 1).0, None, "stopped, and rendered all the same");
        assert_eq!(render(metal, NEVER, 1).0, None, "stopped, and rendered all the same");
    }

    /// The library builds a card's kernels, those for rounded edges
    /// included, with no session. Skipped without a Cycles that can, or a
    /// card whose kernels are built here.
    #[test]
    fn a_cards_kernels_are_built_ahead() {
        if !can_prepare() {
            eprintln!("skipped: no Cycles here that builds kernels ahead");
            return;
        }
        let Some(kind) = crate::best_gpu().filter(|kind| builds_kernels(kind)) else {
            eprintln!("skipped: no graphics card here whose kernels are built here");
            return;
        };
        let started = std::time::Instant::now();
        assert_eq!(wait(kind, || false), Some(Readiness::Ready), "{kind}'s kernels");
        eprintln!("{kind}'s kernels ready in {:.1} s", started.elapsed().as_secs_f64());
        assert!(!standing_in(kind), "a view waits no more once they are");
    }

    #[test]
    fn a_device_that_builds_nothing_is_ready_at_once() {
        assert_eq!(readiness("CPU"), Readiness::Ready);
        assert_eq!(readiness("CUDA"), Readiness::Ready);
        assert!(!standing_in("CPU"));
        assert_eq!(wait("HIP", || true), Some(Readiness::Ready));
    }
}
