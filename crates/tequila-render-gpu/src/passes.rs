//! A render's passes and light groups on the card (`docs/07` R4, `docs/01`
//! §12): what a render asks for as `passes.wgsl` reads it, and the pixels'
//! sums brought back into the processor's [`AovBuffers`], where everything
//! that writes a file finds them.
//!
//! The kernel that keeps them is one of its own
//! ([`crate::shader::passes_source`]), so that a render without passes pays
//! nothing for them. Its picture is the other's, a glass pane's split aside:
//! with passes the processor does not split a path at the first glass
//! (`integrator.rs`), and neither does the card.

use tequila_core::math::Vec3;
use tequila_core::spectrum::Spectrum;
use tequila_render_core::aov::{AovSet, MAX_LIGHT_PATH_PASSES};
use tequila_render_core::framebuffer::{AovBuffers, Framebuffer, PixelPasses};
use tequila_render_core::lpe::{LpeTable, LAST_LAYER};
use tequila_render_core::scene::SceneSnapshot;

use crate::device::GpuDevice;

const DATA: u32 = 1;
const OCCLUSION: u32 = 2;
const MATTES: u32 = 4;
const LABELS: u32 = 8;

/// The parts and the materials a pixel's mattes tell apart: two more than a
/// file holds (`cryptomatte.rs`'s `RANKS`).
const SLOTS: usize = 8;

/// The header's words, before the table.
const HEADER: usize = 9;

/// The most states the expressions' table may take: the standard set and
/// every light group take 21.
const STATES: usize = 4096;

/// The most of the pixels' sums brought back at once.
const PIECE: u64 = 64 << 20;

/// What a render asks for besides its picture.
#[derive(Clone, Debug)]
pub struct Asked {
    light: usize,
    data: bool,
    occlusion: bool,
    /// The labels alone, where the scene has any.
    labels: bool,
    mattes: bool,
    /// The buffer's words up to the first pixel's.
    begins: Vec<u32>,
}

impl Asked {
    /// Whether the first hits' own are kept, the direct light among them.
    pub(crate) fn keeps_data(&self) -> bool {
        self.data
    }

    /// Whether the occlusion is.
    pub(crate) fn keeps_occlusion(&self) -> bool {
        self.occlusion
    }

    /// What `set` asks of `scene`, occlusion looked for within `radius`; or
    /// why the card cannot keep it.
    pub fn of(set: &AovSet, scene: &SceneSnapshot, radius: f32) -> Result<Asked, String> {
        let expressions = set.expressions();
        debug_assert!(expressions.len() <= MAX_LIGHT_PATH_PASSES);
        let table = LpeTable::new(&expressions, STATES).ok_or_else(|| "its light path passes are too many to tell apart on the card".to_string())?;
        let labels = set.data.labels && scene.programs.iter().flatten().any(|program| program.decals.iter().any(crate::program::prints));
        let mut asked = Asked { light: expressions.len(), data: set.data.any(), occlusion: set.data.ambient_occlusion, labels, mattes: set.cryptomatte, begins: Vec::new() };
        let after = HEADER;
        let ends = after + table.after.len();
        let lamps = ends + table.ends.len();
        let pixels = lamps + scene.lights.lights().len();
        let wanted = [(asked.data, DATA), (asked.occlusion, OCCLUSION), (asked.mattes, MATTES), (asked.labels, LABELS)].iter().filter(|(on, _)| *on).map(|(_, flag)| flag).sum::<u32>();
        asked.begins = vec![
            pixels as u32,
            asked.stride() as u32,
            asked.light as u32,
            wanted,
            radius.to_bits(),
            table.start,
            after as u32,
            ends as u32,
            lamps as u32,
        ];
        debug_assert_eq!(asked.begins.len(), HEADER);
        asked.begins.extend(&table.after);
        asked.begins.extend(&table.ends);
        asked.begins.extend(scene.lights.lights().iter().map(|light| light.layer.min(LAST_LAYER) as u32));
        Ok(asked)
    }

    /// A pixel's words.
    fn stride(&self) -> usize {
        self.light * 3 + if self.data { 12 } else { 0 } + if self.occlusion { 1 } else { 0 } + if self.labels { 4 } else { 0 } + if self.mattes { SLOTS * 4 } else { 0 }
    }

    /// What they take on the card for a `width` by `height` picture.
    pub fn bytes(&self, width: usize, height: usize) -> u64 {
        ((self.begins.len() + width * height * self.stride()) as u64 * 4).next_multiple_of(16)
    }

    /// Why `gpu` cannot keep them for a `width` by `height` picture: they are
    /// one buffer, and one more than the kernel without them binds.
    pub fn refused(&self, gpu: &GpuDevice, width: usize, height: usize) -> Option<String> {
        if !crate::transport::split_fits(gpu) {
            return Some("passes and light groups take a buffer more than it binds".to_string());
        }
        let (bytes, most) = (self.bytes(width, height), crate::differences::most_bound(&gpu.device.limits()));
        (bytes > most).then(|| format!("the passes of a {width} by {height} picture take {} MB on the card, more than the {} MB it binds", bytes.div_ceil(1 << 20), most / (1 << 20)))
    }

    /// Room for a `width` by `height` picture's, nothing added yet.
    pub(crate) fn room(&self, gpu: &GpuDevice, width: usize, height: usize) -> wgpu::Buffer {
        // wgpu hands every buffer out all noughts, which is a pixel no
        // sample has been added to.
        let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("passes"),
            size: self.bytes(width, height),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        gpu.queue.write_buffer(&buffer, 0, bytemuck::cast_slice(&self.begins));
        buffer
    }

    /// `buffer`'s pixels as no sample had been added to them.
    pub(crate) fn empty(&self, gpu: &GpuDevice, buffer: &wgpu::Buffer) {
        let mut encoder = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("passes") });
        encoder.clear_buffer(buffer, self.begins.len() as u64 * 4, None);
        gpu.queue.submit(Some(encoder.finish()));
    }

    /// The sums in `buffer`, of the pixels of `drawn`, brought back: into
    /// `into` in place of what it held, from (`x`, `y`) on, with the counts
    /// `drawn` has them over; and `drawn`'s own depths, which the picture's
    /// sums leave out.
    pub(crate) fn bring(&self, gpu: &GpuDevice, buffer: &wgpu::Buffer, drawn: &mut Framebuffer, into: &mut AovBuffers, (x, y): (usize, usize)) {
        let (width, stride) = (drawn.width, self.stride());
        if stride == 0 {
            return;
        }
        let row = (width * stride * 4) as u64;
        let rows = ((PIECE / row).max(1) as usize).min(drawn.height.max(1));
        let piece = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("passes read back"),
            size: row * rows as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        for first in (0..drawn.height).step_by(rows) {
            let count = rows.min(drawn.height - first);
            let bytes = row * count as u64;
            let mut encoder = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("passes read back") });
            encoder.copy_buffer_to_buffer(buffer, self.begins.len() as u64 * 4 + row * first as u64, &piece, 0, bytes);
            gpu.queue.submit(Some(encoder.finish()));
            piece.slice(..bytes).map_async(wgpu::MapMode::Read, |r| {
                if let Err(why) = r {
                    eprintln!("  the card's passes did not come back: {why}");
                }
            });
            gpu.wait();
            {
                let view = piece.slice(..bytes).get_mapped_range().expect("the passes are mapped");
                let words: &[u32] = bytemuck::cast_slice(&view[..]);
                for (at, words) in words.chunks_exact(stride).enumerate() {
                    let (px, py) = (at % width, first + at / width);
                    let pixel = drawn.pixel_mut(px, py);
                    let sums = self.read(words, pixel.samples);
                    if self.data {
                        pixel.depth_sum = f32::from_bits(words[self.light * 3]);
                    }
                    into.set(x + px, y + py, &sums);
                }
            }
            piece.unmap();
        }
    }

    /// One pixel's words.
    fn read(&self, words: &[u32], samples: u32) -> PixelPasses {
        let float = |at: usize| f32::from_bits(words[at]);
        let light = |at: usize| Spectrum { r: float(at), g: float(at + 1), b: float(at + 2) };
        let mut out = PixelPasses { samples, light: (0..self.light).map(|i| light(i * 3)).collect(), ..PixelPasses::default() };
        let mut at = self.light * 3;
        // Counted from one on the card, where nought is nothing met.
        let index = |word: u32| word.wrapping_sub(1);
        if self.data {
            out.position = Vec3 { x: float(at + 1), y: float(at + 2), z: float(at + 3) };
            (out.object, out.material) = (index(words[at + 4]), index(words[at + 5]));
            (out.unshadowed, out.visible) = (light(at + 6), light(at + 9));
            at += 12;
        }
        if self.occlusion {
            out.occlusion = float(at);
            at += 1;
        }
        if self.labels {
            (out.labels, out.labels_alpha) = (light(at), float(at + 3));
            at += 4;
        }
        if self.mattes {
            let slots = |at: usize| words[at..at + 2 * SLOTS].chunks_exact(2).filter(|slot| slot[0] != 0).map(|slot| (index(slot[0]), slot[1])).collect();
            (out.objects, out.materials) = (slots(at), slots(at + 2 * SLOTS));
        }
        out
    }
}
