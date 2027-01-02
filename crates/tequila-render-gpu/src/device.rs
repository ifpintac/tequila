//! Choosing a graphics card, and saying why one was refused (`docs/07` R2.1).

use std::fmt::Write as _;

/// What a device has to offer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Needs {
    /// Rendering: rays traced through a scene, by the card's ray queries or
    /// the kernel's own walk of a tree ([`Rays`]).
    RayQueries,
    /// Compute alone: the differential tests, which can run on a software
    /// Vulkan driver (Mesa's lavapipe in CI) that has no ray queries.
    Compute,
}

/// How a device traces a ray (`docs/07` D6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rays {
    /// The card's ray queries, through the driver's structures.
    Queries,
    /// The kernel's own walk of a tree made on the processor
    /// (`crate::tree`), on a card without them.
    Tree,
}

impl Rays {
    /// How `device` was made to.
    pub fn of(device: &wgpu::Device) -> Rays {
        if device.features().contains(wgpu::Features::EXPERIMENTAL_RAY_QUERY) {
            Rays::Queries
        } else {
            Rays::Tree
        }
    }
}

/// Whether every card is to walk a tree, ray queries or not
/// (`TEQUILA_CARD_RAYS=tree`): for trying what a card without them does, on
/// one that has them.
pub fn tree_asked_for() -> bool {
    static ASKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| std::env::var("TEQUILA_CARD_RAYS").is_ok_and(|v| v.trim().eq_ignore_ascii_case("tree")))
}

/// NVIDIA's number among the makers of cards.
pub const NVIDIA: u32 = 0x10DE;
/// Intel's.
pub const INTEL: u32 = 0x8086;

/// Whether the kernel is to work out sines, arcs and powers itself on
/// `device`'s card (`crate::shader::with_own_maths`), which may do so too
/// loosely for its picture to be the processor's - and to hold the path's
/// yes-or-no flags as numbers (`crate::shader::with_flags_as_numbers`),
/// which its compiler may lose, and count its turns
/// (`crate::shader::with_a_last_turn`), which it may never end. NVIDIA's and
/// Apple's hold the parity set's bar with their own; what Vulkan lets
/// another's be is far looser. `TEQUILA_CARD_MATHS=own` asks for it on any
/// card, to try, and `=card` for the card's.
pub fn loose_maths(device: &wgpu::Device) -> bool {
    static ASKED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let asked = *ASKED.get_or_init(|| match std::env::var("TEQUILA_CARD_MATHS").ok()?.trim() {
        "own" => Some(true),
        "card" => Some(false),
        _ => None,
    });
    let info = device.adapter_info();
    asked.unwrap_or(info.vendor != NVIDIA && info.backend != wgpu::Backend::Metal)
}

/// Whether the light the product sends onto the floor is traced by the
/// workgroup together on `device`'s card (`gather.wgsl`): on NVIDIA's, where
/// it takes near a third off a frame of frosted glass (`docs/07` §2.6 item
/// 33). Another maker's keeps the kernel without it until one has been
/// measured: `TEQUILA_CARD_GATHER=on` asks for it on any card, and `=off`
/// for none.
pub fn gathers(device: &wgpu::Device) -> bool {
    static ASKED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let asked = *ASKED.get_or_init(|| match std::env::var("TEQUILA_CARD_GATHER").ok()?.trim() {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    });
    asked.unwrap_or(device.adapter_info().vendor == NVIDIA)
}

/// A wgpu device and its queue, with what was chosen and why. A clone is the
/// same device, so an application can keep one across renders.
#[derive(Clone)]
pub struct GpuDevice {
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub info: wgpu::AdapterInfo,
    pub needs: Needs,
    pub rays: Rays,
    /// Set when the device is lost: the system reset the card (Windows does
    /// when one piece of work runs past two seconds), or its driver failed.
    /// Nothing it hands back after that can be trusted.
    lost: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// What the renderers on this device share: the layouts and tables they
    /// are built on, and the transport kernels built so far
    /// ([`crate::transport::CardKept`]).
    pub(crate) kept: std::sync::Arc<crate::transport::CardKept>,
}

/// The backends Tequila renders through (`docs/07` §3): no DX12, no GL.
pub const BACKENDS: wgpu::Backends = wgpu::Backends::VULKAN.union(wgpu::Backends::METAL);

impl GpuDevice {
    /// The best card that has what `needs` asks: a discrete one before an
    /// integrated one, either before a software one; for rendering, none
    /// slower than the processor ([`Adapter::slower`]). The error lists every
    /// adapter seen and why it was passed over.
    pub fn new(needs: Needs) -> Result<GpuDevice, String> {
        GpuDevice::on(needs, None)
    }

    /// The card a person chose (`tequila_render_core::devices`): the one
    /// named `wanted.0` - the `wanted.1`th of that name, from 0, where
    /// there are several - if it has what `needs` asks; with `None`, the
    /// best, as [`GpuDevice::new`] chooses. The error says why the card
    /// named cannot render, or lists every adapter seen and why it was
    /// passed over.
    pub fn on(needs: Needs, wanted: Option<(&str, usize)>) -> Result<GpuDevice, String> {
        GpuDevice::tracing(needs, wanted, None)
    }

    /// [`GpuDevice::on`], its rays traced as `rays` says, for tests; with
    /// `None`, by the card's own queries where it has them.
    pub fn tracing(needs: Needs, wanted: Option<(&str, usize)>, rays: Option<Rays>) -> Result<GpuDevice, String> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: BACKENDS,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapters = pollster::block_on(instance.enumerate_adapters(BACKENDS));
        let mut refused = String::new();
        let mut best: Option<(u32, wgpu::Adapter)> = None;
        let mut named = 0;
        for adapter in adapters {
            let info = adapter.get_info();
            if needs == Needs::RayQueries && wanted.is_none() && slower(&adapter) {
                let _ = writeln!(refused, "  {} ({:?}): {SLOWER}", info.name, info.backend);
                continue;
            }
            if let Some((name, ordinal)) = wanted {
                if !info.name.trim().eq_ignore_ascii_case(name.trim()) {
                    continue;
                }
                named += 1;
                if named - 1 != ordinal {
                    continue;
                }
            }
            if let Some(reason) = refusal(&adapter, needs, rays == Some(Rays::Tree) || tree_asked_for()) {
                let _ = writeln!(refused, "  {} ({:?}): {reason}", info.name, info.backend);
                continue;
            }
            let rank = rank(&adapter);
            if best.as_ref().is_none_or(|(r, _)| rank > *r) {
                best = Some((rank, adapter));
            }
        }
        let Some((_, adapter)) = best else {
            return Err(match wanted {
                Some((name, _)) if refused.is_empty() => format!("{name} is not a Vulkan or Metal graphics card here"),
                Some((name, _)) => format!("{name} cannot render here:\n{refused}"),
                None if refused.is_empty() => "no Vulkan or Metal graphics card was found".to_string(),
                None => format!("no graphics card can render here:\n{refused}"),
            });
        };
        let info = adapter.get_info();
        let supported = adapter.limits();
        let mut limits = wgpu::Limits::default();
        // The defaults are 256 and 128 MiB, less than a big scene's geometry.
        limits.max_buffer_size = supported.max_buffer_size;
        limits.max_storage_buffer_binding_size = supported.max_storage_buffer_binding_size;
        limits.max_storage_buffers_per_shader_stage = supported.max_storage_buffers_per_shader_stage;
        limits.max_compute_workgroups_per_dimension = supported.max_compute_workgroups_per_dimension;
        limits.max_buffers_and_acceleration_structures_per_shader_stage = supported.max_buffers_and_acceleration_structures_per_shader_stage;
        let mut features = wgpu::Features::empty();
        // Where the driver keeps a pipeline cache wgpu can hand back
        // (Vulkan), the kernels it builds are kept between runs
        // (crate::variants::KernelCache).
        if adapter.features().contains(wgpu::Features::PIPELINE_CACHE) {
            features |= wgpu::Features::PIPELINE_CACHE;
        }
        let mut experimental = wgpu::ExperimentalFeatures::disabled();
        let queries = adapter.features().contains(wgpu::Features::EXPERIMENTAL_RAY_QUERY);
        let rays = match rays {
            Some(rays) => rays,
            None if queries && !tree_asked_for() => Rays::Queries,
            None => Rays::Tree,
        };
        if needs == Needs::RayQueries && rays == Rays::Queries {
            features |= wgpu::Features::EXPERIMENTAL_RAY_QUERY;
            // The acceleration-structure limits default to zero.
            limits.max_blas_primitive_count = supported.max_blas_primitive_count;
            limits.max_blas_geometry_count = supported.max_blas_geometry_count;
            limits.max_tlas_instance_count = supported.max_tlas_instance_count;
            limits.max_acceleration_structures_per_shader_stage = supported.max_acceleration_structures_per_shader_stage;
            // SAFETY: ray queries are experimental in wgpu 30; docs/07 chose
            // them, and the differential tests are what stand behind them.
            experimental = unsafe { wgpu::ExperimentalFeatures::enabled() };
        }
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("tequila"),
            required_features: features,
            required_limits: limits,
            experimental_features: experimental,
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
        }))
        .map_err(|e| format!("{} refused a device: {e}", info.name))?;
        let lost = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = lost.clone();
        device.set_device_lost_callback(move |reason, message| {
            if reason != wgpu::DeviceLostReason::Destroyed {
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
                eprintln!("  the graphics card was lost ({reason:?}): {message}");
            }
        });
        Ok(GpuDevice { adapter, device, queue, info, needs, rays, lost, kept: Default::default() })
    }

    /// A line for logs: which card, through what, with which driver.
    pub fn describe(&self) -> String {
        format!("{} ({:?}, {} {})", self.info.name, self.info.backend, self.info.driver, self.info.driver_info)
    }

    /// Wait for everything submitted so far.
    pub fn wait(&self) {
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
    }

    /// Whether this is a software driver (Mesa's lavapipe in CI), not a card.
    pub fn is_software(&self) -> bool {
        self.info.device_type == wgpu::DeviceType::Cpu
    }

    /// Whether the device has been lost (see [`GpuDevice::lost`]'s field).
    pub fn is_lost(&self) -> bool {
        self.lost.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// A graphics card as wgpu sees it, for a list of devices: its name, the
/// backend it is reached through, and why it cannot render, if it cannot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Adapter {
    pub name: String,
    pub backend: String,
    pub refused: Option<String>,
    /// It would render slower than the computer's processor: used only where
    /// a person chose it by name.
    pub slower: bool,
}

/// Why a card is not chosen that could be.
pub const SLOWER: &str = "built into the processor and with no ray tracing of its own, it would be slower than the processor";

/// Whether `adapter` renders slower than the processor it is built into:
/// graphics of a processor's own that cannot trace rays in hardware. Intel's
/// UHD Graphics drew 5.7 samples of the Headphones a second at 960 x 540
/// where its processor, an i9-14900HX, drew 15; 5.1 of the perfume bottle to
/// 24; 11 of 2,000 parts to 32. Not Apple's, whose graphics are many times
/// as large.
fn slower(adapter: &wgpu::Adapter) -> bool {
    let info = adapter.get_info();
    info.device_type == wgpu::DeviceType::IntegratedGpu && info.backend != wgpu::Backend::Metal && !adapter.features().contains(wgpu::Features::EXPERIMENTAL_RAY_QUERY)
}

/// How soon a card is chosen: a discrete one before an integrated one, and
/// of either, one with ray queries before one without.
fn rank(adapter: &wgpu::Adapter) -> u32 {
    let kind = match adapter.get_info().device_type {
        wgpu::DeviceType::DiscreteGpu => 3,
        wgpu::DeviceType::IntegratedGpu => 2,
        wgpu::DeviceType::VirtualGpu | wgpu::DeviceType::Other => 1,
        wgpu::DeviceType::Cpu => 0,
    };
    2 * kind + adapter.features().contains(wgpu::Features::EXPERIMENTAL_RAY_QUERY) as u32
}

/// Every card wgpu finds through Tequila's backends, the one it would choose
/// first, software ones left out: nobody chooses those to render on.
pub fn adapters(needs: Needs) -> Vec<Adapter> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: BACKENDS,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let mut adapters = pollster::block_on(instance.enumerate_adapters(BACKENDS));
    adapters.sort_by_key(|adapter| std::cmp::Reverse(rank(adapter)));
    adapters
        .into_iter()
        .filter(|adapter| adapter.get_info().device_type != wgpu::DeviceType::Cpu)
        .map(|adapter| {
            let info = adapter.get_info();
            let backend = match info.backend {
                wgpu::Backend::Vulkan => "Vulkan".to_string(),
                wgpu::Backend::Metal => "Metal".to_string(),
                other => format!("{other:?}"),
            };
            Adapter { name: info.name.trim().to_string(), backend, refused: refusal(&adapter, needs, tree_asked_for()), slower: slower(&adapter) }
        })
        .collect()
}

/// The buffers the transport's kernel binds, one of them the frame's uniform
/// (`the_kernels_buffers_are_counted`). Split it binds one more, and is not
/// split where a card has no room for it.
const KERNEL_BUFFERS: u32 = 28;

/// Why a Mac's graphics without ray queries are not rendered on.
pub const NO_WALK_ON_A_MAC: &str = "on a Mac, Tequila's renderer needs graphics that can trace rays, and macOS 15 or later";

/// Whether a card of `backend`, with ray queries or without, is one the
/// kernel's own walk of a tree ([`Rays::Tree`]) is not offered on: a Mac's
/// without them. Apple's compiler gave up on most of the kernels that walk,
/// after some four seconds and with no reason given, on the one such card
/// they were tried on, the virtual one of GitHub's Macs; the 33 scenes of
/// the parity set it did build were the processor's (`docs/07` §2.6 item
/// 22). `asked` is for trying it all the same: `TEQUILA_CARD_RAYS=tree`, or
/// a test that names its [`Rays`].
fn walk_not_offered(backend: wgpu::Backend, queries: bool, asked: bool) -> bool {
    backend == wgpu::Backend::Metal && !queries && !asked
}

/// Why `adapter` cannot do what `needs` asks, if it cannot; `walk` where the
/// walk of a tree was asked for by name.
fn refusal(adapter: &wgpu::Adapter, needs: Needs, walk: bool) -> Option<String> {
    let downlevel = adapter.get_downlevel_capabilities();
    if !downlevel.flags.contains(wgpu::DownlevelFlags::COMPUTE_SHADERS) {
        return Some("no compute shaders".to_string());
    }
    // A software driver (Mesa's lavapipe, which has ray queries since Mesa
    // 24) renders a picture in minutes, far slower than Tequila on the
    // processor: it is never the card a render runs on. The differential
    // tests, compute alone, still run on it in CI.
    if needs == Needs::RayQueries && adapter.get_info().device_type == wgpu::DeviceType::Cpu {
        return Some("a software driver, not a graphics card".to_string());
    }
    if needs == Needs::RayQueries && walk_not_offered(adapter.get_info().backend, adapter.features().contains(wgpu::Features::EXPERIMENTAL_RAY_QUERY), walk) {
        return Some(NO_WALK_ON_A_MAC.to_string());
    }
    // The kernel binds more buffers than the least a driver must offer.
    let limits = adapter.limits();
    let (binds, offers) = (KERNEL_BUFFERS, (limits.max_storage_buffers_per_shader_stage + 1).min(limits.max_buffers_and_acceleration_structures_per_shader_stage));
    if needs == Needs::RayQueries && offers < binds {
        return Some(format!("its driver lets a program read {offers} buffers, and the renderer reads {binds}"));
    }
    None
}

/// Whether a test that needs a card skips when none is found or fails:
/// `TEQUILA_REQUIRE_GPU_TESTS=1` (set in CI, where Mesa's software Vulkan is
/// installed) makes a missing compute adapter a failure, not a skip
/// (`docs/07` R2.4). A software driver is never chosen for ray queries
/// (see `refusal`), so a test that needs them fails for want of them only
/// under `TEQUILA_REQUIRE_RAY_QUERIES=1`, for a machine with a card.
/// `TEQUILA_TEST_CARD` names the card to test, on a machine with several.
pub fn for_test(needs: Needs) -> Option<GpuDevice> {
    let required = match needs {
        Needs::Compute => "TEQUILA_REQUIRE_GPU_TESTS",
        Needs::RayQueries => "TEQUILA_REQUIRE_RAY_QUERIES",
    };
    let named = std::env::var("TEQUILA_TEST_CARD").ok();
    match GpuDevice::on(needs, named.as_deref().map(|name| (name, 0))) {
        Ok(device) => Some(device),
        Err(e) if std::env::var(required).is_ok_and(|v| v == "1") => {
            panic!("{required} is set and {e}")
        }
        Err(e) => {
            eprintln!("skipped: {e}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kernels_buffers_are_counted() {
        assert_eq!(crate::shader::bound_buffers(&crate::shader::source("transport")), KERNEL_BUFFERS as usize);
    }

    /// The walk of a tree is for the cards of Windows and Linux without ray
    /// queries; a Mac's without them are left to the processor, unless it is
    /// asked for by name.
    #[test]
    fn a_mac_without_ray_queries_is_left_to_the_processor() {
        use wgpu::Backend::{Metal, Vulkan};
        assert!(walk_not_offered(Metal, false, false));
        assert!(!walk_not_offered(Metal, false, true) && !walk_not_offered(Metal, true, false));
        assert!(!walk_not_offered(Vulkan, false, false) && !walk_not_offered(Vulkan, true, false));
        for card in adapters(Needs::RayQueries).iter().filter(|a| a.refused.as_deref() == Some(NO_WALK_ON_A_MAC)) {
            assert_eq!(card.backend, "Metal");
            let why = GpuDevice::on(Needs::RayQueries, Some((&card.name, 0))).err().expect("refused by name too");
            assert!(why.contains(NO_WALK_ON_A_MAC), "{why}");
        }
    }

    /// Graphics slower than their processor are listed last, never opened
    /// unasked, and opened when named. Says nothing on a machine without.
    #[test]
    fn a_card_slower_than_the_processor_is_opened_by_name_alone() {
        let adapters = adapters(Needs::RayQueries);
        let slow: Vec<&Adapter> = adapters.iter().filter(|a| a.slower && a.refused.is_none()).collect();
        assert!(adapters.iter().skip_while(|a| !a.slower).all(|a| a.slower), "{adapters:?}");
        for card in slow {
            let gpu = GpuDevice::on(Needs::RayQueries, Some((&card.name, 0))).unwrap_or_else(|why| panic!("{why}"));
            assert_eq!(gpu.rays, Rays::Tree);
            match GpuDevice::new(Needs::RayQueries) {
                Ok(best) => assert_ne!(best.info.name.trim(), card.name),
                Err(why) => assert!(why.contains(SLOWER), "{why}"),
            }
        }
    }

    /// A card a person chose that is not here is said by its name, never
    /// swapped for another without a word; software adapters are not
    /// offered to choose.
    #[test]
    fn a_card_that_is_not_here_is_said_by_name() {
        let error = GpuDevice::on(Needs::Compute, Some(("No Such Graphics Card 9000", 0))).err().expect("no such card");
        assert!(error.starts_with("No Such Graphics Card 9000 "), "{error}");
        assert!(adapters(Needs::Compute).iter().all(|a| !a.name.is_empty()));
    }
}
