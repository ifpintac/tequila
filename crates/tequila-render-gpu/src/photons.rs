//! A pass's caustic photons on the card (`docs/01` §6.5, `docs/07` §2.6
//! item 37): the processor's (`tequila_render_core::integrator::caustics`),
//! photon for photon, traced there (`photons.wgsl`), put in order by the
//! cells they land in (`photon_grid.wgsl`) and read by the paths
//! (`photon_map.wgsl`).
//!
//! What they start from - the lamps and the sky, each aimed at a group of
//! the parts that focus light - is worked out here, by the processor's own
//! plan. All of it lies past the samples in `frame_samples`, a buffer the
//! kernel binds already.

use bytemuck::{Pod, Zeroable};
use tequila_render_core::integrator::caustics::{self, CausticPlan};
use tequila_render_core::scene::SceneSnapshot;

use crate::transport::FrameParams;

/// What a scene's photons start from, as the kernel reads it: the sources
/// (the lamp, or -1 for the sky; the target; the running share; its own),
/// the targets (the middle and the radius) and the open sky (a direction and
/// its weight).
pub(crate) struct PhotonPlan {
    plan: CausticPlan,
    words: Vec<[f32; 4]>,
    sources: u32,
    targets: u32,
    sky: u32,
}

impl PhotonPlan {
    /// `None` where nothing in `scene` focuses light, or nothing lights it.
    pub(crate) fn of(scene: &SceneSnapshot) -> Option<PhotonPlan> {
        let plan = caustics::plan_for(scene)?;
        let mut words: Vec<[f32; 4]> = plan
            .sources()
            .map(|source| [source.light.map_or(-1.0, |light| light as f32), source.target as f32, source.up_to, source.share])
            .collect();
        let sources = words.len();
        words.extend(plan.targets().map(|(centre, radius)| [centre.x, centre.y, centre.z, radius]));
        let targets = words.len() - sources;
        words.extend(caustics::open_sky_of(scene).into_iter().map(|(d, weight)| [d.x, d.y, d.z, weight]));
        let sky = words.len() - sources - targets;
        Some(PhotonPlan { plan, words, sources: sources as u32, targets: targets as u32, sky: sky as u32 })
    }
}

/// Where a frame's photons lie in `frame_samples`, in its vec4s.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Room {
    base: u32,
    raw: u32,
    sorted: u32,
    starts: u32,
    total: u32,
    buckets: u32,
    /// One past the last.
    end: u32,
}

/// The cells' buckets for `total` photons: `CausticMap::build`'s, were they
/// all to land.
fn buckets(total: u32) -> u32 {
    (total * 2).next_power_of_two().max(64)
}

impl Room {
    /// For a frame of `pixels`, its plan `words` long, past the `samples`
    /// bytes before it.
    fn new(samples: u64, words: usize, pixels: usize) -> Room {
        let total = caustics::photons_per_pass(pixels);
        let base = samples.div_ceil(16) as u32;
        let raw = base + words as u32;
        let sorted = raw + 3 * total;
        let starts = sorted + 3 * total;
        let buckets = buckets(total);
        Room { base, raw, sorted, starts, total, buckets, end: starts + buckets / 2 }
    }

    /// `frame_samples`' size with the photons in it.
    pub(crate) fn bytes(&self) -> u64 {
        self.end as u64 * 16
    }
}

/// About how many bytes of the card's memory a frame of `pixels` takes more
/// where it asks for photons: where they lie, and the counts they are put in
/// order by.
pub fn photon_bytes(pixels: usize) -> u64 {
    let room = Room::new(0, 1024, pixels);
    room.bytes() + counts_bytes(room.buckets)
}

fn counts_bytes(buckets: u32) -> u64 {
    (2 * buckets as u64 + 1) * 4
}

/// `photon_grid.wgsl`'s `PhotonGrid`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct PhotonGrid {
    raw: u32,
    sorted: u32,
    starts: u32,
    total: u32,
    buckets: u32,
    cell: f32,
    pad: [u32; 2],
}

/// The pipelines that put a pass's photons in order.
pub(crate) struct GridTools {
    layout: wgpu::BindGroupLayout,
    count: wgpu::ComputePipeline,
    place: wgpu::ComputePipeline,
    sort: wgpu::ComputePipeline,
}

impl GridTools {
    pub(crate) fn new(device: &wgpu::Device) -> GridTools {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("photon grid"),
            source: wgpu::ShaderSource::Wgsl(crate::shader::source("photon_grid").into()),
        });
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer { ty, has_dynamic_offset: false, min_binding_size: None },
            count: None,
        };
        let words = wgpu::BufferBindingType::Storage { read_only: false };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("photon grid"),
            entries: &[entry(0, wgpu::BufferBindingType::Uniform), entry(1, words), entry(2, words)],
        });
        let pipelines = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("photon grid"), bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        let pipeline = |entry| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(&pipelines),
                module: &module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        GridTools { count: pipeline("count_main"), place: pipeline("place_main"), sort: pipeline("sort_main"), layout }
    }
}

/// A pass's photons on the card: what traces them and where they lie.
pub(crate) struct Photons<'a> {
    plan: &'a PhotonPlan,
    tools: &'a GridTools,
    pub(crate) room: Room,
    counts: wgpu::Buffer,
    grid: wgpu::Buffer,
    group: wgpu::BindGroup,
}

impl<'a> Photons<'a> {
    /// The room a frame of `pixels` needs past its samples' `sample_bytes`.
    pub(crate) fn room(plan: &PhotonPlan, sample_bytes: u64, pixels: usize) -> Room {
        Room::new(sample_bytes, plan.words.len(), pixels)
    }

    /// For the photons to lie in `samples`, which has `room` for them.
    pub(crate) fn new(device: &wgpu::Device, queue: &wgpu::Queue, tools: &'a GridTools, plan: &'a PhotonPlan, room: Room, samples: &wgpu::Buffer) -> Photons<'a> {
        queue.write_buffer(samples, room.base as u64 * 16, bytemuck::cast_slice(&plan.words));
        let counts = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("photon counts"),
            size: counts_bytes(room.buckets),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let grid = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("photon grid"),
            size: std::mem::size_of::<PhotonGrid>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("photon grid"),
            layout: &tools.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: grid.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: samples.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: counts.as_entire_binding() },
            ],
        });
        Photons { plan, tools, room, counts, grid, group }
    }

    /// How many a pass traces.
    pub(crate) fn total(&self) -> u32 {
        self.room.total
    }

    /// Where the photons as they were traced begin in the samples, and how
    /// long they are, in bytes.
    pub(crate) fn raw(&self) -> (u64, u64) {
        (self.room.raw as u64 * 16, self.room.total as u64 * 48)
    }

    /// The radius the photons of pass `pass` are read within.
    fn radius(&self, pass: u32) -> f32 {
        self.plan.plan.radius(pass)
    }

    fn cell(&self, pass: u32) -> f32 {
        (self.radius(pass) * 2.0).max(1e-6)
    }

    /// `params` told of pass `pass`'s photons.
    pub(crate) fn tell(&self, params: &mut FrameParams, pass: u32) {
        params.photon_base = self.room.base;
        params.photon_raw = self.room.raw;
        params.photon_sorted = self.room.sorted;
        params.photon_starts = self.room.starts;
        params.photon_total = self.room.total;
        params.photon_buckets = self.room.buckets;
        params.photon_sources = self.plan.sources;
        params.photon_targets = self.plan.targets;
        params.photon_sky = self.plan.sky;
        params.photon_pass = pass;
        params.photon_radius = self.radius(pass);
        params.photon_cell = self.cell(pass);
        params.photon_far = self.plan.plan.far();
    }

    /// The traced photons of pass `pass` put in order, at the end of
    /// `encoder`.
    pub(crate) fn sort(&self, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, pass: u32) {
        let Room { raw, sorted, starts, total, buckets, .. } = self.room;
        let grid = PhotonGrid { raw, sorted, starts, total, buckets, cell: self.cell(pass), pad: [0; 2] };
        queue.write_buffer(&self.grid, 0, bytemuck::bytes_of(&grid));
        encoder.clear_buffer(&self.counts, 0, None);
        for (pipeline, items) in [(&self.tools.count, total), (&self.tools.place, buckets / 2), (&self.tools.sort, total)] {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("photon grid"), timestamp_writes: None });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &self.group, &[]);
            pass.dispatch_workgroups(items.div_ceil(256), 1, 1);
        }
    }
}

/// How many photons a group of `photons.wgsl`'s lanes traces.
pub(crate) const PHOTON_GROUP: u32 = 64;

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame's photons take no more than they are said to, at every size,
    /// and every index of them is a whole number a float holds exactly.
    #[test]
    fn a_frames_photons_fit_what_is_set_aside_for_them() {
        for pixels in [1, 448_000, 1_500_000, 8_294_400, 33_177_600] {
            let room = Room::new(16, 800, pixels);
            assert!(room.bytes() <= photon_bytes(pixels), "{pixels} pixels");
            assert!(room.total < 1 << 24 && room.buckets < 1 << 24);
            assert!(room.buckets >= 2 * room.total && room.buckets.is_power_of_two());
            assert!(room.total.div_ceil(PHOTON_GROUP) <= 65_535 && room.buckets.div_ceil(256) <= 65_535);
        }
    }

    /// Every photon that landed is once, and whole, in the stretch its
    /// cell's bucket is given. By compute alone, so GitHub's Macs run it,
    /// which have no ray queries and skip every picture with a caustic:
    /// Apple's compiler once lost every second bucket (`photon_grid.wgsl`'s
    /// `place_main`).
    #[test]
    fn every_photon_is_where_its_bucket_says() {
        use std::sync::Arc;
        use tequila_core::ids::{InstanceId, MaterialId, MeshId};
        use tequila_core::math::vec3;
        use tequila_core::spectrum::Spectrum;
        use tequila_materials::material_type::MaterialType;
        use tequila_render_core::environment::Environment;
        use tequila_render_core::scene::Instance;

        let Some(gpu) = crate::device::for_test(crate::device::Needs::Compute) else { return };
        let ball = Instance::new(InstanceId(0), MeshId(0), MaterialId(0));
        let scene = SceneSnapshot::new(vec![Arc::new(tequila_scene::demo::uv_sphere(0.6, 16, 8))], vec![ball], vec![MaterialType::GlassSolid.defaults()], Arc::new(Environment::uniform(Spectrum::splat(1.0))));
        let plan = PhotonPlan::of(&scene).expect("it throws light");
        let tools = GridTools::new(&gpu.device);
        let room = Photons::room(&plan, 16, 1);
        let buffer = |usage| gpu.device.create_buffer(&wgpu::BufferDescriptor { label: Some("photons"), size: room.bytes(), usage, mapped_at_creation: false });
        let samples = buffer(wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST);
        let back = buffer(wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST);
        let photons = Photons::new(&gpu.device, &gpu.queue, &tools, &plan, room, &samples);

        // In 40 cells a side, well inside them, so that no rounding moves
        // one to the next; each ninth nowhere; each carrying its own number.
        let cell = photons.cell(0);
        let mut state = 1u32;
        let mut draw = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 8) as f32 / (1u32 << 24) as f32
        };
        let (mut raw, mut landed_in) = (Vec::new(), Vec::new());
        for i in 0..room.total {
            let mut side = || (draw() * 40.0).floor() - 20.0;
            let c = vec3(side(), side(), side());
            let at = (c + vec3(0.1 + 0.8 * draw(), 0.1 + 0.8 * draw(), 0.1 + 0.8 * draw())) * cell;
            let landed = i % 9 != 0;
            let number = i as f32;
            raw.push([at.x, at.y, at.z, 0.25, number, 0.5, 0.75, 1.0, if landed { number } else { -1.0 }, 2.0, 3.0, 4.0f32]);
            let hash = (c.x as i32 as u32).wrapping_mul(73_856_093) ^ (c.y as i32 as u32).wrapping_mul(19_349_663) ^ (c.z as i32 as u32).wrapping_mul(83_492_791);
            landed_in.push(landed.then_some(hash & (room.buckets - 1)));
        }
        gpu.queue.write_buffer(&samples, photons.raw().0, bytemuck::cast_slice(&raw));
        let mut encoder = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("photons") });
        photons.sort(&gpu.queue, &mut encoder, 0);
        encoder.copy_buffer_to_buffer(&samples, 0, &back, 0, room.bytes());
        gpu.queue.submit(Some(encoder.finish()));
        back.slice(..).map_async(wgpu::MapMode::Read, |r| r.expect("the photons map"));
        gpu.wait();
        let view = back.slice(..).get_mapped_range().expect("the photons are mapped");
        let held: &[[f32; 4]] = bytemuck::cast_slice(&view[..]);

        let mut found = vec![0u32; room.total as usize];
        for bucket in 0..room.buckets {
            let pair = held[(room.starts + bucket / 2) as usize];
            let (first, count) = if bucket % 2 == 0 { (pair[0], pair[1]) } else { (pair[2], pair[3]) };
            for i in (room.sorted + first as u32..).take(count as usize) {
                let whole = [held[i as usize], held[(i + room.total) as usize], held[(i + 2 * room.total) as usize]];
                let number = whole[1][0] as usize;
                assert_eq!(landed_in[number], Some(bucket), "photon {number} is in bucket {bucket}");
                assert_eq!(bytemuck::cast_slice::<[f32; 4], f32>(&whole), &raw[number][..], "photon {number}");
                found[number] += 1;
            }
        }
        let (landed, lost) = (landed_in.iter().flatten().count(), landed_in.iter().zip(&found).filter(|(at, &times)| times != u32::from(at.is_some())).count());
        assert_eq!(lost, 0, "{lost} of {landed} photons are lost, or there twice, on {}", gpu.info.name);
    }
}
