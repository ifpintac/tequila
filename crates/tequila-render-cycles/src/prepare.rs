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
//! processor - and moves to the card once they are. A final render waits
//! for them rather than compiling them a second time ([`wait`]).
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
    changed: Condvar,
}

fn builds() -> &'static Builds {
    static BUILDS: OnceLock<Builds> = OnceLock::new();
    BUILDS.get_or_init(|| Builds { states: Mutex::new(HashMap::new()), changed: Condvar::new() })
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
