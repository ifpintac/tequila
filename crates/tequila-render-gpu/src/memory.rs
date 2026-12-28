//! The card's memory (`docs/07` R4.5): how much of it is free, and what a
//! scene takes of it, asked before any of the scene goes up. A scene that
//! would not fit is the processor's to draw, and the reason says so: a card
//! filled past what it has goes on in the computer's memory at a crawl, or
//! fails, and one filled to the brim took the whole laptop down with it
//! (2026-12-24).

use std::sync::atomic::{AtomicU64, Ordering};

use tequila_render_core::environment::Background;
use tequila_render_core::scene::SceneSnapshot;

use crate::device::GpuDevice;
use crate::textures::CardPictures;

/// What is left free of a card's memory past a scene that fits: for the
/// desktop, the denoiser, and what other programs come to ask.
pub const LEFT_FREE: u64 = 256 << 20;

/// The least the split's lanes are given (`GpuRenderer::lane_buffers`).
pub const FEWEST_LANES: u64 = 32 << 20;

/// The memory the structures being built at once may take beside
/// themselves: a big scene's are built in turns ([`crate::scene`]). A test
/// may set it.
#[doc(hidden)]
pub static BUILT_AT_ONCE: AtomicU64 = AtomicU64::new(128 << 20);

/// The card's own memory as its driver counts it for this process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    /// What the system would let the process have, other programs' share
    /// moved out of its way if need be.
    pub budget: u64,
    /// What the process has, through whatever library.
    pub used: u64,
}

/// A test's: how much of any card is free, in bytes, whatever is; none at
/// `u64::MAX`.
#[doc(hidden)]
pub static PRETENDED_FREE: AtomicU64 = AtomicU64::new(u64::MAX);

/// How much of `gpu`'s memory is free now, where its driver tells. The
/// lesser of what the system would let the process have and what nothing on
/// the computer is using, which the first leaves out: with 4.9 GB of the
/// laptop's 8 free, Windows' budget said 7. NVIDIA's driver tells the
/// second; on another's card the budget stands alone. A Mac's card has the
/// computer's memory, and is not asked.
///
/// `TEQUILA_CARD_FREE_MB` has a card say it has that much, to try what a
/// full one does without filling one.
pub fn free(gpu: &GpuDevice) -> Option<u64> {
    let pretended = PRETENDED_FREE.load(Ordering::Acquire);
    if pretended != u64::MAX {
        return Some(pretended);
    }
    if let Some(mb) = std::env::var("TEQUILA_CARD_FREE_MB").ok().and_then(|s| s.trim().parse::<u64>().ok()) {
        return Some(mb << 20);
    }
    let allowed = budget(gpu).map(|b| b.budget.saturating_sub(b.used));
    let unused = nvidia::free(&gpu.info.device_pci_bus_id);
    match (allowed, unused) {
        (Some(allowed), Some(unused)) => Some(allowed.min(unused)),
        (one, other) => one.or(other),
    }
}

/// `gpu`'s memory as Vulkan counts it for the process, where the driver has
/// `VK_EXT_memory_budget`.
#[cfg(not(target_vendor = "apple"))]
pub fn budget(gpu: &GpuDevice) -> Option<Budget> {
    use ash::vk;
    // SAFETY: the device is asked what it was opened with and its memory's
    // properties; nothing is made or destroyed.
    let device = unsafe { gpu.device.as_hal::<wgpu::hal::api::Vulkan>() }?;
    if !device.enabled_device_extensions().contains(&ash::ext::memory_budget::NAME) {
        return None;
    }
    let mut budget = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
    let mut properties = vk::PhysicalDeviceMemoryProperties2::default().push_next(&mut budget);
    unsafe { device.shared_instance().raw_instance().get_physical_device_memory_properties2(device.raw_physical_device(), &mut properties) };
    let heaps = properties.memory_properties;
    // The card's own: the largest of the heaps that are (a card shows a
    // small window of its memory to the processor as another).
    let (largest, _) = heaps.memory_heaps[..heaps.memory_heap_count as usize]
        .iter()
        .enumerate()
        .filter(|(_, heap)| heap.flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL))
        .max_by_key(|(_, heap)| heap.size)?;
    Some(Budget { budget: budget.heap_budget[largest], used: budget.heap_usage[largest] })
}

#[cfg(target_vendor = "apple")]
pub fn budget(_gpu: &GpuDevice) -> Option<Budget> {
    None
}

/// NVIDIA's count of a card's memory, every program's (`nvml`, which its
/// driver installs).
#[cfg(not(target_vendor = "apple"))]
mod nvidia {
    use std::ffi::{c_char, c_int, c_void, CString};
    use std::sync::OnceLock;

    /// `nvmlMemory_t`, in bytes.
    #[repr(C)]
    #[derive(Default)]
    struct Memory {
        total: u64,
        free: u64,
        used: u64,
    }

    struct Library {
        by_bus: unsafe extern "C" fn(*const c_char, *mut *mut c_void) -> c_int,
        memory: unsafe extern "C" fn(*mut c_void, *mut Memory) -> c_int,
        _library: libloading::Library,
    }

    fn library() -> Option<&'static Library> {
        static LIBRARY: OnceLock<Option<Library>> = OnceLock::new();
        LIBRARY
            .get_or_init(|| {
                // SAFETY: NVIDIA's own library from the system's folder, its
                // functions as nvml.h declares them.
                unsafe {
                    #[cfg(windows)]
                    let library: libloading::Library = {
                        const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x800;
                        libloading::os::windows::Library::load_with_flags("nvml.dll", LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?.into()
                    };
                    #[cfg(not(windows))]
                    let library = libloading::Library::new("libnvidia-ml.so.1").ok()?;
                    let init: unsafe extern "C" fn() -> c_int = *library.get(b"nvmlInit_v2\0").ok()?;
                    let by_bus = *library.get(b"nvmlDeviceGetHandleByPciBusId_v2\0").ok()?;
                    let memory = *library.get(b"nvmlDeviceGetMemoryInfo\0").ok()?;
                    (init() == 0).then_some(Library { by_bus, memory, _library: library })
                }
            })
            .as_ref()
    }

    /// The memory nothing uses of the card at `bus` ("0000:01:00.0"), if it
    /// is NVIDIA's.
    pub fn free(bus: &str) -> Option<u64> {
        if bus.is_empty() {
            return None;
        }
        let (library, bus) = (library()?, CString::new(bus).ok()?);
        let (mut card, mut memory) = (std::ptr::null_mut(), Memory::default());
        // SAFETY: a string that ends, and room for what each writes.
        unsafe { ((library.by_bus)(bus.as_ptr(), &mut card) == 0 && (library.memory)(card, &mut memory) == 0).then_some(memory.free) }
    }
}

#[cfg(target_vendor = "apple")]
mod nvidia {
    pub fn free(_bus: &str) -> Option<u64> {
        None
    }
}

/// The sizes of a mesh's structure on a card.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StructureSize {
    pub structure: u64,
    /// What building it takes beside it, while it is built.
    pub beside: u64,
}

/// The structures of meshes of so many vertices and indices each, and of a
/// scene of `instances`, as the card's driver sizes them; guessed where the
/// device is of neither backend.
pub fn structures(device: &wgpu::Device, meshes: &[(u32, u32)], instances: u32) -> (Vec<StructureSize>, StructureSize) {
    // A tree is made on the processor, with nothing beside it on the card.
    if crate::device::Rays::of(device) == crate::device::Rays::Tree {
        let of_meshes = meshes.iter().map(|&(_, indices)| StructureSize { structure: crate::tree::about(indices as usize / 3), beside: 0 }).collect();
        return (of_meshes, StructureSize { structure: crate::tree::room_for(instances as usize) as u64 * 16, beside: 0 });
    }
    // SAFETY: the device is only asked for sizes.
    #[cfg(not(target_vendor = "apple"))]
    if let Some(device) = unsafe { device.as_hal::<wgpu::hal::api::Vulkan>() } {
        return sized::<wgpu::hal::api::Vulkan>(&device, meshes, instances);
    }
    #[cfg(target_vendor = "apple")]
    if let Some(device) = unsafe { device.as_hal::<wgpu::hal::api::Metal>() } {
        return sized::<wgpu::hal::api::Metal>(&device, meshes, instances);
    }
    let guess = |n: u64, each: u64| StructureSize { structure: n * each, beside: n * each / 4 };
    (meshes.iter().map(|&(_, indices)| guess(indices as u64 / 3, 128)).collect(), guess(instances as u64, 256))
}

fn sized<A: wgpu::hal::Api>(device: &A::Device, meshes: &[(u32, u32)], instances: u32) -> (Vec<StructureSize>, StructureSize) {
    use wgpu::hal::{self, Device as _};
    let size = |entries: hal::AccelerationStructureEntries<'_, A::Buffer>| {
        let descriptor = hal::GetAccelerationStructureBuildSizesDescriptor { entries: &entries, flags: wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE };
        // SAFETY: sizes alone are asked for, which reads no buffer.
        let sizes = unsafe { device.get_acceleration_structure_build_sizes(&descriptor) };
        StructureSize { structure: sizes.acceleration_structure_size, beside: sizes.build_scratch_size }
    };
    let of_meshes = meshes
        .iter()
        .map(|&(vertices, indices)| {
            if indices == 0 {
                return StructureSize::default();
            }
            size(hal::AccelerationStructureEntries::Triangles(vec![hal::AccelerationStructureTriangles {
                vertex_buffer: None,
                vertex_format: wgpu::VertexFormat::Float32x3,
                first_vertex: 0,
                vertex_count: vertices,
                vertex_stride: 12,
                indices: Some(hal::AccelerationStructureTriangleIndices { format: wgpu::IndexFormat::Uint32, buffer: None, offset: 0, count: indices }),
                transform: None,
                flags: wgpu::AccelerationStructureGeometryFlags::OPAQUE,
            }]))
        })
        .collect();
    let of_scene = size(hal::AccelerationStructureEntries::Instances(hal::AccelerationStructureInstances { buffer: None, offset: 0, count: instances.max(1) }));
    (of_meshes, of_scene)
}

/// What a scene and a frame of it take of a card's memory, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Need {
    /// The meshes' vertices and triangles.
    pub shapes: u64,
    /// Their structures, and the scene's.
    pub structures: u64,
    pub sky: u64,
    pub pictures: u64,
    /// The frame's sums and lists, and lanes enough to go on with.
    pub frame: u64,
    /// Beside the structures while they are built, before any frame is.
    pub building: u64,
}

impl Need {
    /// The most of it there at once.
    pub fn most(&self) -> u64 {
        self.held() + self.frame.max(self.building)
    }

    /// What the scene holds whatever is drawn of it.
    pub fn held(&self) -> u64 {
        self.shapes + self.structures + self.sky + self.pictures
    }
}

/// What a `width` by `height` frame takes, the scene's own aside.
pub fn frame(width: usize, height: usize) -> u64 {
    crate::transport::frame_bytes(width, height) + FEWEST_LANES
}

/// What `scene` and a `width` by `height` frame of it take on `gpu`, as
/// `GpuScene::upload` and the others upload them.
pub fn need(gpu: &GpuDevice, scene: &SceneSnapshot, width: usize, height: usize) -> Need {
    let meshes: Vec<(u32, u32)> = scene.meshes.iter().map(|m| (m.positions.len() as u32, m.indices.len() as u32)).collect();
    let (of_meshes, of_scene) = structures(&gpu.device, &meshes, scene.instances.len() as u32);
    let beside: u64 = of_meshes.iter().map(|s| s.beside).sum();
    let largest = of_meshes.iter().map(|s| s.beside).max().unwrap_or(0);
    // Every image is a vec4 of floats a texel on the card.
    let texels = |image: &tequila_texture::image::Image| (image.width * image.height * 16) as u64;
    let environment = &scene.environment;
    let tables = environment.tables();
    let seen = texels(tables.camera_image) + tables.glass_image.map_or(0, texels);
    let plate = match &scene.background {
        Background::Backplate { image } => texels(image),
        _ => 0,
    };
    let pictures = CardPictures::measured(scene);
    Need {
        shapes: crate::scene::shape_bytes(scene),
        structures: of_meshes.iter().map(|s| s.structure).sum::<u64>() + of_scene.structure,
        sky: texels(environment.image()) + seen + plate + crate::environment::table_bytes(environment),
        pictures: pictures.texel_bytes() + pictures.header_bytes(),
        frame: frame(width, height),
        building: beside.min(BUILT_AT_ONCE.load(Ordering::Acquire).max(largest)).max(of_scene.beside),
    }
}

/// A scene there is no room for on a card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoRoom {
    /// The free memory it would take, [`LEFT_FREE`] with it.
    pub needs: u64,
    /// Why, for a person: how much it needs and how much is free.
    pub why: String,
}

/// Why `scene` and a `width` by `height` frame of it, with `passes` bytes of
/// passes beside it (`crate::passes::Asked::bytes`), do not go on `gpu`,
/// `there` bytes of whose memory are theirs to take - what is [`free`], and
/// what a scene they take the place of holds; none where they fit.
pub fn no_room(gpu: &GpuDevice, scene: &SceneSnapshot, width: usize, height: usize, passes: u64, there: u64) -> Option<NoRoom> {
    let mut need = need(gpu, scene, width, height);
    need.frame += passes;
    let needs = need.most() + LEFT_FREE;
    (needs > there).then(|| NoRoom { needs, why: said(needs, there) })
}

/// Why what takes `need` bytes does not go where `free` are.
pub fn said(need: u64, free: u64) -> String {
    let gb = |bytes: u64| format!("{:.1} GB", bytes as f64 / (1u64 << 30) as f64);
    format!("this scene needs about {} of the graphics card's memory, and {} is free", gb(need), gb(free))
}
