//! The transport on the card (`docs/07` R2.5, R3): camera rays, triangles,
//! the scene's OpenPBR materials, the environment sampled by its own tables
//! with next-event estimation and MIS, the analytic lamps - their light
//! samples, the lamps a sharp enough bounce meets and the stand-ins the
//! camera sees - glass - the media a path is in, absorption, shadow rays
//! through clear glass, the glass a light sample passed and the glass a
//! seeing bounce sees, the split at the first plain glass the camera sees -
//! Russian roulette and the bounce limit, and the shadow catcher's floor -
//! its shadow, its reflection, the backdrop behind it - as the processor's
//! integrator has them (`transport.wgsl`). What of a floor, of the lamps or
//! of glass and the other materials the card renders otherwise, it says
//! ([`floor_limits`], [`crate::lights::lamp_limits`], [`glass_limits`]).
//!
//! The card hands each sample back, radiance and the background its camera
//! ray saw, and the processor's [`Framebuffer`] accumulates them in sample
//! order, firefly rejection and all (`docs/07` D8), so the two renderers'
//! pictures differ only where their paths do.

use bytemuck::{Pod, Zeroable};
use tequila_core::spectrum::Spectrum;
use tequila_render_core::camera::{Camera, Projection};
use tequila_render_core::environment::Background;
use tequila_render_core::framebuffer::{AovBuffers, Framebuffer};
use tequila_render_core::integrator::PathResult;
use tequila_render_core::scene::SceneSnapshot;
use tequila_render_core::settings::{IntegratorConfig, ShadowGlass};

use crate::device::GpuDevice;
use crate::environment::GpuEnvironment;
use crate::lights::{GpuLights, LampScene, LightRecords};
use crate::passes::Asked;
use crate::photons::{GridTools, PhotonPlan, Photons, PHOTON_GROUP};
use crate::scene::{GpuMesh, GpuScene, Placed, Shapes, Unbuilt};
use crate::tables::Tables;
use crate::textures::{CardPictures, MadeOf, Pictures};
use crate::variants::{KernelCache, KernelFeatures, SceneRecords, TRACING_PHOTONS, WITH_PASSES, WITH_PHOTONS, WITH_PHOTONS_AND_PASSES};

/// Every material's program lowered for the card (`crate::program::lower`),
/// by material: `Ok(None)` for a material that is its constants, `Err` with
/// the reason for one the card cannot run. Its pictures as the scene's
/// (`CardPictures::of`), on a card that binds them all.
pub fn lower_programs(scene: &SceneSnapshot) -> Vec<Result<Option<crate::program::CardProgram>, crate::program::Refusal>> {
    let pictures = CardPictures::measured(scene);
    lower_programs_with(scene, Pictures::On(&pictures))
}

/// [`lower_programs`] with the scene's pictures as `pictures`.
pub fn lower_programs_with(scene: &SceneSnapshot, pictures: Pictures) -> Vec<Result<Option<crate::program::CardProgram>, crate::program::Refusal>> {
    (0..scene.materials.len())
        .map(|i| match scene.program(tequila_core::ids::MaterialId(i as u32)) {
            Some(program) => crate::program::lower_with(program, pictures),
            None => Ok(None),
        })
        .collect()
}

/// Whether `pictures` fit the buffers `device` binds: `Pictures::On`, or
/// how far over they are.
pub fn pictures_on<'a>(pictures: &'a CardPictures, limits: &wgpu::Limits) -> Pictures<'a> {
    let limit = limits.max_storage_buffer_binding_size.min(limits.max_buffer_size);
    let bytes = pictures.texel_bytes().max(pictures.header_bytes());
    if bytes > limit {
        Pictures::TooLarge { bytes, limit }
    } else {
        Pictures::On(pictures)
    }
}

/// What a dispatch of `transport.wgsl` is told; `frame.wgsl` is its twin.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct FrameParams {
    pub camera_to_world: [[f32; 4]; 3],
    pub half_height: f32,
    pub half_width: f32,
    pub width: u32,
    pub height: u32,
    pub sample_base: u32,
    pub samples: u32,
    pub scene_seed: u32,
    pub max_bounces: u32,
    pub rr_start: u32,
    pub clamp_direct: f32,
    pub clamp_indirect: f32,
    pub shadow_far: f32,
    pub env_rotation: [[f32; 4]; 3],
    pub env_inverse_rotation: [[f32; 4]; 3],
    pub env_width: u32,
    pub env_height: u32,
    pub env_tiles_x: u32,
    pub env_tiles_y: u32,
    pub env_intensity: f32,
    pub env_weighted_sum: f32,
    pub env_infinite: u32,
    /// Bit 0: add the samples up on the card; bit 1: firefly rejection.
    pub mode: u32,
    pub off_luminance: u32,
    pub off_cdf: u32,
    pub off_power: u32,
    pub off_rows: u32,
    pub off_choice: u32,
    pub off_tile_column: u32,
    pub off_tile_row: u32,
    pub off_row_start: u32,
    pub regularization_start: u32,
    pub regularization_roughness: f32,
    pub off_marginal: u32,
    pub off_upward: u32,
    pub env_upward_sum: f32,
    /// `IntegratorConfig::shadows`, 1 for on.
    pub shadows: u32,
    /// `IntegratorConfig::ground_illumination`, 1 for on.
    pub ground_illumination: u32,
    /// How many lamps the scene has.
    pub light_count: u32,
    /// 1 where the light hierarchy chooses among them, 0 for the alias table.
    pub light_hierarchy: u32,
    /// [`crate::lights::lamp_flags`].
    pub lamp_flags: u32,
    /// `IntegratorConfig::pixel_spread`: the radians a pixel spans, which a
    /// hit's footprint is its distance times (a material's program, its bump).
    pub pixel_spread: f32,
    /// `IntegratorConfig::max_transmission_bounces`.
    pub max_transmission_bounces: u32,
    /// `IntegratorConfig::shadow_glass`: [`GLASS_SOLID`], [`GLASS_CLEAR`] or
    /// [`GLASS_UNBENT`].
    pub shadow_glass: u32,
    /// [`SCENE_TRANSMITS`], [`SCENE_PANES`], [`SCENE_CUTOUTS`],
    /// [`SCENE_EMITTERS`], [`SCENE_LIGHT_MATERIALS`],
    /// [`SCENE_CUT_PROGRAMS`], [`SCENE_BEVEL`], [`SCENE_BACKGROUND_COLOUR`]
    /// and [`SCENE_BACKPLATE`].
    pub glass_flags: u32,
    /// The rows a dispatch draws: `row_base` and every `row_stride`-th row
    /// after it (`render_pass`); 0 and 1 for the whole frame.
    pub row_base: u32,
    pub row_stride: u32,
    /// `Background::Color`'s colour, under [`SCENE_BACKGROUND_COLOUR`].
    pub background: [f32; 3],
    /// A backplate's picture under [`SCENE_BACKPLATE`]: where it starts in
    /// the camera's image buffer, and its size (`crate::environment`).
    pub plate_offset: u32,
    pub plate_width: u32,
    pub plate_height: u32,
    /// [`CAMERA_THIN_LENS`], [`CAMERA_BLADED`], [`CAMERA_SHIFT`],
    /// [`CAMERA_ORTHOGRAPHIC`], [`CAMERA_EQUIRECTANGULAR`],
    /// [`CAMERA_FILTER_BOX`] and [`CAMERA_FILTER_TABLE`].
    pub camera_flags: u32,
    /// The thin lens (`Camera::generate_ray`): the opening's radius in
    /// scene units (`Camera::aperture_radius`), the focus distance, and a
    /// bladed opening's blades (3 or more) and turn.
    pub lens_radius: f32,
    pub focus_distance: f32,
    pub aperture_blades: u32,
    pub aperture_rotation: f32,
    /// A shifted lens's film offset, in fractions of the sensor
    /// (`Projection::Shift`), under [`CAMERA_SHIFT`].
    pub shift_x: f32,
    pub shift_y: f32,
    /// The pixel filter (`FilterSampler::place`): a box's width in pixels
    /// under [`CAMERA_FILTER_BOX`]; under [`CAMERA_FILTER_TABLE`] the
    /// inverse of its distribution over one half, `filter_table`'s 1024
    /// values four to a vector and `filter_last` the 1025th.
    pub filter_width: f32,
    pub filter_last: f32,
    /// The cutaway volumes (`crate::cutaways`): where their block starts in
    /// the lamps' links buffer - their count, then their records - nought
    /// for none.
    pub cutters: u32,
    /// A dome of a size under [`SCENE_FINITE_DOME`] (`Dome`): its radius in
    /// scene units, its centre's height above the floor, and 1 where its
    /// lower cap is the ground plane.
    pub dome_radius: f32,
    pub dome_height: f32,
    pub dome_flatten: u32,
    /// Where the spectral tables start in the pictures' texels
    /// (`spectral.wgsl`), under [`MODE_SPECTRAL`].
    pub spectral_base: u32,
    /// Under [`MODE_LISTED`], the pixels a dispatch draws: `list_count` of
    /// the list of pixels still sampling, from its `list_base`-th.
    pub list_base: u32,
    pub list_count: u32,
    /// The frame as a window of a larger one ([`Window`]): where its first
    /// pixel is in the whole, and the whole's size.
    pub window_x: u32,
    pub window_y: u32,
    pub film_width: u32,
    pub film_height: u32,
    /// Where what clear glass shows past it starts in the camera's image
    /// buffer (`EnvLayout::glass_offset`).
    pub glass_offset: u32,
    /// The floor's height (`SceneSnapshot::ground_height`), or
    /// [`NO_GROUND`].
    pub ground_height: f32,
    /// A pass's caustic photons (`crate::photons`), none at a
    /// `photon_total` of nought: where they lie past the samples, how many
    /// there are and of what, which pass's, which of them a dispatch
    /// traces, and how near a reading takes them.
    pub photon_base: u32,
    pub photon_raw: u32,
    pub photon_sorted: u32,
    pub photon_starts: u32,
    pub photon_total: u32,
    pub photon_buckets: u32,
    pub photon_sources: u32,
    pub photon_targets: u32,
    pub photon_sky: u32,
    pub photon_pass: u32,
    pub photon_from: u32,
    pub photon_to: u32,
    pub photon_radius: f32,
    pub photon_cell: f32,
    pub photon_far: f32,
    pub photon_pad: u32,
    pub filter_table: [[f32; 4]; 256],
}

impl Default for FrameParams {
    fn default() -> Self {
        Zeroable::zeroed()
    }
}

/// [`FrameParams::shadow_glass`]: no glass lets a shadow ray by.
pub const GLASS_SOLID: u32 = 0;
/// All clear glass does.
pub const GLASS_CLEAR: u32 = 1;
/// Only clear glass that does not bend light does.
pub const GLASS_UNBENT: u32 = 2;
/// [`FrameParams::glass_flags`]: some material transmits
/// (`SceneSnapshot::has_transmissive`).
pub const SCENE_TRANSMITS: u32 = 1;
/// Some material is clear glass a shadow ray passes (`SceneSnapshot::has_panes`).
pub const SCENE_PANES: u32 = 2;
/// Some material is cut out (`SceneSnapshot::has_cutouts`): a path crosses
/// its holes, and shadow rays walk through them.
pub const SCENE_CUTOUTS: u32 = 4;
/// The glowing triangles are lights a light sample chooses among
/// (`SceneSnapshot::emitters` is not empty and
/// `IntegratorConfig::light_source_materials` is on).
pub const SCENE_EMITTERS: u32 = 8;
/// `IntegratorConfig::light_source_materials`: a glow a diffuse bounce meets
/// lights what the bounce left.
pub const SCENE_LIGHT_MATERIALS: u32 = 16;
/// A program on the card drives some material's opacity by more than a walk
/// works out itself (`crate::program::GpuProgram::asks_to_cut`): a walk
/// crossing it asks the program.
pub const SCENE_CUT_PROGRAMS: u32 = 32;
/// Some material rounds its edges (`edge_radius`, Cycles' Bevel): the
/// surface a path meets first has its normal rounded by probes
/// (`transport.wgsl`'s `bevel_normal`, `bevel.rs`).
pub const SCENE_BEVEL: u32 = 64;
/// The camera, and the mirrors and glass it sees through, see a colour past
/// the parts rather than the environment (`Background::Color`,
/// `integrator.rs`'s `past_the_scene`).
pub const SCENE_BACKGROUND_COLOUR: u32 = 128;
/// They see a backplate's picture, at the film point the path set out from
/// (`Background::Backplate`), or where glass bends the view to
/// (`PictureView`).
pub const SCENE_BACKPLATE: u32 = 256;
/// [`FrameParams::ground_height`] where there is no floor.
pub const NO_GROUND: f32 = -1e30;
/// The environment is a dome of a size (`Dome::radius`): the sky is looked
/// up, sampled and weighed from where a path is, and a shadow ray towards
/// it stops at it.
pub const SCENE_FINITE_DOME: u32 = 512;
/// Some floor shows the light the product sends onto it
/// (`ShadowCatcher::product_light`, with its shadows on).
pub const SCENE_PRODUCT_LIGHT: u32 = 1024;

/// [`FrameParams::camera_flags`]: the camera is a thin lens with an opening
/// (`Camera::aperture_radius` over nought): each ray starts on the opening,
/// drawn on the lens dimensions, and passes through its pinhole ray's point
/// on the focus plane.
pub const CAMERA_THIN_LENS: u32 = 1;
/// The opening has blades (`Aperture::Bladed`) rather than being round.
pub const CAMERA_BLADED: u32 = 2;
/// The film is offset (`Projection::Shift`): verticals kept parallel.
pub const CAMERA_SHIFT: u32 = 4;
/// Parallel rays from the film plane (`Projection::Orthographic`): the
/// frame's half-height and half-width are in scene units.
pub const CAMERA_ORTHOGRAPHIC: u32 = 8;
/// Every direction, the film's width round the horizon and its height
/// from the zenith down (`Projection::Equirectangular`).
pub const CAMERA_EQUIRECTANGULAR: u32 = 16;
/// The pixel filter is a box other than one pixel wide: a sample's jitter
/// is spread about the pixel's centre by its width.
pub const CAMERA_FILTER_BOX: u32 = 32;
/// The pixel filter is a Gaussian or a Blackman-Harris: a sample is placed
/// by the inverse of its distribution, read from a table.
pub const CAMERA_FILTER_TABLE: u32 = 64;

/// A pixel's sums on the card (`frame.wgsl`'s `PixelSums`): what of
/// [`Framebuffer`]'s `Pixel` this transport fills.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct PixelSums {
    /// Radiance, and in `[3]` the energy firefly rejection took off.
    pub sum: [f32; 4],
    /// Background, and in `[3]` the coverage.
    pub background: [f32; 4],
    /// Squared luminance: the sum and Kahan's compensation, which the sum is
    /// over by.
    pub squares_high: f32,
    pub squares_low: f32,
    pub samples: u32,
    /// The part the first sample's camera ray met (`Pixel::first_instance`).
    pub first_instance: u32,
    /// The denoiser's guides, summed (`Pixel`'s `albedo_sum` and
    /// `normal_sum`); `[3]` unused.
    pub albedo: [f32; 4],
    pub normal: [f32; 4],
}

/// The vec4s a sample written out for the processor to add up takes
/// (`frame.wgsl`'s `SAMPLE_VECTORS`): its light and coverage, its background
/// and its hue or wavelength, its albedo and the part met, its normal.
const SAMPLE_VECTORS: usize = 4;

/// The pixels' sums kept on the card from one pass to the next (`docs/07`
/// R4.6), for a view that adds samples many times a second: a pass then
/// brings each pixel's sums to the card only where they are not there
/// already, and back only when asked ([`GpuRenderer::render_pass_kept`]).
/// At 1920 x 1080 each way is 166 MB, and taking both on every pass held the
/// Rendered view to a sample or two a second.
#[derive(Default)]
pub struct KeptPixels {
    held: Option<Held>,
    window: Option<Window>,
    /// The passes and light groups kept beside them, where the render asks
    /// for any (`crate::passes`).
    passes: Option<Asked>,
}

/// Where a framebuffer sits in a larger frame, whose pixels it holds from
/// (`x`, `y`) on: a render's region, drawn alone, each pixel's samples those
/// it has in the whole frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub x: usize,
    pub y: usize,
    /// The whole frame's size.
    pub width: usize,
    pub height: usize,
}

struct Held {
    pixels: wgpu::Buffer,
    readback: wgpu::Buffer,
    passes: Option<wgpu::Buffer>,
    width: usize,
    height: usize,
    /// The samples each pixel holds on the card: the most any holds.
    samples: u32,
    /// How many of its pixels have settled, as last judged.
    settled: usize,
    /// Whether the framebuffer was changed since, elsewhere: the next pass
    /// starts from it again.
    stale: bool,
}

impl KeptPixels {
    pub fn new() -> KeptPixels {
        KeptPixels::default()
    }

    /// The sums of a framebuffer that is `window` of a larger frame.
    pub fn of(window: Window) -> KeptPixels {
        KeptPixels { window: Some(window), ..KeptPixels::default() }
    }

    /// With a render's passes and light groups kept as well, from its first
    /// sample on: what the card brings back of them is
    /// [`GpuRenderer::bring_passes`]'s.
    pub fn with_passes(self, asked: Asked) -> KeptPixels {
        KeptPixels { passes: Some(asked), ..self }
    }

    /// The framebuffer was changed other than by the card - cleared, resized,
    /// added to by the processor - so the next pass starts from it. The
    /// buffers are kept for it, where its size is theirs.
    pub fn forget(&mut self) {
        if let Some(held) = &mut self.held {
            held.stale = true;
        }
    }

    /// The bytes they take on the card.
    pub fn bytes(&self) -> u64 {
        self.held.as_ref().map_or(0, |held| held.pixels.size() + held.passes.as_ref().map_or(0, wgpu::Buffer::size))
    }

    /// The samples each pixel holds on the card, where it holds the
    /// framebuffer's sums.
    pub fn samples(&self) -> Option<u32> {
        self.held.as_ref().filter(|held| !held.stale).map(|held| held.samples)
    }

    /// How much of the frame has settled (`Framebuffer::converged_fraction`),
    /// as the card last judged it ([`GpuRenderer::render_pass_settling`]),
    /// where it holds the framebuffer's sums.
    pub fn settled(&self) -> Option<f32> {
        self.held.as_ref().filter(|held| !held.stale).map(|held| held.settled as f32 / (held.width * held.height).max(1) as f32)
    }
}

const MODE_ON_CARD: u32 = 1;
const MODE_REJECT: u32 = 2;
/// [`FrameParams::mode`]: the paths carry four wavelengths, not three
/// channels (`SpectralMode`, resolved for the scene).
pub const MODE_SPECTRAL: u32 = 4;
/// With [`MODE_SPECTRAL`], each path carries its hero alone from the start
/// (`IntegratorConfig::spectral_companions` off).
pub const MODE_ALONE: u32 = 8;
/// [`FrameParams::mode`]: the dispatch draws pixels from the list of those
/// still sampling ([`FrameParams::list_base`]), which settled pixels take
/// no room in, not rows of the frame.
const MODE_LISTED: u32 = 16;

/// The spectral tables (`tequila_render_core::spectral`) as `spectral.wgsl`
/// reads them, at its offsets: the film's response at its 81 nodes, the
/// wavelength distribution's 401 edges as the least float at or above each
/// and as a high and a low float, its 400 bins' densities, the coefficient
/// table's 64 brightnesses and its 3 x 64^3 coefficient triples - 9.4 MB.
pub fn spectral_tables() -> Vec<u32> {
    use tequila_render_core::spectral;
    let mut words: Vec<u32> = Vec::new();
    for node in spectral::response_nodes() {
        words.extend(node.map(f32::to_bits));
    }
    assert_eq!(words.len(), 243, "the film's response has 81 nodes, as the card reads it");
    let (cdf, density) = spectral::sampling_tables();
    assert_eq!((cdf.len(), density.len()), (401, 400), "the wavelength distribution has 400 bins, as the card reads it");
    for &c in cdf {
        // An f32 is at least `c` exactly when it is at least this.
        let near = c as f32;
        let up = if (near as f64) < c { f32::from_bits(near.to_bits() + 1) } else { near };
        words.push(up.to_bits());
    }
    words.extend(cdf.iter().map(|&c| (c as f32).to_bits()));
    words.extend(cdf.iter().map(|&c| ((c - (c as f32) as f64) as f32).to_bits()));
    words.extend(density.iter().map(|d| d.to_bits()));
    assert_eq!(words.len(), 1846);
    let table = spectral::table();
    words.extend(table.scale().map(f32::to_bits));
    assert_eq!(words.len(), 1910);
    for c in table.coefficients() {
        words.extend(c.map(f32::to_bits));
    }
    words
}

/// What a render asks, as the processor's `RenderContext` has it.
#[derive(Clone, Debug)]
pub struct FrameSettings {
    pub camera: Camera,
    pub config: IntegratorConfig,
    pub scene_seed: u32,
    pub reject_fireflies: bool,
    pub clamp_direct: Option<f32>,
    pub clamp_indirect: Option<f32>,
}

/// Firefly rejection's ceiling on indirect light (`tequila-render-cpu`'s
/// `FIREFLY_CLAMP`).
pub const FIREFLY_CLAMP: f32 = 10.0;

impl FrameSettings {
    /// The processor's `renderer::clamps`: (direct, indirect).
    pub fn clamps(&self) -> (Option<f32>, Option<f32>) {
        let rejection = self.reject_fireflies.then_some(FIREFLY_CLAMP);
        match (self.clamp_direct, self.clamp_indirect) {
            (Some(direct), clamp) => (Some(direct), clamp.or(rejection)),
            (None, Some(clamp)) => (Some(clamp), Some(clamp)),
            (None, None) => (None, rejection),
        }
    }
}

/// What of a shadow catcher in `scene` the card renders otherwise than the
/// processor does under `config`, one sentence each; empty where the floor
/// is the processor's (`transport.wgsl`'s catch_shadow). The renderer says
/// each at its first pass. A floor's reflection alone
/// (`IntegratorConfig::floor_reflection_only`) the card does not render at
/// all: [`GpuRenderer::render_pass`] refuses it.
pub fn floor_limits(scene: &SceneSnapshot, config: &IntegratorConfig) -> Vec<&'static str> {
    FloorScene::of(scene).limits(config)
}

/// What of glass, media and the other materials in `scene` the card renders
/// otherwise than the processor does under `config`, one sentence each;
/// empty where they are the processor's (`transport.wgsl`'s path through
/// glass). The renderer says each at its first pass, with [`floor_limits`]
/// and [`crate::lights::lamp_limits`].
pub fn glass_limits(scene: &SceneSnapshot, config: &IntegratorConfig) -> Vec<&'static str> {
    GlassScene::of(scene).limits(config)
}

/// What [`glass_limits`] and the glass flags ask of a scene, read when it is
/// uploaded.
#[derive(Clone, Copy, Debug, Default)]
struct GlassScene {
    transmits: bool,
    panes: bool,
    dispersion: bool,
    volume_maps: bool,
    folded_glass: bool,
    cutouts: bool,
}

impl GlassScene {
    fn of(scene: &SceneSnapshot) -> GlassScene {
        // Each material as the card shades it: a program's constants, or
        // the scene's own material.
        let shaded: Vec<&tequila_materials::openpbr::Material> = (0..scene.materials.len())
            .map(|i| match scene.program(tequila_core::ids::MaterialId(i as u32)) {
                Some(program) => &program.constants,
                None => &scene.materials[i],
            })
            .collect();
        // The integrator reads a medium's boundary, priority and volume off
        // the scene's own material, the card off one record for both.
        let folded = shaded.iter().zip(&scene.materials).any(|(m, own)| {
            m.transmission_weight != own.transmission_weight
                || m.transmission_color != own.transmission_color
                || m.transmission_depth != own.transmission_depth
                || m.volume_density != own.volume_density
                || m.medium_priority != own.medium_priority
                || m.geometry_thin_walled != own.geometry_thin_walled
                || m.volume_emission_color != own.volume_emission_color
                || m.volume_emission_strength != own.volume_emission_strength
                || m.transmission_scatter != own.transmission_scatter
                || m.transmission_scatter_anisotropy != own.transmission_scatter_anisotropy
        });
        GlassScene {
            transmits: scene.has_transmissive(),
            panes: scene.has_panes(),
            dispersion: scene.has_dispersion(),
            volume_maps: (0..scene.instances.len()).any(|i| scene.density(tequila_core::ids::InstanceId(i as u32)).is_some()),
            folded_glass: folded,
            cutouts: scene.has_cutouts(),
        }
    }

    /// [`FrameParams::glass_flags`].
    fn flags(&self) -> u32 {
        (if self.transmits { SCENE_TRANSMITS } else { 0 }) | if self.panes { SCENE_PANES } else { 0 } | if self.cutouts { SCENE_CUTOUTS } else { 0 }
    }

    fn limits(&self, config: &IntegratorConfig) -> Vec<&'static str> {
        // Rendered by wavelength or not as the processor renders it
        // (`GpuRenderer::spectral`): no sentence for either.
        let mut limits = Vec::new();
        if config.manifold_caustics() {
            limits.push("no manifold caustics: a lamp's light through glass that bends it is left out");
        }
        if self.volume_maps {
            limits.push("a Volume Map is left out: its part is empty inside");
        }
        if self.folded_glass {
            limits.push("glass whose graph sets its transmission is a medium as its graph's constants have it");
        }
        limits
    }
}

/// What of the parts and what lies past them in `scene` the card renders
/// otherwise than the processor does, one sentence each; empty where they
/// are the processor's. The renderer says each at its first pass, with the
/// other `*_limits`; nothing here depends on `config`.
pub fn part_limits(scene: &SceneSnapshot, _config: &IntegratorConfig) -> Vec<&'static str> {
    let mut limits = Vec::new();
    // The fibres a material grows (`fuzz_density`, the Fuzz node) are curves
    // the card's acceleration structure does not hold.
    if scene.instances.iter().any(|i| scene.meshes.get(i.mesh.index()).is_some_and(|m| m.fibres.is_some())) {
        limits.push("fibres are left out: the parts that grow them are bare");
    }
    limits
}

/// What of `camera`, and of the film under `config`, the card renders
/// otherwise than the processor does, one sentence each: nothing now - its
/// projections, lens and pixel filter are the processor's
/// (`transport.wgsl`'s `camera_ray` and `filter_place`). Kept for the
/// renderer and the command line, which say each of the `*_limits` at the
/// first pass.
pub fn camera_limits(_camera: &Camera, _config: &IntegratorConfig) -> Vec<&'static str> {
    Vec::new()
}

/// The most samples a dispatch draws: a bounded buffer.
const SAMPLES_PER_DISPATCH: u32 = 16;

/// What a round of the transport's dispatches draws.
#[derive(Clone, Copy)]
enum Items {
    /// The frame's rows, in `stride` interleaved sets.
    Rows { stride: usize },
    /// `len` of the list of pixels in the output buffer (`settle.wgsl`'s
    /// `list`) from its `first`, `per` a dispatch.
    Listed { first: usize, len: usize, per: usize },
}

/// No sample (`frame.wgsl`'s `NO_SAMPLE`): as a dispatch's `sample_base`,
/// a pass that settles no pixels.
const NO_SAMPLE: u32 = u32::MAX;

/// The most samples a dispatch draws at a pixel catching up with the rest
/// while pixels settle ([`GpuRenderer::render_pass_settling`]): a pixel
/// woken at 200 samples after settling at 16 would otherwise draw 184 in
/// one dispatch, a long wait on one invocation where a walk under the
/// surface takes thousands of steps a sample.
const CATCH_UP: u32 = 16;

/// The samples after `samples` at which the card next judges which pixels
/// have settled ([`GpuRenderer::render_pass_settling`]): from the warm-up's
/// 16 (`Framebuffer::update_adaptive_retirement`'s), every 2 samples - the
/// processor's final render judges after each pass of 2 - and as the count
/// grows, every sixteenth of it rounded down to a power of two (4 from 64,
/// 16 from 256, 256 from 4,096), so that judging costs the same share of a
/// pass at any count. Fixed counts, not the passes' or the dispatches', so
/// that the picture is the same however the samples are cut.
pub fn settle_after(samples: u32) -> u32 {
    let next = samples.saturating_add(1);
    let step = ((1u32 << (31 - next.max(1).leading_zeros())) / 16).max(2);
    next.div_ceil(step).saturating_mul(step).max(16)
}

/// `settle.wgsl`'s `SettleParams`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
struct SettleParams {
    width: u32,
    height: u32,
    threshold: f32,
    warmup: u32,
    level: u32,
    lag_base: u32,
    block_base: u32,
    blocks: u32,
}

/// What [`GpuRenderer::settle`] does on the card.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Settle {
    /// Judge which pixels have settled, then list those still sampling and
    /// those of them to catch up.
    Judge,
    /// List the pixels still sampling and those of them to catch up.
    List,
    /// List again those to catch up, among the pixels still sampling.
    Lag,
}

/// What [`GpuRenderer::settle`] found: how many pixels still sampling hold
/// fewer samples than the rest, and how many pixels have settled (where it
/// judged) and still sample (where it listed them).
#[derive(Clone, Copy)]
struct Settled {
    lagging: u32,
    settled: u32,
    live: u32,
}

/// The frame's 8 x 8 blocks, for `settle.wgsl`'s `list`.
fn blocks(width: usize, height: usize) -> usize {
    width.div_ceil(8) * height.div_ceil(8)
}

/// The bytes a `width` by `height` frame's sums and lists take on the card
/// (`GpuRenderer::render_pass_kept`).
pub(crate) fn frame_bytes(width: usize, height: usize) -> u64 {
    (width * height * std::mem::size_of::<PixelSums>()) as u64 + list_bytes(width, height)
}

/// The bytes `settle.wgsl`'s `list` takes for a `width` by `height` frame:
/// the pixels still sampling, those to catch up and each block's place.
fn list_bytes(width: usize, height: usize) -> u64 {
    ((2 * width * height + blocks(width, height)) as u64 * 4).next_multiple_of(16)
}

/// The warm-up before a pixel may settle: `Framebuffer::update_adaptive_retirement`'s,
/// as the processor's `render_pass` passes it.
const SETTLE_WARMUP: u32 = 16;

/// The pipelines that judge which pixels have settled and count those to
/// catch up (`settle.wgsl`), the same for every kernel, and their buffers.
struct SettleTools {
    layout: wgpu::BindGroupLayout,
    settle: wgpu::ComputePipeline,
    count: wgpu::ComputePipeline,
    place: wgpu::ComputePipeline,
    list: wgpu::ComputePipeline,
    lag: wgpu::ComputePipeline,
    params: wgpu::Buffer,
    lagging: wgpu::Buffer,
    lagging_back: wgpu::Buffer,
}

impl SettleTools {
    fn new(device: &wgpu::Device) -> SettleTools {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("settle"),
            entries: &[
                entry(0, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }),
                entry(1, storage(false)),
                entry(2, storage(false)),
                entry(3, storage(false)),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("settle"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("settle"),
            source: wgpu::ShaderSource::Wgsl(crate::shader::source("settle").into()),
        });
        let pipeline = |entry: &str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(&pipeline_layout),
                module: &module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let buffer = |label, size, usage| device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size, usage, mapped_at_creation: false });
        SettleTools {
            settle: pipeline("settle_main"),
            count: pipeline("count_main"),
            place: pipeline("place_main"),
            list: pipeline("list_main"),
            lag: pipeline("lag_main"),
            params: buffer("settle", std::mem::size_of::<SettleParams>() as u64, wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST),
            lagging: buffer("lagging", 16, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST),
            lagging_back: buffer("lagging back", 16, wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST),
            layout,
        }
    }
}

/// How long a dispatch should keep the card from the display, in seconds.
/// Windows resets a card whose one piece of work runs past two seconds
/// (its TDR), and on any system the display waits on it meanwhile.
const DISPATCH_SECONDS: f64 = 0.1;

/// A first dispatch's work in pixel samples, before the card's pace on the
/// scene is known: small enough for the heaviest scene to finish in well
/// under two seconds.
const FIRST_DISPATCH_WORK: u64 = 1 << 18;

/// The same on a card that walks a tree, or one built into the processor:
/// some are a hundred times slower. Intel's UHD Graphics took more than two
/// seconds over the other's on a glass product, and Windows reset it. Each
/// dispatch may be twice the last, so a quick card is at its pace in six.
const FIRST_DISPATCH_WORK_SLOW: u64 = 1 << 12;

fn first_dispatch_work(gpu: &GpuDevice) -> u64 {
    let built_in = gpu.info.device_type == wgpu::DeviceType::IntegratedGpu && gpu.info.backend != wgpu::Backend::Metal;
    if built_in || gpu.rays == crate::device::Rays::Tree {
        FIRST_DISPATCH_WORK_SLOW
    } else {
        FIRST_DISPATCH_WORK
    }
}

/// A scene on one card, ready to render.
pub struct GpuRenderer {
    pub gpu: GpuDevice,
    /// Add the samples up on the card, firefly rejection and all, and bring
    /// back each pixel's sums once a pass: the fast way, and the default.
    /// Off, each sample comes back and the processor's `Framebuffer` adds it
    /// up, exactly as it adds up its own (the parity test).
    pub accumulate_on_card: bool,
    tables: Tables,
    /// The scene's buffers and acceleration structures, which the bind
    /// groups read; kept for as long as the renderer is.
    pub scene: GpuScene,
    environment: GpuEnvironment,
    shadow_far: f32,
    /// The scene's materials, which the scene's bind group reads.
    pub materials: wgpu::Buffer,
    /// The materials' programs: their words, their constants and where
    /// each material's are (`crate::program`).
    pub programs: [wgpu::Buffer; 3],
    /// The pictures they sample (`crate::textures`).
    pictures: GpuPictures,
    /// The kernel as one pipeline; none while the first build on a machine
    /// renders split and builds it aside ([`GpuRenderer::with_cache`]).
    pipeline: Option<wgpu::ComputePipeline>,
    layout: wgpu::PipelineLayout,
    /// The split's pipelines' layout and its frame group's, which hold the
    /// lanes as well.
    split_layout: wgpu::PipelineLayout,
    split_frame_layout: wgpu::BindGroupLayout,
    scene_group: wgpu::BindGroup,
    environment_group: wgpu::BindGroup,
    frame_layout: wgpu::BindGroupLayout,
    /// What [`floor_limits`] reads of the scene, kept to say it once a
    /// configuration is known (the first pass), and whether it has been.
    floor_scene: FloorScene,
    said_floor_limits: std::sync::atomic::AtomicBool,
    /// How much work, in pixel samples, a dispatch of this scene can do in
    /// [`DISPATCH_SECONDS`], as the dispatches so far have timed it; and the
    /// seconds the last timed one took, as `f64` bits.
    dispatch_work: std::sync::atomic::AtomicU64,
    dispatch_seconds: std::sync::atomic::AtomicU64,
    /// The scene's lamps, which the scene's bind group reads, and what
    /// [`crate::lights::lamp_limits`] and the lamp flags read of the scene.
    pub lights: GpuLights,
    lamp_scene: LampScene,
    /// What [`glass_limits`] and the glass flags read of the scene.
    glass_scene: GlassScene,
    /// What [`crate::textures::texture_limits`] says of the scene.
    texture_limits: Vec<&'static str>,
    /// The scene's bind group's layout, for [`GpuRenderer::late_spectral`].
    scene_layout: wgpu::BindGroupLayout,
    /// The scene's bind group with the spectral tables at the end of a copy
    /// of the pictures' texels, and where they start: built at the first
    /// frame that traces wavelengths in a scene that disperses no light.
    spectral_late: std::sync::OnceLock<(wgpu::BindGroup, u32)>,
    /// The glowing triangles' tree and leaves (`crate::emitters`), which the
    /// scene's bind group reads, and whether there are any.
    pub emitters: [wgpu::Buffer; 2],
    has_emitters: bool,
    /// Whether a program on the card drives some opacity.
    cut_programs: bool,
    /// Whether some material rounds its edges, as the card shades it.
    bevels: bool,
    /// What [`part_limits`] says of the scene.
    part_limits: Vec<&'static str>,
    /// The scene, whose meshes and pictures it shares, for the plan of its
    /// caustic photons, worked out at the first frame that asks for them:
    /// none where nothing focuses light.
    photon_scene: SceneSnapshot,
    photon_plan: std::sync::OnceLock<Option<PhotonPlan>>,
    /// What the camera sees past the parts: [`SCENE_BACKGROUND_COLOUR`] or
    /// [`SCENE_BACKPLATE`] (none for the environment), with
    /// [`SCENE_FINITE_DOME`] for a dome of a size; and the colour.
    background_flags: u32,
    background: [f32; 3],
    /// [`FrameParams::ground_height`].
    ground_height: f32,
    /// The environment's dome.
    dome: tequila_render_core::environment::Dome,
    /// Where the cutaway volumes' block starts in the links buffer, nought
    /// for none (`crate::cutaways`).
    cutters: u32,
    /// The kernel widened to the frame's parts a frame asked for that it
    /// left out ([`KernelFeatures::of_frame`]), each built once.
    widened: std::sync::Mutex<Vec<(KernelFeatures, wgpu::ComputePipeline)>>,
    /// The parts of the kernel the scene reaches ([`KernelFeatures::of`]),
    /// and the parts of the one `pipeline` was built with, which holds
    /// them all.
    pub features: KernelFeatures,
    pub kernel: KernelFeatures,
    /// How long building `pipeline` took, in seconds: the first picture's
    /// wait for the kernel.
    pub kernel_seconds: f64,
    /// A kernel being built aside ([`GpuRenderer::with_cache`]).
    aside: Option<Aside>,
    /// The split kernel and the parts it keeps: the passes render with it
    /// until the kernel as one pipeline is there (the first build on a
    /// machine, [`GpuRenderer::with_cache`]), or always where `split_only`
    /// ([`GpuRenderer::set_split`]); with the kernels widened to a frame's
    /// parts, each built once.
    split: Option<(KernelFeatures, SplitKernel)>,
    split_only: bool,
    split_widened: std::sync::Mutex<Vec<(KernelFeatures, SplitKernel)>>,
    /// The split's own pipelines and its lanes, made at its first pass.
    lane_tools: std::sync::OnceLock<LaneTools>,
    /// The pipelines that settle pixels, made at the first pass that does.
    settle_tools: std::sync::OnceLock<SettleTools>,
    lane_buffers: std::sync::Mutex<Option<LaneBuffers>>,
    /// The words a lane keeps and its mailbox's (`crate::lanes`).
    lane_words: (u32, u32),
}

/// The pictures a scene's programs sample, on the card.
struct GpuPictures {
    /// Every picture's levels, and past them the spectral tables where the
    /// scene disperses light. Copied from as well, should a frame trace
    /// wavelengths in a scene that disperses none
    /// (`GpuRenderer::late_spectral`).
    texels: wgpu::Buffer,
    header: wgpu::Buffer,
    /// Where each picture is, for the programs' lowering; the texels
    /// themselves let go of.
    known: CardPictures,
    /// The bytes they take and the card's limit, where that is less: nothing
    /// of them is uploaded, and every material reading one is refused, and
    /// says so.
    too_large: Option<(u64, u64)>,
    /// Where the spectral tables start in the texels, nought where the scene
    /// disperses no light and they are not there.
    spectral_base: u32,
    dispersion: bool,
    made_of: MadeOf,
}

impl GpuPictures {
    fn upload(device: &wgpu::Device, scene: &SceneSnapshot) -> GpuPictures {
        let mut known = CardPictures::of(scene);
        let too_large = match pictures_on(&known, &device.limits()) {
            Pictures::TooLarge { bytes, limit } => Some((bytes, limit)),
            _ => None,
        };
        if too_large.is_some() {
            known = CardPictures::default();
            known.finish();
        }
        // A scene that disperses light is rendered by wavelength (the
        // render's SpectralMode Auto): the spectral tables ride at the end
        // of the pictures' texels, no binding of their own.
        let mut texels = std::mem::take(&mut known.texels);
        let dispersion = scene.has_dispersion();
        let spectral_base = if dispersion {
            let base = texels.len() as u32;
            texels.extend(spectral_tables());
            base
        } else {
            0
        };
        let init = |label: &str, words: &[u32], usage| {
            wgpu::util::DeviceExt::create_buffer_init(device, &wgpu::util::BufferInitDescriptor { label: Some(label), contents: bytemuck::cast_slice(words), usage })
        };
        GpuPictures {
            texels: init("texture texels", &texels, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC),
            header: init("texture header", &known.header, wgpu::BufferUsages::STORAGE),
            known,
            too_large,
            spectral_base,
            dispersion,
            made_of: MadeOf::of(scene),
        }
    }

    /// Whether these are the pictures `scene` reads.
    fn hold(&self, scene: &SceneSnapshot) -> bool {
        self.dispersion == scene.has_dispersion() && self.made_of.are(scene)
    }

    /// `scene`'s programs lowered to read them ([`lower_programs_with`]).
    fn lowered(&self, scene: &SceneSnapshot) -> Vec<Result<Option<crate::program::CardProgram>, crate::program::Refusal>> {
        lower_programs_with(
            scene,
            match self.too_large {
                Some((bytes, limit)) => Pictures::TooLarge { bytes, limit },
                None => Pictures::On(&self.known),
            },
        )
    }
}

/// What the card reads of a scene beside its shapes, its sky and its
/// pictures, as it reads it: worked out on the processor, in a millisecond
/// or few, and all that most edits change.
struct Records {
    placed: Placed,
    materials: Vec<crate::material::GpuMaterial>,
    programs: crate::program::ProgramTable,
    /// The materials whose programs the card does not run, and why.
    refused: Vec<(usize, crate::program::Refusal)>,
    /// How many materials the card's stack cannot render yet.
    unsupported: usize,
    lights: LightRecords,
    /// Where the cutaway volumes' block starts in the lamps' links.
    cutters: u32,
    emitters: crate::emitters::EmitterRecords,
    glass_scene: GlassScene,
    cut_programs: bool,
    background_flags: u32,
    /// The parts of the kernel the scene reaches.
    features: KernelFeatures,
}

impl Records {
    /// `scene`'s, its programs lowered (`GpuPictures::lowered`) and its
    /// meshes' records `meshes`.
    fn of(scene: &SceneSnapshot, lowered: Vec<Result<Option<crate::program::CardProgram>, crate::program::Refusal>>, meshes: &[GpuMesh]) -> Records {
        let placed = Placed::of(scene);
        let refused = lowered.iter().enumerate().filter_map(|(i, l)| l.as_ref().err().map(|r| (i, r.clone()))).collect();
        let mut programs = crate::program::ProgramTable::new(&lowered.into_iter().map(|l| l.ok().flatten()).collect::<Vec<_>>());
        let bases: Vec<&tequila_materials::openpbr::Material> = (0..scene.materials.len())
            .map(|i| match scene.program(tequila_core::ids::MaterialId(i as u32)) {
                Some(program) => &program.constants,
                None => &scene.materials[i],
            })
            .collect();
        let records: Vec<(crate::material::GpuMaterial, Option<[[f32; 4]; 4]>)> = bases
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let id = tequila_core::ids::MaterialId(i as u32);
                (crate::material::GpuMaterial::with_glass(m, scene.material(id), scene.pane(id)), crate::material::walk_recipe(m))
            })
            // The surfaces mixed materials are mixed with, after them, as the
            // programs' headers are: each inside the material's own medium's
            // boundary; and a factor's program's, which writes its opacity
            // over a plain material's.
            .chain(programs.layers.iter().map(|entry| {
                let id = tequila_core::ids::MaterialId(entry.material as u32);
                match &entry.surface {
                    Some(m) => (crate::material::GpuMaterial::with_glass(m, scene.material(id), scene.pane(id)), crate::material::walk_recipe(m)),
                    None => (crate::material::GpuMaterial::from_material(&tequila_materials::openpbr::Material::default()), None),
                }
            }))
            .collect();
        // Each knows its own place, and where what a path by wavelength walks
        // its medium by lies: after the programs' constants, whose buffer
        // every kernel has.
        let records: Vec<crate::material::GpuMaterial> = records
            .into_iter()
            .enumerate()
            .map(|(index, (record, recipe))| {
                let at = programs.constants.len();
                programs.constants.extend(recipe.into_iter().flatten());
                record.placed(index).walked(at)
            })
            .collect();
        let unsupported = bases.iter().filter(|m| !crate::material::GpuMaterial::supports(m)).count();
        let materials = if records.is_empty() { vec![crate::material::GpuMaterial::default()] } else { records };
        let mut light_records = LightRecords::of(scene);
        // The cutaway volumes after the lamps' lists in the same buffer.
        let cutters = crate::cutaways::pack(scene.cutters(), &mut light_records.links);
        // The glowing triangles, their parts numbered as the card's
        // instances are.
        let mut slots = vec![crate::emitters::EMITTER_NONE; scene.instances.len()];
        for (slot, record) in placed.instance_records.iter().enumerate() {
            if let Some(at) = slots.get_mut(record.instance as usize) {
                *at = slot as u32;
            }
        }
        let emitter_records = crate::emitters::EmitterRecords::of(scene, &|n| slots.get(n as usize).copied().unwrap_or(crate::emitters::EMITTER_NONE));
        let has_emitters = !emitter_records.is_empty();
        let glass_scene = GlassScene::of(scene);
        let cut_programs = programs.headers.iter().any(|h| h.asks_to_cut());
        let background_flags = match &scene.background {
            Background::Environment => 0,
            Background::Color(_) => SCENE_BACKGROUND_COLOUR,
            Background::Backplate { .. } => SCENE_BACKPLATE,
        } | if scene.environment.dome().is_infinite() { 0 } else { SCENE_FINITE_DOME }
            | if placed.catcher_records.iter().any(|c| c.product_light != 0 && c.shadows != 0) { SCENE_PRODUCT_LIGHT } else { 0 };
        let features = KernelFeatures::of(&SceneRecords {
            materials: &materials,
            programs: &programs,
            instances: &placed.instance_records,
            meshes: meshes,
            lamps: light_records.lights.len() as u32,
            lamp_flags: light_records.lights.iter().fold(0, |flags, l| flags | l.flags),
            lamps_met_past: light_records.lights.iter().any(|l| {
                use crate::lights::{FLAG_CAN_BE_MET, FLAG_SHADOW, FLAG_SHADOW_LINKS_ALL_BUT, FLAG_SHADOW_LINKS_ONLY};
                l.flags & FLAG_CAN_BE_MET != 0 && (l.flags & FLAG_SHADOW == 0 || l.flags & (FLAG_SHADOW_LINKS_ONLY | FLAG_SHADOW_LINKS_ALL_BUT) != 0)
            }),
            emitters: has_emitters,
            cutters: cutters != 0,
            glass_flags: glass_scene.flags() | if cut_programs { SCENE_CUT_PROGRAMS } else { 0 } | background_flags,
        });
        Records { placed, materials, programs, refused, unsupported, lights: light_records, cutters, emitters: emitter_records, glass_scene, cut_programs, background_flags, features }
    }
}

/// What a renderer has on the card of a scene's shapes, sky and pictures,
/// and what it has made for itself, which the renderer of the scene edited
/// takes over ([`GpuRenderer::edited`], [`GpuRenderer::after`]).
struct Before {
    shapes: Shapes,
    environment: GpuEnvironment,
    pictures: GpuPictures,
    carried: Carried,
}

/// What a renderer makes as it renders, whatever its scene.
struct Carried {
    /// The kernels, and the parts the scene they were chosen for reaches.
    kernels: Option<(KernelFeatures, Kernels)>,
    widened: std::sync::Mutex<Vec<(KernelFeatures, wgpu::ComputePipeline)>>,
    split_widened: std::sync::Mutex<Vec<(KernelFeatures, SplitKernel)>>,
    lane_tools: std::sync::OnceLock<LaneTools>,
    settle_tools: std::sync::OnceLock<SettleTools>,
    lane_buffers: std::sync::Mutex<Option<LaneBuffers>>,
    said_floor_limits: bool,
    dispatch_work: u64,
}

impl Default for Carried {
    fn default() -> Carried {
        Carried {
            kernels: None,
            widened: Default::default(),
            split_widened: Default::default(),
            lane_tools: Default::default(),
            settle_tools: Default::default(),
            lane_buffers: Default::default(),
            said_floor_limits: false,
            dispatch_work: FIRST_DISPATCH_WORK,
        }
    }
}

/// The kernels a scene reaching `features` renders with, of those the
/// renderer before had for `reached` (`before`) and of those built on the
/// device: its own, still being built or not, where the scene reaches the
/// same parts; the scene's own variant where it is built; else the one it
/// rendered with, where that keeps every part, the scene's own built aside
/// to take over - but on a card where each kernel is checked before it draws
/// ([`crate::check`]). None where one is to be waited for.
#[allow(clippy::too_many_arguments)]
fn kernels_after((reached, before): (KernelFeatures, Kernels), kept: &std::sync::Arc<CardKept>, device: &wgpu::Device, layout: &wgpu::PipelineLayout, features: KernelFeatures, cache: &KernelCache, checked: bool) -> Option<Kernels> {
    if reached == features {
        return Some(before);
    }
    if let Some(pipeline) = kept.kernel(features) {
        return Some((features, Some(pipeline), None, None));
    }
    let (kernel, pipeline, _, aside) = before;
    let taken_up = aside.and_then(|a| a.take_up.then(|| a.ready.get().cloned().map(|p| (a.kernel, p))).flatten());
    let (kernel, pipeline) = [taken_up, pipeline.map(|p| (kernel, p))].into_iter().flatten().find(|(k, _)| k.contains(features))?;
    let aside = (!checked).then(|| Aside::spawn(kept, device, layout, cache, features, true));
    Some((kernel, Some(pipeline), None, aside))
}

/// A kernel being built on a thread of its own while the renderer goes on
/// with the one it has: a scene's own variant, which it renders with once
/// ready (the same picture, so from any pass), or the whole kernel, built
/// only for the scenes after.
struct Aside {
    kernel: KernelFeatures,
    take_up: bool,
    ready: std::sync::Arc<std::sync::OnceLock<wgpu::ComputePipeline>>,
    thread: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Aside {
    fn spawn(kept: &std::sync::Arc<CardKept>, device: &wgpu::Device, layout: &wgpu::PipelineLayout, cache: &KernelCache, kernel: KernelFeatures, take_up: bool) -> Aside {
        let ready = std::sync::Arc::new(std::sync::OnceLock::new());
        let (kept, device, layout, cache, slot) = (kept.clone(), device.clone(), layout.clone(), cache.clone(), ready.clone());
        let thread = std::thread::Builder::new()
            .name("transport kernel".into())
            .spawn(move || {
                let pipeline = kept_pipeline(&kept, &device, &layout, &cache, kernel);
                let _ = slot.set(pipeline);
            })
            .ok();
        Aside { kernel, take_up, ready, thread: std::sync::Mutex::new(thread) }
    }

    /// The kernel keeping `kernel` built split and kept, for the scenes
    /// after: none renders with it here.
    fn spawn_split(device: &wgpu::Device, layout: &wgpu::PipelineLayout, cache: &KernelCache, kernel: KernelFeatures) -> Aside {
        let (device, layout, cache) = (device.clone(), layout.clone(), cache.clone());
        let thread = std::thread::Builder::new()
            .name("transport kernel, split".into())
            .spawn(move || {
                let _split = split_pipelines_kept(&device, &layout, crate::variants::cold_salt(), &crate::shader::split_source("transport"), kernel, Some(&cache));
            })
            .ok();
        Aside { kernel, take_up: false, ready: std::sync::Arc::new(std::sync::OnceLock::new()), thread: std::sync::Mutex::new(thread) }
    }
}

/// The layouts the transport's pipelines are built on, and the tables, which
/// are the same for every scene: made once a device ([`CardKept`]), so that
/// every renderer on it builds its pipelines on the very same layouts and
/// one renderer's kernel is another's.
#[derive(Clone)]
struct Layouts {
    tables: Tables,
    scene_layout: wgpu::BindGroupLayout,
    environment_layout: wgpu::BindGroupLayout,
    frame_layout: wgpu::BindGroupLayout,
    layout: wgpu::PipelineLayout,
    split_frame_layout: wgpu::BindGroupLayout,
    split_layout: wgpu::PipelineLayout,
}

impl Layouts {
    fn new(device: &wgpu::Device) -> Layouts {
        let tables = Tables::new(device);
        let scene_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene"),
            entries: &[
                entry(
                    0,
                    match crate::device::Rays::of(device) {
                        crate::device::Rays::Queries => wgpu::BindingType::AccelerationStructure { vertex_return: false },
                        crate::device::Rays::Tree => storage(true),
                    },
                ),
                entry(1, storage(true)),
                entry(2, storage(true)),
                entry(3, storage(true)),
                entry(4, storage(true)),
                entry(5, storage(true)),
                entry(6, storage(true)),
                entry(7, storage(true)),
                entry(8, storage(true)),
                entry(9, storage(true)),
                entry(10, storage(true)),
                entry(11, storage(true)),
                entry(12, storage(true)),
                entry(13, storage(true)),
                entry(14, storage(true)),
                entry(15, storage(true)),
                entry(16, storage(true)),
                entry(17, storage(true)),
                entry(18, storage(true)),
                entry(19, storage(true)),
                entry(20, storage(true)),
            ],
        });
        let environment_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("environment"),
            entries: &[entry(0, storage(true)), entry(1, storage(true)), entry(2, storage(true))],
        });
        let frame_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("frame"),
            entries: &[
                entry(
                    0,
                    wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                ),
                entry(1, storage(false)),
                entry(2, storage(false)),
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("transport"),
            bind_group_layouts: &[Some(&scene_layout), Some(&tables.layout), Some(&environment_layout), Some(&frame_layout)],
            immediate_size: 0,
        });
        // The split's: the frame's group with the lanes (crate::lanes) as
        // well, a buffer the kernel as one pipeline does without - on a Mac,
        // a slot of the 29 Metal gives a pipeline.
        let split_frame_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("frame, split"),
            entries: &[
                entry(
                    0,
                    wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                ),
                entry(1, storage(false)),
                entry(2, storage(false)),
                entry(3, storage(false)),
            ],
        });
        let split_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("transport, split"),
            bind_group_layouts: &[Some(&scene_layout), Some(&tables.layout), Some(&environment_layout), Some(&split_frame_layout)],
            immediate_size: 0,
        });
        Layouts { tables, scene_layout, environment_layout, frame_layout, layout, split_frame_layout, split_layout }
    }
}

/// The most transport kernels a device keeps built ([`CardKept`]): a
/// scene's own, a few scenes' or a frame's widened ones.
const KERNELS_KEPT: usize = 6;

/// And the most of those for photons: two scenes' readers and tracers.
const PHOTON_KERNELS_KEPT: usize = 4;

/// Kernels for caustic photons (`crate::shader::photons_source`) still to be
/// built for a frame ([`GpuRenderer::photons_to_build`]): apart from the
/// renderer, so that a view goes on while they are.
pub struct PhotonKernels {
    gpu: GpuDevice,
    layout: wgpu::PipelineLayout,
    split_layout: wgpu::PipelineLayout,
    kernel: KernelFeatures,
    stages: Vec<u32>,
}

impl PhotonKernels {
    /// Builds them at once, through what `cache` keeps of them.
    pub fn build(&self, cache: &KernelCache) {
        std::thread::scope(|scope| {
            for &stage in &self.stages {
                scope.spawn(move || self.get(stage, Some(cache)));
            }
        });
    }

    /// One of them, built where this device has not: [`WITH_PHOTONS`],
    /// [`WITH_PHOTONS_AND_PASSES`] or [`TRACING_PHOTONS`].
    fn get(&self, stage: u32, cache: Option<&KernelCache>) -> wgpu::ComputePipeline {
        if let Some(pipeline) = self.gpu.kept.photon_kernel(self.kernel, stage) {
            return pipeline;
        }
        let device = &self.gpu.device;
        let passes = stage == WITH_PHOTONS_AND_PASSES;
        let stored = cache.and_then(|cache| cache.pipeline_cache_of(device, self.kernel, stage));
        let salt = cache.and_then(|_| crate::variants::cold_salt());
        let layout = if passes { &self.split_layout } else { &self.layout };
        let entry = if stage == TRACING_PHOTONS { TRACING_PHOTONS } else { 0 };
        let pipeline = build_stage(device, layout, salt, crate::shader::photons_source("transport", passes), self.kernel, entry, stored.as_ref());
        if let Some(cache) = cache {
            cache.keep_of(self.kernel, stage, stored.as_ref());
        }
        self.gpu.kept.keep_photon_kernel(self.kernel, stage, pipeline.clone());
        pipeline
    }
}

/// What the renderers on one device share (`GpuDevice`'s): the layouts and
/// tables they are built on, made once, and the transport kernels built on
/// it so far, the last [`KERNELS_KEPT`]. A renderer whose kernel another
/// built - the Rendered view's, the render before's - takes it up at once,
/// where building it again took 3.2 s on the laptop's RTX 4070 with every
/// cache warm, all of it the driver's own (`docs/07` §2.6 item 11).
#[derive(Default)]
pub struct CardKept {
    layouts: std::sync::OnceLock<Layouts>,
    kernels: std::sync::Mutex<Vec<(KernelFeatures, wgpu::ComputePipeline)>>,
    /// The last kernel built that keeps a render's passes
    /// (`crate::shader::passes_source`).
    with_passes: std::sync::Mutex<Option<(KernelFeatures, wgpu::ComputePipeline)>>,
    /// The last few built for caustic photons
    /// (`crate::shader::photons_source`), each with which of them it is:
    /// [`WITH_PHOTONS`], [`WITH_PHOTONS_AND_PASSES`] or [`TRACING_PHOTONS`].
    with_photons: std::sync::Mutex<Vec<(KernelFeatures, u32, wgpu::ComputePipeline)>>,
    /// What puts a pass's photons in order.
    photon_grid: std::sync::OnceLock<GridTools>,
    /// The kernels whose small picture was the processor's
    /// ([`crate::check`]), each with which of its stages it is to
    /// [`KernelCache`].
    right: std::sync::Mutex<Vec<(KernelFeatures, u32)>>,
}

impl CardKept {
    pub(crate) fn found_right(&self, kernel: KernelFeatures, stage: u32) -> bool {
        self.right.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).contains(&(kernel, stage))
    }

    pub(crate) fn keep_right(&self, kernel: KernelFeatures, stage: u32) {
        self.right.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push((kernel, stage));
    }

    fn photon_kernel(&self, kernel: KernelFeatures, stage: u32) -> Option<wgpu::ComputePipeline> {
        let kept = self.with_photons.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        kept.iter().find(|(k, s, _)| (*k, *s) == (kernel, stage)).map(|(_, _, pipeline)| pipeline.clone())
    }

    fn keep_photon_kernel(&self, kernel: KernelFeatures, stage: u32, pipeline: wgpu::ComputePipeline) {
        let mut kept = self.with_photons.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        kept.retain(|(k, s, _)| (*k, *s) != (kernel, stage));
        kept.push((kernel, stage, pipeline));
        let over = kept.len().saturating_sub(PHOTON_KERNELS_KEPT);
        kept.drain(..over);
    }

    fn layouts(&self, device: &wgpu::Device) -> &Layouts {
        self.layouts.get_or_init(|| Layouts::new(device))
    }

    /// The kernel keeping `kernel`'s parts as one pipeline, where one has
    /// been built on this device; kept the newest.
    fn kernel(&self, kernel: KernelFeatures) -> Option<wgpu::ComputePipeline> {
        let mut kernels = self.kernels.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let at = kernels.iter().position(|(k, _)| *k == kernel)?;
        let found = kernels.remove(at);
        kernels.push(found.clone());
        Some(found.1)
    }

    fn keep(&self, kernel: KernelFeatures, pipeline: &wgpu::ComputePipeline) {
        let mut kernels = self.kernels.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        kernels.retain(|(k, _)| *k != kernel);
        kernels.push((kernel, pipeline.clone()));
        let over = kernels.len().saturating_sub(KERNELS_KEPT);
        kernels.drain(..over);
    }
}

/// How a renderer's kernel is chosen.
enum KernelChoice<'a> {
    /// Built for the parts it keeps, the scene's own where none.
    Parts(Option<KernelFeatures>),
    /// Through what this machine has kept ([`GpuRenderer::with_cache`]).
    Kept(&'a KernelCache),
}

/// Build `kernel` through what `cache` keeps of it, and keep what the
/// build leaves.
fn kept_pipeline(kept: &CardKept, device: &wgpu::Device, layout: &wgpu::PipelineLayout, cache: &KernelCache, kernel: KernelFeatures) -> wgpu::ComputePipeline {
    // Built on this device already: its layouts are every renderer's.
    if let Some(pipeline) = kept.kernel(kernel) {
        return pipeline;
    }
    let pipeline_cache = cache.pipeline_cache(device, kernel);
    let pipeline = build_pipeline(device, layout, crate::variants::cold_salt(), kernel_source(device, kernel), kernel, pipeline_cache.as_ref());
    cache.keep(kernel, pipeline_cache.as_ref());
    kept.keep(kernel, &pipeline);
    pipeline
}

/// The kernel a scene reaching `features` starts with, through `cache`
/// (see [`KernelCache`]): its own variant where this machine has built it,
/// or where it has built nothing yet (then building the whole kernel aside,
/// for the scenes after); else the whole kernel, which it has built, while
/// its variant is built aside to take over. The whole kernel is the split
/// one (`docs/07` D5) where the card takes the split's layout
/// ([`split_fits`]): its pipelines compile at once, the whole in about 0.6
/// of its time as one pipeline, and give its picture to the bit. A variant
/// is one pipeline, which renders many times faster and compiles no slower.
type Kernels = (KernelFeatures, Option<wgpu::ComputePipeline>, Option<(KernelFeatures, SplitKernel)>, Option<Aside>);

/// How a card runs the whole kernel, for a scene whose own variant is not
/// built yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Whole {
    /// Not at all: every scene waits for its own variant, the processor
    /// drawing meanwhile. For a kind of card Tequila has not been tried on
    /// ([`crate::check::tried`]): the whole kernel is the hardest there is
    /// on a driver's compiler, and Intel's gets it wrong, where it builds
    /// every scene's variant rightly.
    Never,
    /// As one pipeline.
    One,
    /// Split.
    Split,
}

impl Whole {
    pub fn on(gpu: &GpuDevice) -> Whole {
        match (crate::check::tried(gpu), split_fits(gpu)) {
            (false, _) => Whole::Never,
            (true, false) => Whole::One,
            (true, true) => Whole::Split,
        }
    }
}

fn kept_kernel(kept: &std::sync::Arc<CardKept>, device: &wgpu::Device, layout: &wgpu::PipelineLayout, split_layout: &wgpu::PipelineLayout, whole: Whole, features: KernelFeatures, cache: &KernelCache) -> Kernels {
    if whole == Whole::Never {
        return (features, Some(kept_pipeline(kept, device, layout, cache, features)), None, None);
    }
    let split = whole == Whole::Split;
    let all = KernelFeatures::ALL;
    let knows_all = if split { cache.knows_split(all) } else { cache.knows(all) };
    if cache.knows(features) || !knows_all {
        let pipeline = kept_pipeline(kept, device, layout, cache, features);
        let aside = (!knows_all).then(|| if split { Aside::spawn_split(device, split_layout, cache, all) } else { Aside::spawn(kept, device, layout, cache, all, false) });
        return (features, Some(pipeline), None, aside);
    }
    if !split {
        let pipeline = kept_pipeline(kept, device, layout, cache, all);
        return (all, Some(pipeline), None, Some(Aside::spawn(kept, device, layout, cache, features, true)));
    }
    let whole = split_pipelines_kept(device, split_layout, crate::variants::cold_salt(), &crate::shader::split_source("transport"), all, Some(cache));
    (all, None, Some((all, whole)), Some(Aside::spawn(kept, device, layout, cache, features, true)))
}

/// Whether `device` takes the split's pipelines: the buffers their layout
/// binds - the kernel's and the lanes - within what a stage may bind, and on
/// Metal within the 29 slots it gives a pipeline (`wgsl_modules.rs`'
/// `the_transport_kernel_fits_metals_buffer_slots`). Where it does not, the
/// whole kernel is one pipeline, as before the split.
pub fn split_fits(gpu: &GpuDevice) -> bool {
    let buffers = crate::shader::bound_buffers(&crate::shader::split_source("transport"));
    let metal = gpu.info.backend == wgpu::Backend::Metal;
    buffers as u32 <= gpu.device.limits().max_storage_buffers_per_shader_stage && (!metal || buffers <= 29)
}

/// What [`floor_limits`] asks of a scene, read when it is uploaded.
#[derive(Clone, Copy, Debug, Default)]
struct FloorScene {
    catcher: bool,
    catcher_shadows: bool,
}

impl FloorScene {
    fn of(scene: &SceneSnapshot) -> FloorScene {
        FloorScene {
            catcher: scene.instances.iter().any(|i| i.shadow_catcher.is_some()),
            catcher_shadows: scene.instances.iter().any(|i| i.shadow_catcher.is_some_and(|c| c.shadows)),
        }
    }

    fn limits(&self, config: &IntegratorConfig) -> Vec<&'static str> {
        let mut limits = Vec::new();
        if !self.catcher {
            return limits;
        }
        let shadows = config.shadows && self.catcher_shadows;
        if config.manifold_caustics() && shadows {
            limits.push("no caustics on the floor");
        }
        limits
    }
}

/// The transport kernel's pipeline, with the parts `kernel` keeps
/// (`crate::variants`). `salt`, when given, makes the kernel a different one
/// to the driver without changing what it does, so its shader cache cannot
/// answer for it: how long a cold compile takes is measured so.
fn transport_pipeline(device: &wgpu::Device, layout: &wgpu::PipelineLayout, salt: Option<u32>, kernel: KernelFeatures) -> wgpu::ComputePipeline {
    transport_pipeline_of(device, layout, salt, kernel_source(device, kernel), kernel)
}

/// The transport's source as one pipeline, as `device`'s card runs it with
/// the parts `kernel` keeps: with the floor's light from the product
/// gathered (`gather.wgsl`) where the scene has one and the card is known to
/// gain by it, but for a spectral kernel, whose paths carry more than is set
/// down.
fn kernel_source(device: &wgpu::Device, kernel: KernelFeatures) -> String {
    if kernel.contains(KernelFeatures::PRODUCT_LIGHT) && !kernel.contains(KernelFeatures::SPECTRAL) && crate::device::gathers(device) {
        crate::shader::gathered_source("transport")
    } else {
        crate::shader::source("transport")
    }
}

fn transport_pipeline_of(device: &wgpu::Device, layout: &wgpu::PipelineLayout, salt: Option<u32>, source: String, kernel: KernelFeatures) -> wgpu::ComputePipeline {
    build_pipeline(device, layout, salt, source, kernel, None)
}

fn build_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    salt: Option<u32>,
    source: String,
    kernel: KernelFeatures,
    cache: Option<&wgpu::PipelineCache>,
) -> wgpu::ComputePipeline {
    build_stage(device, layout, salt, source, kernel, 0, cache)
}

/// The split's pipelines (`transport.wgsl`'s SPLIT_STAGE): the whole
/// kernel is 0.
pub const SPLIT_TRACE: u32 = 1;
pub const SPLIT_PROGRAMS: u32 = 2;
pub const SPLIT_SHADE: u32 = 3;

/// The first test of the whole kernel's entry point, and of the split's,
/// which a salt is added to. It must be there: when dispatches were cut by
/// rows the whole kernel's read `id.y` no more, the salt went nowhere, and
/// the driver's cache answered.
const SALT_SITE: &str = "if (id.x >= frame.width || y >= frame.height) {";
const SPLIT_SALT_SITE: &str = "if (lane == SPLIT_STAYS || frame.width == 0u) {";
const PHOTON_SALT_SITE: &str = "if (index >= frame.photon_to) {";

/// A module of the transport's code, built without two of the checks wgpu
/// writes into a shader it cannot trust, which a third of the card's time
/// went on (`docs/07` §2.6 item 21): a counter on every loop, and a record of
/// how far each ray query has got, looked at before each of its steps.
///
/// The rest stay: an array's index and a whole number's division are held to
/// what they may be, which costs nothing measurable. Metal keeps them all
/// until a Mac has measured it, and so does a card of a maker none has been
/// tried of. Intel's compiler gets the path's loop wrong while its yes-or-no
/// flags are held as such - rays miss what is in their way, and with the
/// counters some scenes' paths never end - so there they are numbers, and
/// the loops go uncounted as on NVIDIA's (item 22), but for the path's own
/// turns, which end it (`crate::shader::with_a_last_turn`).
fn kernel_module(device: &wgpu::Device, label: &str, source: String) -> wgpu::ShaderModule {
    let source = match crate::device::Rays::of(device) {
        crate::device::Rays::Queries => source,
        crate::device::Rays::Tree => crate::shader::walked_by_tree(&source),
    };
    let source = if crate::device::loose_maths(device) { crate::shader::made_over(&source) } else { source };
    let mut checks = wgpu::ShaderRuntimeChecks::checked();
    let info = device.adapter_info();
    if info.backend == wgpu::Backend::Vulkan {
        checks.force_loop_bounding = ![crate::device::NVIDIA, crate::device::INTEL].contains(&info.vendor);
        checks.ray_query_initialization_tracking = info.vendor != crate::device::NVIDIA;
    }
    let descriptor = wgpu::ShaderModuleDescriptor { label: Some(label), source: wgpu::ShaderSource::Wgsl(source.into()) };
    // SAFETY: the source is this crate's own, and it keeps what the two
    // checks held it to. Every loop in it ends: each counts to a bound, or
    // halves what it searches, or stops at a path's limits. Its ray queries
    // (transport.wgsl's walk_ray, and a render's passes' own in passes.wgsl)
    // are started, taken forward and read in that order in each pass of
    // their loops; their geometry is opaque, so one step forward finishes
    // one; and a ray that is not finite, or reaches back past its start, is
    // swapped for one that meets nothing before the query is started with
    // it, or meets none. A tree's walk (tree.wgsl) visits each node
    // once at the most, and sets aside no more than tree.rs has made room
    // for.
    unsafe { device.create_shader_module_trusted(descriptor, checks) }
}

/// The transport's pipeline for `stage` (0, the whole kernel, or one of the
/// split's), with the parts `kernel` keeps.
fn build_stage(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    salt: Option<u32>,
    mut source: String,
    kernel: KernelFeatures,
    stage: u32,
    cache: Option<&wgpu::PipelineCache>,
) -> wgpu::ComputePipeline {
    let entry = match stage {
        0 if source.contains("fn gather_main(") => "gather_main",
        0 => "transport_main",
        TRACING_PHOTONS => "photon_main",
        SPLIT_PROGRAMS => "program_main",
        _ => "stage_main",
    };
    if let Some(salt) = salt {
        let site = match stage {
            0 => SALT_SITE,
            TRACING_PHOTONS => PHOTON_SALT_SITE,
            _ => SPLIT_SALT_SITE,
        };
        assert!(source.contains(site), "the transport's entry point no longer starts with {site:?}: the salt has nowhere to go");
        let salt = salt | 0x8000_0000;
        source = source
            .replace(SALT_SITE, &format!("if (id.x >= frame.width || y >= frame.height || frame.width == {salt}u) {{"))
            .replace(PHOTON_SALT_SITE, &format!("if (index >= frame.photon_to || frame.width == {salt}u) {{"))
            .replace(SPLIT_SALT_SITE, &format!("if (lane == SPLIT_STAYS || frame.width == 0u || frame.width == {salt}u) {{"));
    }
    // The constants the source declares: one edited to measure what a part
    // costs may have taken some out, and one from before the split has no
    // pipeline to name.
    let mut constants: Vec<(&str, f64)> = kernel.constants().into_iter().filter(|(name, _)| source.contains(&format!("override {name}:"))).collect();
    if source.contains("override SPLIT_STAGE:") {
        constants.push(("SPLIT_STAGE", stage as f64));
    }
    let module = kernel_module(device, entry, source);
    device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some(entry),
        layout: Some(layout),
        module: &module,
        entry_point: Some(entry),
        compilation_options: wgpu::PipelineCompilationOptions { constants: &constants, ..Default::default() },
        cache,
    })
}

#[cfg(test)]
mod salt {
    /// A cold build's timing (`tests/compile_time.rs`, run by hand) salts
    /// the kernel at its entry points' first test: the whole kernel's and
    /// the split's must both hold one.
    #[test]
    fn the_kernel_has_somewhere_for_the_salt() {
        for (entry, source, site) in [
            ("transport_main", crate::shader::source("transport"), super::SALT_SITE),
            ("gather_main", crate::shader::gathered_source("transport"), super::SALT_SITE),
            ("transport_main", crate::shader::photons_source("transport", true), super::SALT_SITE),
            ("photon_main", crate::shader::photons_source("transport", false), super::PHOTON_SALT_SITE),
        ] {
            let main = &source[source.find(&format!("fn {entry}(")).expect("the entry point is there")..];
            assert!(main.contains(site), "{entry} no longer starts with {site:?}");
        }
        assert!(crate::shader::split_source("transport").contains(super::SPLIT_SALT_SITE), "the split's stages no longer start with {:?}", super::SPLIT_SALT_SITE);
    }
}

/// The transport split into three pipelines (`docs/07` D5,
/// [`crate::lanes`]): the trace, the shade and the programs, each a part of
/// the whole kernel, compiled at once on threads of their own, so a cold
/// build waits on the largest of them. The programs are left out of a
/// kernel that keeps none.
#[derive(Clone)]
pub struct SplitKernel {
    trace: wgpu::ComputePipeline,
    programs: Option<wgpu::ComputePipeline>,
    shade: wgpu::ComputePipeline,
}

/// The split's pipelines a kernel keeping `kernel` builds: the trace, the
/// programs where it keeps them, the shade.
pub fn split_stages(kernel: KernelFeatures) -> Vec<u32> {
    let mut stages = vec![SPLIT_TRACE];
    if kernel.contains(KernelFeatures::PROGRAMS) {
        stages.push(SPLIT_PROGRAMS);
    }
    stages.push(SPLIT_SHADE);
    stages
}

fn split_pipelines(device: &wgpu::Device, layout: &wgpu::PipelineLayout, salt: Option<u32>, source: &str, kernel: KernelFeatures) -> SplitKernel {
    split_pipelines_kept(device, layout, salt, source, kernel, None)
}

/// [`split_pipelines`], each pipeline built through what `cache` keeps of
/// it, and kept.
fn split_pipelines_kept(device: &wgpu::Device, layout: &wgpu::PipelineLayout, salt: Option<u32>, source: &str, kernel: KernelFeatures, cache: Option<&KernelCache>) -> SplitKernel {
    std::thread::scope(|scope| {
        let build = |stage: u32| {
            let source = source.to_string();
            std::thread::Builder::new()
                .name(format!("transport split {stage}"))
                .spawn_scoped(scope, move || {
                    let pipeline_cache = cache.and_then(|c| c.pipeline_cache_of(device, kernel, stage));
                    let pipeline = build_stage(device, layout, salt, source, kernel, stage, pipeline_cache.as_ref());
                    if let Some(c) = cache {
                        c.keep_of(kernel, stage, pipeline_cache.as_ref());
                    }
                    pipeline
                })
                .expect("a thread for a pipeline")
        };
        let trace = build(SPLIT_TRACE);
        let programs = kernel.contains(KernelFeatures::PROGRAMS).then(|| build(SPLIT_PROGRAMS));
        let shade = build(SPLIT_SHADE);
        SplitKernel {
            trace: trace.join().expect("the trace builds"),
            programs: programs.map(|p| p.join().expect("the programs build")),
            shade: shade.join().expect("the shade builds"),
        }
    })
}

/// [`cold_compile_time_of`] of the split's pipelines, compiled at once: the
/// wait a cold build of the split kernel is.
pub fn cold_split_compile_time_of(renderer: &GpuRenderer, salt: u32, kernel: KernelFeatures) -> std::time::Duration {
    cold_split_compile_time_edited_of(renderer, salt, &|s| s, kernel)
}

/// [`cold_split_compile_time_of`] of the kernel's source as `edit` leaves it.
pub fn cold_split_compile_time_edited_of(renderer: &GpuRenderer, salt: u32, edit: &dyn Fn(String) -> String, kernel: KernelFeatures) -> std::time::Duration {
    let source = edit(crate::shader::split_source("transport"));
    let started = std::time::Instant::now();
    let _split = split_pipelines(&renderer.gpu.device, &renderer.split_layout, Some(salt), &source, kernel);
    renderer.gpu.wait();
    started.elapsed()
}

/// How long each of the split's pipelines takes to compile cold on its own,
/// one after another: the trace, the programs (none for a kernel without
/// them) and the shade.
pub fn cold_split_stage_times_of(renderer: &GpuRenderer, salt: u32, kernel: KernelFeatures) -> [Option<std::time::Duration>; 3] {
    let source = crate::shader::split_source("transport");
    let mut times = [None; 3];
    for (i, stage) in [SPLIT_TRACE, SPLIT_PROGRAMS, SPLIT_SHADE].into_iter().enumerate() {
        if stage == SPLIT_PROGRAMS && !kernel.contains(KernelFeatures::PROGRAMS) {
            continue;
        }
        let started = std::time::Instant::now();
        let _pipeline = build_stage(&renderer.gpu.device, &renderer.split_layout, Some(salt.wrapping_add(i as u32 * 7919)), source.clone(), kernel, stage, None);
        renderer.gpu.wait();
        times[i] = Some(started.elapsed());
    }
    times
}

/// The split's own small pipeline, the same for every kernel
/// (`lanes.wgsl`): a dispatch's lanes set out.
struct LaneTools {
    layout: wgpu::BindGroupLayout,
    seed: wgpu::ComputePipeline,
}

impl LaneTools {
    fn new(device: &wgpu::Device) -> LaneTools {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("lanes"),
            entries: &[entry(0, storage(false))],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("lanes"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("lanes"),
            source: wgpu::ShaderSource::Wgsl(crate::shader::source("lanes").into()),
        });
        let pipeline = |entry: &str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(&pipeline_layout),
                module: &module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        LaneTools { seed: pipeline("seed"), layout }
    }
}

/// How many bytes of lanes the split may hold at once: lanes enough for the
/// card to be busy, few enough for any card's memory.
const LANE_BUDGET: u64 = 384 << 20;
/// The most rounds of the split's dispatches queued in one submission
/// before the lanes still going are counted. A dispatch's first submission
/// queues one, and each after it as many as the last one's pace says take
/// [`DISPATCH_SECONDS`], at most twice as many: a round of the whole kernel
/// split on the Headphones takes 0.14 s, where one of a plain scene's
/// variant takes a millisecond, and 64 of the first ran past Windows' two
/// seconds and the card was reset.
const SPLIT_ROUNDS_MOST: u32 = 64;

/// The lanes of the split, kept between passes: their buffer, how many it
/// holds, a lane's words, and the buffer their counts come back in.
#[derive(Clone)]
struct LaneBuffers {
    capacity: u32,
    stride: u32,
    lanes: wgpu::Buffer,
    counts_back: wgpu::Buffer,
    tools_group: wgpu::BindGroup,
}

/// How long the transport kernel takes to compile on the renderer's card
/// with nothing cached: its source salted (see `transport_pipeline`), built
/// against the renderer's own layout. For keeping the kernel's size in check.
pub fn cold_compile_time(renderer: &GpuRenderer, salt: u32) -> std::time::Duration {
    cold_compile_time_of(renderer, salt, KernelFeatures::ALL)
}

/// [`cold_compile_time`] of the kernel with the parts `kernel` keeps.
pub fn cold_compile_time_of(renderer: &GpuRenderer, salt: u32, kernel: KernelFeatures) -> std::time::Duration {
    let started = std::time::Instant::now();
    let _pipeline = transport_pipeline(&renderer.gpu.device, &renderer.layout, Some(salt), kernel);
    renderer.gpu.wait();
    started.elapsed()
}

/// How long the kernel with the parts `kernel` keeps takes to build, its
/// source unsalted: from the driver's cache where it has compiled it
/// before.
pub fn compile_time_of(renderer: &GpuRenderer, kernel: KernelFeatures) -> std::time::Duration {
    let started = std::time::Instant::now();
    let _pipeline = transport_pipeline(&renderer.gpu.device, &renderer.layout, None, kernel);
    renderer.gpu.wait();
    started.elapsed()
}

/// [`cold_compile_time`] of the kernel's source as `edit` leaves it: what a
/// part of the kernel costs to compile, measured by leaving it out.
pub fn cold_compile_time_edited(renderer: &GpuRenderer, salt: u32, edit: &dyn Fn(String) -> String) -> std::time::Duration {
    cold_compile_time_edited_of(renderer, salt, edit, KernelFeatures::ALL)
}

/// [`cold_compile_time_edited`] of the kernel with the parts `kernel` keeps.
pub fn cold_compile_time_edited_of(renderer: &GpuRenderer, salt: u32, edit: &dyn Fn(String) -> String, kernel: KernelFeatures) -> std::time::Duration {
    let source = edit(kernel_source(&renderer.gpu.device, kernel));
    let started = std::time::Instant::now();
    let _pipeline = transport_pipeline_of(&renderer.gpu.device, &renderer.layout, Some(salt), source, kernel);
    renderer.gpu.wait();
    started.elapsed()
}

fn entry(binding: u32, ty: wgpu::BindingType) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::COMPUTE, ty, count: None }
}

fn storage(read_only: bool) -> wgpu::BindingType {
    wgpu::BindingType::Buffer {
        ty: wgpu::BufferBindingType::Storage { read_only },
        has_dynamic_offset: false,
        min_binding_size: None,
    }
}

impl GpuRenderer {
    /// Upload `scene` to `gpu`, a device for rendering, with the
    /// kernel built for the parts the scene reaches (`crate::variants`);
    /// `TEQUILA_GPU_KERNEL=full` builds the whole kernel instead.
    pub fn new(gpu: GpuDevice, scene: &SceneSnapshot) -> GpuRenderer {
        let full = std::env::var("TEQUILA_GPU_KERNEL").is_ok_and(|v| v.eq_ignore_ascii_case("full"));
        GpuRenderer::with_kernel(gpu, scene, full.then_some(KernelFeatures::ALL))
    }

    /// [`GpuRenderer::new`] with the kernel built for the parts `kernel`
    /// keeps, the scene's own where `None`. A kernel that leaves out a part
    /// the scene reaches would not give its picture, and is widened to it.
    pub fn with_kernel(gpu: GpuDevice, scene: &SceneSnapshot, kernel: Option<KernelFeatures>) -> GpuRenderer {
        GpuRenderer::upload(gpu, scene, KernelChoice::Parts(kernel))
    }

    /// [`GpuRenderer::new`] with its kernel built through what this machine
    /// keeps in `cache` (see [`KernelCache`]): the first picture waits on a
    /// cold compile only where the machine has never built the kernel, and
    /// then on the scene's own variant, the smallest there is.
    pub fn with_cache(gpu: GpuDevice, scene: &SceneSnapshot, cache: &KernelCache) -> GpuRenderer {
        GpuRenderer::upload(gpu, scene, KernelChoice::Kept(cache))
    }

    /// [`GpuRenderer::with_cache`] for a scene that came of an edit of the
    /// one `before` renders, which gives up what the edit left as it was -
    /// the shapes, the sky, the pictures, and the kernel where the scene
    /// reaches the same parts of it - and lets go of the rest before
    /// anything takes its place. `gpu` may be another card than `before`'s:
    /// then nothing of it is taken.
    pub fn after(before: GpuRenderer, gpu: GpuDevice, scene: &SceneSnapshot, cache: &KernelCache) -> GpuRenderer {
        let before = (before.gpu.device == gpu.device && !gpu.is_lost()).then(|| before.gives_up());
        GpuRenderer::upload_after(gpu, scene, KernelChoice::Kept(cache), before)
    }

    /// The renderer for `scene`, which came of an edit of the one this
    /// renders, in the few milliseconds the edit's own records take
    /// (`docs/07` R4.3): the materials and their programs, the lamps, where
    /// the parts are, how the sky is turned. Its picture is a new
    /// renderer's. Handed back as it was where the edit takes more than
    /// that - a shape, a sky or a picture to upload, a kernel to build - or
    /// where the card does not run a material's program:
    /// [`GpuRenderer::after`] then takes what it can, off the thread that
    /// draws.
    #[allow(clippy::result_large_err)]
    pub fn edited(self, scene: &SceneSnapshot, cache: &KernelCache) -> Result<GpuRenderer, GpuRenderer> {
        if self.gpu.is_lost() || self.split_only || !self.scene.shapes.hold(scene) || !self.environment.holds(&scene.environment, &scene.background) || !self.pictures.hold(scene) {
            return Err(self);
        }
        let records = Records::of(scene, self.pictures.lowered(scene), &self.scene.shapes.mesh_records);
        if !records.refused.is_empty() || !self.has_kernel_for(records.features) {
            return Err(self);
        }
        let gpu = self.gpu.clone();
        let mut kept = self.gives_up();
        kept.environment.turn(&scene.environment);
        Ok(GpuRenderer::assembled(gpu, scene, records, KernelChoice::Kept(cache), kept, Unbuilt::default()))
    }

    /// Whether a scene reaching `features` renders with a kernel there is:
    /// this one's own, whatever it is waiting for, where they are the same;
    /// one built on the device; or this one's where it keeps them all.
    fn has_kernel_for(&self, features: KernelFeatures) -> bool {
        features == self.features || self.gpu.kept.kernel(features).is_some() || (self.pipeline_now().is_some() && self.kernel_now().contains(features))
    }

    /// The bytes of the card's memory the scene holds there: its shapes and
    /// their structures, its sky and its pictures.
    pub fn held(&self) -> u64 {
        self.scene.shapes.bytes() + self.environment.bytes() + self.pictures.texels.size() + self.pictures.header.size()
    }

    /// What the renderer of an edited scene takes over.
    fn gives_up(self) -> Before {
        Before {
            shapes: self.scene.shapes,
            environment: self.environment,
            pictures: self.pictures,
            carried: Carried {
                kernels: (!self.split_only).then_some((self.features, (self.kernel, self.pipeline, self.split, self.aside))),
                widened: self.widened,
                split_widened: self.split_widened,
                lane_tools: self.lane_tools,
                settle_tools: self.settle_tools,
                lane_buffers: self.lane_buffers,
                said_floor_limits: self.said_floor_limits.into_inner(),
                // The pace as the scene before had it, but for a scene that
                // may cost many times as much, as a part made of skin does:
                // Windows resets a card whose dispatch takes two seconds,
                // and each is timed and the next twice it at the most.
                dispatch_work: (self.dispatch_work.into_inner() / 8).max(first_dispatch_work(&self.gpu)),
            },
        }
    }

    fn upload(gpu: GpuDevice, scene: &SceneSnapshot, choice: KernelChoice) -> GpuRenderer {
        GpuRenderer::upload_after(gpu, scene, choice, None)
    }

    fn upload_after(gpu: GpuDevice, scene: &SceneSnapshot, choice: KernelChoice, before: Option<Before>) -> GpuRenderer {
        let device = &gpu.device;
        let (shapes, environment, pictures, carried) = match before {
            Some(Before { shapes, environment, pictures, carried }) => (Some(shapes), Some(environment), Some(pictures), carried),
            None => (None, None, None, Carried { dispatch_work: first_dispatch_work(&gpu), ..Carried::default() }),
        };
        // What the edit changed goes before what takes its place comes.
        let environment = environment.filter(|e| e.holds(&scene.environment, &scene.background));
        let pictures = pictures.filter(|p| p.hold(scene));
        let (shapes, unbuilt) = Shapes::upload(device, scene, shapes);
        let environment = GpuEnvironment::upload_after(device, &scene.environment, &scene.background, environment);
        let pictures = pictures.unwrap_or_else(|| GpuPictures::upload(device, scene));
        // The materials as data: a material with a program has the constants
        // its graph folded to (`CompiledGraph::constants`), which the
        // program's driven parameters are written over at each point. One
        // the card's stack cannot render yet (skin, scattering)
        // renders as its opaque part, and says so; one whose program the
        // card cannot run renders as its constants, and says why.
        let records = Records::of(scene, pictures.lowered(scene), &shapes.mesh_records);
        for (index, refusal) in &records.refused {
            eprintln!("  material {index} renders as its constants on the graphics card for now: {refusal} (docs/07 R3)");
        }
        if records.unsupported > 0 {
            eprintln!(
                "  {} material(s) render on the graphics card for now otherwise than on the processor (docs/07 R3)",
                records.unsupported
            );
        }
        GpuRenderer::assembled(gpu, scene, records, choice, Before { shapes, environment, pictures, carried }, unbuilt)
    }

    /// The renderer of `scene`, its shapes, sky and pictures on the card
    /// (`on_card`), its records written there and its kernel chosen.
    fn assembled(gpu: GpuDevice, scene: &SceneSnapshot, records: Records, choice: KernelChoice, on_card: Before, unbuilt: Unbuilt) -> GpuRenderer {
        let device = &gpu.device;
        let layouts = gpu.kept.layouts(device);
        let tables = layouts.tables.clone();
        let Before { shapes, environment, pictures, carried } = on_card;
        let Carried { kernels, widened, split_widened, lane_tools, settle_tools, lane_buffers, said_floor_limits, dispatch_work } = carried;
        let uploaded = GpuScene::place(device, &gpu.queue, scene, records.placed, shapes, unbuilt);
        let shadow_far = scene.bounds().bounding_radius().max(1.0) * 1e4;
        let init = |label: &str, contents: &[u8]| {
            wgpu::util::DeviceExt::create_buffer_init(device, &wgpu::util::BufferInitDescriptor { label: Some(label), contents, usage: wgpu::BufferUsages::STORAGE })
        };
        let lights = GpuLights::upload(device, &records.lights);
        let materials = init("materials", bytemuck::cast_slice(&records.materials));
        let program_words = init("program words", bytemuck::cast_slice(&records.programs.words));
        let program_constants = init("program constants", bytemuck::cast_slice(&records.programs.constants));
        let program_headers = init("programs", bytemuck::cast_slice(&records.programs.headers));
        let has_emitters = !records.emitters.is_empty();
        let emitter_nodes = if has_emitters { records.emitters.nodes } else { vec![crate::emitters::GpuEmitterNode::default()] };
        let emitter_leaves = if records.emitters.leaves.is_empty() { vec![crate::emitters::EMITTER_NONE] } else { records.emitters.leaves };
        let emitter_nodes = init("emitter nodes", bytemuck::cast_slice(&emitter_nodes));
        let emitter_leaves = init("emitter leaves", bytemuck::cast_slice(&emitter_leaves));
        let Layouts { scene_layout, environment_layout, frame_layout, layout, split_frame_layout, split_layout, .. } = layouts.clone();
        let started = std::time::Instant::now();
        let (kernel, pipeline, split, aside) = match choice {
            KernelChoice::Parts(kernel) => {
                let kernel = kernel.map_or(records.features, |k| k | records.features);
                (kernel, Some(transport_pipeline(device, &layout, None, kernel)), None, None)
            }
            KernelChoice::Kept(cache) => kernels
                .and_then(|kernels| kernels_after(kernels, &gpu.kept, device, &layout, records.features, cache, !crate::check::tried(&gpu)))
                .unwrap_or_else(|| kept_kernel(&gpu.kept, device, &layout, &split_layout, Whole::on(&gpu), records.features, cache)),
        };
        let kernel_seconds = started.elapsed().as_secs_f64();
        let scene_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene"),
            layout: &scene_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uploaded.met_by_rays() },
                wgpu::BindGroupEntry { binding: 1, resource: uploaded.shapes.positions.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: uploaded.shapes.normals.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: uploaded.shapes.indices.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: uploaded.shapes.meshes.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 5, resource: uploaded.instances.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 6, resource: materials.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 7, resource: uploaded.catchers.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 8, resource: lights.lights.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 9, resource: lights.nodes.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 10, resource: lights.links.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 11, resource: program_words.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 12, resource: program_constants.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 13, resource: program_headers.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 14, resource: uploaded.shapes.uvs.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 15, resource: uploaded.shapes.tangents.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 16, resource: pictures.texels.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 17, resource: pictures.header.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 18, resource: emitter_nodes.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 19, resource: emitter_leaves.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 20, resource: uploaded.shapes.attributes.as_entire_binding() },
            ],
        });
        let environment_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("environment"),
            layout: &environment_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: environment.image.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: environment.camera_image.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: environment.words.as_entire_binding() },
            ],
        });
        let lane_words = {
            let source = crate::shader::split_source("transport");
            (crate::lanes::state_words(&source), crate::lanes::mailbox_words(&source))
        };
        GpuRenderer {
            gpu,
            accumulate_on_card: true,
            tables,
            scene: uploaded,
            environment,
            shadow_far,
            materials,
            programs: [program_words, program_constants, program_headers],
            pictures,
            pipeline,
            layout,
            split_layout,
            split_frame_layout,
            scene_group,
            environment_group,
            frame_layout,
            floor_scene: FloorScene::of(scene),
            said_floor_limits: std::sync::atomic::AtomicBool::new(said_floor_limits),
            dispatch_work: std::sync::atomic::AtomicU64::new(dispatch_work),
            dispatch_seconds: std::sync::atomic::AtomicU64::new(f64::INFINITY.to_bits()),
            lights,
            lamp_scene: LampScene::of(scene),
            glass_scene: records.glass_scene,
            texture_limits: crate::textures::texture_limits(scene, &IntegratorConfig::default()),
            scene_layout,
            spectral_late: std::sync::OnceLock::new(),
            emitters: [emitter_nodes, emitter_leaves],
            has_emitters,
            cut_programs: records.cut_programs,
            bevels: records.materials.iter().any(|r| r.edge_radius > 0.0),
            part_limits: part_limits(scene, &IntegratorConfig::default()),
            photon_scene: scene.clone(),
            photon_plan: std::sync::OnceLock::new(),
            features: records.features,
            kernel,
            kernel_seconds,
            aside,
            split,
            split_only: false,
            split_widened,
            lane_tools,
            settle_tools,
            lane_buffers,
            lane_words,
            background_flags: records.background_flags,
            dome: scene.environment.dome(),
            cutters: records.cutters,
            widened,
            background: match &scene.background {
                Background::Color(c) => [c.r, c.g, c.b],
                _ => [0.0; 3],
            },
            ground_height: scene.ground_height().unwrap_or(NO_GROUND),
        }
    }

    /// The parts of the kernel the next pass renders with: the variant built
    /// aside once it is ready, else the one built first.
    pub fn kernel_now(&self) -> KernelFeatures {
        match &self.aside {
            Some(aside) if aside.take_up && aside.ready.get().is_some() => aside.kernel,
            _ => self.kernel,
        }
    }

    /// Whether the next pass of this renderer and of `other` render with
    /// the one kernel, built once (`CardKept`), not two built alike.
    #[doc(hidden)]
    pub fn shares_kernel_with(&self, other: &GpuRenderer) -> bool {
        matches!((self.pipeline_now(), other.pipeline_now()), (Some(a), Some(b)) if a == b)
    }

    /// Wait for a kernel being built aside, if one is.
    pub fn wait_for_aside(&self) {
        if let Some(aside) = &self.aside {
            let thread = aside.thread.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take();
            if let Some(thread) = thread {
                let _ = thread.join();
            }
        }
    }

    /// The parts of the kernel a frame of `settings` at `width` by `height`
    /// reaches through its camera and film ([`KernelFeatures::of_frame`]).
    pub fn frame_features(&self, settings: &FrameSettings, width: usize, height: usize) -> KernelFeatures {
        let params = self.params(settings, width, height, 0, 1);
        KernelFeatures::of_frame(params.camera_flags) | if params.mode & MODE_SPECTRAL != 0 { KernelFeatures::SPECTRAL } else { KernelFeatures::NONE }
    }

    /// Whether a frame under `config` traces wavelengths (the scene's
    /// SpectralMode resolved, as the processor resolves it): where the
    /// spectral tables are on the card, which they are wherever the scene
    /// disperses light.
    fn spectral(&self, config: &IntegratorConfig) -> bool {
        use tequila_render_core::settings::SpectralMode;
        let wanted = match config.spectral {
            SpectralMode::Auto => self.glass_scene.dispersion,
            SpectralMode::On => true,
            SpectralMode::Off => false,
        };
        wanted
    }

    /// The scene's bind group a frame under `config` renders with: the
    /// scene's own, or where it traces wavelengths in a scene that
    /// disperses no light, the one with the spectral tables.
    fn scene_group_for(&self, config: &IntegratorConfig) -> &wgpu::BindGroup {
        if self.pictures.spectral_base == 0 && self.spectral(config) {
            &self.late_spectral().0
        } else {
            &self.scene_group
        }
    }

    /// The scene's bind group with the spectral tables added at the end of
    /// a copy of the pictures' texels, and where they start: for a frame
    /// that traces wavelengths (SpectralMode On) in a scene that disperses
    /// no light, whose tables were not uploaded with it. Built once.
    fn late_spectral(&self) -> &(wgpu::BindGroup, u32) {
        self.spectral_late.get_or_init(|| {
            let device = &self.gpu.device;
            let old = &self.pictures.texels;
            let tables = spectral_tables();
            let texels = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("texture texels and the spectral tables"),
                size: old.size() + tables.len() as u64 * 4,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("spectral tables") });
            encoder.copy_buffer_to_buffer(old, 0, &texels, 0, old.size());
            self.gpu.queue.submit(Some(encoder.finish()));
            self.gpu.queue.write_buffer(&texels, old.size(), bytemuck::cast_slice(&tables));
            let s = &self.scene;
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("scene, with the spectral tables"),
                layout: &self.scene_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: s.met_by_rays() },
                    wgpu::BindGroupEntry { binding: 1, resource: s.shapes.positions.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 2, resource: s.shapes.normals.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 3, resource: s.shapes.indices.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 4, resource: s.shapes.meshes.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 5, resource: s.instances.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 6, resource: self.materials.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 7, resource: s.catchers.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 8, resource: self.lights.lights.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 9, resource: self.lights.nodes.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 10, resource: self.lights.links.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 11, resource: self.programs[0].as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 12, resource: self.programs[1].as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 13, resource: self.programs[2].as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 14, resource: s.shapes.uvs.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 15, resource: s.shapes.tangents.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 16, resource: texels.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 17, resource: self.pictures.header.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 18, resource: self.emitters[0].as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 19, resource: self.emitters[1].as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 20, resource: s.shapes.attributes.as_entire_binding() },
                ],
            });
            (group, (old.size() / 4) as u32)
        })
    }

    /// The pipeline a pass that reaches the frame's parts `frame` renders
    /// with: the one it has, where that keeps them; else that kernel widened
    /// to them, built the first time a frame asks and kept.
    fn pipeline_for(&self, frame: KernelFeatures) -> wgpu::ComputePipeline {
        let kernel = self.kernel_now();
        if kernel.contains(frame) {
            return self.pipeline_now().expect("the kernel as one pipeline is built").clone();
        }
        let wide = kernel | frame;
        let mut widened = self.widened.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((_, pipeline)) = widened.iter().find(|(k, _)| *k == wide) {
            return pipeline.clone();
        }
        // Built on this device already, by another renderer.
        let pipeline = match self.gpu.kept.kernel(wide) {
            Some(pipeline) => pipeline,
            None => {
                let pipeline = transport_pipeline(&self.gpu.device, &self.layout, None, wide);
                self.gpu.kept.keep(wide, &pipeline);
                pipeline
            }
        };
        widened.push((wide, pipeline.clone()));
        pipeline
    }

    /// The parts of the kernel that keeps a render's passes, for a frame
    /// that reaches `frame`'s: the scene's own and those, whatever kernel
    /// the picture alone would be drawn with.
    pub fn passes_kernel(&self, frame: KernelFeatures) -> KernelFeatures {
        self.features | frame
    }

    /// That kernel, built where this device has not built it yet, through
    /// what `cache` keeps of it. A pass that keeps passes builds it where it
    /// must; built before, no pass waits.
    pub fn build_passes(&self, settings: &FrameSettings, width: usize, height: usize, cache: &KernelCache) {
        self.passes_pipeline(self.frame_features(settings, width, height), Some(cache));
    }

    fn passes_pipeline(&self, frame: KernelFeatures, cache: Option<&KernelCache>) -> wgpu::ComputePipeline {
        let kernel = self.passes_kernel(frame);
        let mut kept = self.gpu.kept.with_passes.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((_, pipeline)) = kept.as_ref().filter(|(k, _)| *k == kernel) {
            return pipeline.clone();
        }
        let device = &self.gpu.device;
        let stored = cache.and_then(|cache| cache.pipeline_cache_of(device, kernel, crate::variants::WITH_PASSES));
        let salt = cache.and_then(|_| crate::variants::cold_salt());
        let pipeline = build_pipeline(device, &self.split_layout, salt, crate::shader::passes_source("transport"), kernel, stored.as_ref());
        if let Some(cache) = cache {
            cache.keep_of(kernel, crate::variants::WITH_PASSES, stored.as_ref());
        }
        *kept = Some((kernel, pipeline.clone()));
        pipeline
    }

    /// What the scene's caustic photons start from, where anything focuses
    /// light and `config` asks for them.
    fn photon_plan(&self, config: &IntegratorConfig) -> Option<&PhotonPlan> {
        config.photon_caustics().then(|| self.photon_plan.get_or_init(|| PhotonPlan::of(&self.photon_scene)).as_ref()).flatten()
    }

    /// Whether a frame under `config` is drawn by the kernel that reads
    /// photons: where there are any, and where the light the product sends
    /// onto the floor leaves out what focuses it, as that kernel does
    /// (`photon_map.wgsl`'s `throws_light`).
    fn reads_photons(&self, config: &IntegratorConfig) -> bool {
        let throws = |m: &tequila_materials::openpbr::Material| m.specular_roughness <= 0.3 && (m.transmission_weight > 0.5 || m.base_metalness > 0.5);
        config.photon_caustics()
            && (self.photon_plan(config).is_some() || (self.features.contains(KernelFeatures::PRODUCT_LIGHT) && self.photon_scene.materials.iter().any(throws)))
    }

    /// The parts of the kernel a frame of `settings` at `width` by `height`
    /// is drawn with, and which of its stages that is to [`KernelCache`]: as
    /// one pipeline, or the one for a render's passes, for photons, for both.
    pub fn kernel_of(&self, settings: &FrameSettings, width: usize, height: usize, passes: bool) -> (KernelFeatures, u32) {
        let frame = self.frame_features(settings, width, height);
        match (self.reads_photons(&settings.config), passes) {
            (true, true) => (self.features | frame, WITH_PHOTONS_AND_PASSES),
            (true, false) => (self.features | frame, WITH_PHOTONS),
            (false, true) => (self.passes_kernel(frame), WITH_PASSES),
            (false, false) => (self.kernel_now() | frame, 0),
        }
    }

    /// The kernels a frame of `settings` that reads caustic photons needs,
    /// with a render's passes or without, where this device has not built
    /// them yet; none where it reads none or has them. A pass builds them
    /// where it must; built before, no pass waits.
    pub fn photons_to_build(&self, settings: &FrameSettings, width: usize, height: usize, passes: bool) -> Option<PhotonKernels> {
        if !self.reads_photons(&settings.config) {
            return None;
        }
        let (kernel, stage) = self.kernel_of(settings, width, height, passes);
        let mut kernels = self.photon_kernels(kernel);
        kernels.stages.push(stage);
        if self.photon_plan(&settings.config).is_some() {
            kernels.stages.push(TRACING_PHOTONS);
        }
        kernels.stages.retain(|&stage| kernels.gpu.kept.photon_kernel(kernel, stage).is_none());
        (!kernels.stages.is_empty()).then_some(kernels)
    }

    /// For differential tests (`tests/caustics.rs`): the photons a frame of
    /// `settings` at `width` by `height` has in its pass `pass`, as the card
    /// traced them - the place, the normal, the way back and the power of
    /// each, none for one that landed nowhere - before they are put in
    /// order. None where the scene throws none.
    pub fn photons_traced(&self, settings: &FrameSettings, (width, height): (usize, usize), pass: u32) -> Option<Vec<Option<[tequila_core::math::Vec3; 4]>>> {
        use tequila_core::math::vec3;
        let plan = self.photon_plan(&settings.config)?;
        let device = &self.gpu.device;
        let room = Photons::room(plan, 16, width * height);
        let buffer = |label, size, usage| device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size, usage, mapped_at_creation: false });
        let samples = buffer("photons", room.bytes(), wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST);
        let pixel = buffer("a pixel", std::mem::size_of::<PixelSums>() as u64, wgpu::BufferUsages::STORAGE);
        let uniform = buffer("frame", std::mem::size_of::<FrameParams>() as u64, wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST);
        let tools = self.gpu.kept.photon_grid.get_or_init(|| GridTools::new(device));
        let photons = Photons::new(device, &self.gpu.queue, tools, plan, room, &samples);
        let mut params = self.params(settings, width, height, 0, 1);
        photons.tell(&mut params, pass);
        params.photon_to = photons.total();
        self.gpu.queue.write_buffer(&uniform, 0, bytemuck::bytes_of(&params));
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("frame, photons"),
            layout: &self.frame_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: samples.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: pixel.as_entire_binding() },
            ],
        });
        let (first, bytes) = photons.raw();
        let back = buffer("photons back", bytes, wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST);
        let pipeline = self.photon_kernels(self.features | self.frame_features(settings, width, height)).get(TRACING_PHOTONS, None);
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("photons") });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("photons"), timestamp_writes: None });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, self.scene_group_for(&settings.config), &[]);
            pass.set_bind_group(1, &self.tables.bind_group, &[]);
            pass.set_bind_group(2, &self.environment_group, &[]);
            pass.set_bind_group(3, &group, &[]);
            pass.dispatch_workgroups(photons.total().div_ceil(PHOTON_GROUP), 1, 1);
        }
        encoder.copy_buffer_to_buffer(&samples, first, &back, 0, bytes);
        self.gpu.queue.submit(Some(encoder.finish()));
        back.slice(..).map_async(wgpu::MapMode::Read, |r| r.expect("the photons map"));
        self.gpu.wait();
        let view = back.slice(..).get_mapped_range().expect("the photons are mapped");
        Some(
            bytemuck::cast_slice::<u8, [f32; 12]>(&view[..])
                .iter()
                .map(|p| (p[8] >= 0.0).then(|| [vec3(p[0], p[1], p[2]), vec3(p[3], p[4], p[5]), vec3(p[6], p[7], p[11]), vec3(p[8], p[9], p[10])]))
                .collect(),
        )
    }

    fn photon_kernels(&self, kernel: KernelFeatures) -> PhotonKernels {
        PhotonKernels { gpu: self.gpu.clone(), layout: self.layout.clone(), split_layout: self.split_layout.clone(), kernel, stages: Vec::new() }
    }

    /// The passes `kept` holds beside `framebuffer`'s sums, brought back
    /// into `into` in place of what it held, where the frame's window lies
    /// in it; and the depths into `framebuffer`, which must hold the sums
    /// themselves already (a pass that read them back, and none since).
    pub fn bring_passes(&self, kept: &KeptPixels, framebuffer: &mut Framebuffer, into: &mut AovBuffers) {
        let (Some(asked), Some(held)) = (&kept.passes, &kept.held) else { return };
        let Some(buffer) = held.passes.as_ref().filter(|_| !held.stale) else { return };
        assert!((framebuffer.width, framebuffer.height) == (held.width, held.height), "the passes are another frame's");
        assert!(framebuffer.max_samples() == held.samples, "the passes hold samples the picture was not given");
        let at = kept.window.map_or((0, 0), |w| (w.x, w.y));
        asked.bring(&self.gpu, buffer, framebuffer, into, at);
        self.check_device();
    }

    /// Render with the transport split into its pipelines (`docs/07` D5,
    /// [`SplitKernel`]), built now for the parts the kernel keeps, or with
    /// the whole kernel again: the same picture either way.
    pub fn set_split(&mut self, on: bool) {
        let kernel = self.kernel_now();
        if on && self.split.as_ref().is_some_and(|(k, _)| *k == kernel) {
            self.split_only = true;
            return;
        }
        self.split = on.then(|| (kernel, split_pipelines(&self.gpu.device, &self.split_layout, None, &crate::shader::split_source("transport"), kernel)));
        self.split_only = on;
        self.split_widened.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clear();
    }

    /// [`GpuRenderer::set_split`] with the kernel's source as `edit` leaves
    /// it, and the parts `kernel` keeps widened to the scene's.
    #[doc(hidden)]
    pub fn set_split_edited(&mut self, kernel: KernelFeatures, edit: &dyn Fn(String) -> String) {
        let kernel = kernel | self.features;
        self.split = Some((kernel, split_pipelines(&self.gpu.device, &self.split_layout, None, &edit(crate::shader::split_source("transport")), kernel)));
        self.split_only = true;
        self.split_widened.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clear();
    }

    /// Whether the next pass renders split.
    pub fn is_split(&self) -> bool {
        self.renders_split()
    }

    /// The split kernel a pass reaching the frame's parts `frame` renders
    /// with: [`GpuRenderer::pipeline_for`]'s, split.
    fn split_for(&self, frame: KernelFeatures) -> SplitKernel {
        let (kernel, split) = self.split.as_ref().expect("the renderer is split");
        if kernel.contains(frame) {
            return split.clone();
        }
        let wide = *kernel | frame;
        let mut widened = self.split_widened.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((_, split)) = widened.iter().find(|(k, _)| *k == wide) {
            return split.clone();
        }
        let split = split_pipelines(&self.gpu.device, &self.split_layout, None, &crate::shader::split_source("transport"), wide);
        widened.push((wide, split.clone()));
        split
    }

    /// The split's lanes for a frame of `pixels`: as many as the frame has,
    /// or as [`LANE_BUDGET`] and the card's largest binding hold.
    fn lane_buffers(&self, pixels: usize) -> LaneBuffers {
        let device = &self.gpu.device;
        let stride = 4 + self.lane_words.0 + self.lane_words.1;
        let per_lane = stride as u64 * 4;
        // On a card with little left, fewer lanes and more turns.
        let budget = crate::memory::free(&self.gpu).map_or(LANE_BUDGET, |free| (free / 2).clamp(crate::memory::FEWEST_LANES, LANE_BUDGET));
        let most = budget.min(device.limits().max_storage_buffer_binding_size as u64).min(device.limits().max_buffer_size) - 128;
        let capacity = (pixels as u64).min(most / per_lane).max(1) as u32;
        let mut kept = self.lane_buffers.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(buffers) = kept.as_ref() {
            if buffers.capacity >= capacity && buffers.stride == stride {
                return buffers.clone();
            }
        }
        let tools = self.lane_tools.get_or_init(|| LaneTools::new(device));
        let lanes = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("lanes"),
            size: 128 + capacity as u64 * per_lane,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let counts_back = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("lanes' counts back"),
            size: 128,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let tools_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("lanes"),
            layout: &tools.layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: lanes.as_entire_binding() }],
        });
        let buffers = LaneBuffers { capacity, stride, lanes, counts_back, tools_group };
        *kept = Some(buffers.clone());
        buffers
    }

    /// One dispatch of the frame's rows as `frame_group`'s parameters have
    /// them, `lanes` pixels, split: a lane for each pixel as far as the lanes
    /// go set out, waiting for the trace; then rounds of the programs, the
    /// trace and the shade, each over every lane and going on with those
    /// that wait for it, a lane done with a pixel taking the next, until no
    /// lane is still going.
    fn split_dispatch(&self, split: &SplitKernel, buffers: &LaneBuffers, scene_group: &wgpu::BindGroup, frame_group: &wgpu::BindGroup, lanes: u32) {
        let device = &self.gpu.device;
        let tools = self.lane_tools.get().expect("the lanes' tools are made with their buffers");
        // The counts: the capacity, the pixels, the next pixel, the lanes
        // set out - one a pixel, as far as they go - and those still going.
        let set_out = lanes.min(buffers.capacity);
        let mut counts = [0u32; 32];
        counts[0] = buffers.capacity;
        counts[2] = lanes;
        counts[3] = set_out;
        counts[4] = set_out;
        counts[5] = set_out;
        self.gpu.queue.write_buffer(&buffers.lanes, 0, bytemuck::cast_slice(&counts));
        let groups = set_out.div_ceil(64);
        let mut first = true;
        let traced = std::env::var_os("TEQUILA_SPLIT_TRACE").is_some().then(std::time::Instant::now);
        let mut submits = 0;
        let mut queued = 0;
        let mut rounds = 1u32;
        loop {
            submits += 1;
            queued += rounds;
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("transport split") });
            {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("transport split"), timestamp_writes: None });
                if first {
                    pass.set_pipeline(&tools.seed);
                    pass.set_bind_group(0, &buffers.tools_group, &[]);
                    pass.dispatch_workgroups(groups, 1, 1);
                    first = false;
                }
                pass.set_bind_group(0, scene_group, &[]);
                pass.set_bind_group(1, &self.tables.bind_group, &[]);
                pass.set_bind_group(2, &self.environment_group, &[]);
                pass.set_bind_group(3, frame_group, &[]);
                // Each round, every lane waiting for a pipeline goes on in
                // it: the programs, the trace, then the shade, so a segment
                // the trace takes to its vertex is shaded in the same round.
                for _ in 0..rounds {
                    for pipeline in [split.programs.as_ref(), Some(&split.trace), Some(&split.shade)].into_iter().flatten() {
                        pass.set_pipeline(pipeline);
                        pass.dispatch_workgroups(groups, 1, 1);
                    }
                }
            }
            encoder.copy_buffer_to_buffer(&buffers.lanes, 0, &buffers.counts_back, 0, 128);
            let begun = std::time::Instant::now();
            self.gpu.queue.submit(Some(encoder.finish()));
            buffers.counts_back.slice(..).map_async(wgpu::MapMode::Read, |r| {
                if let Err(why) = r {
                    eprintln!("  the split's lanes were not counted: {why}");
                }
            });
            self.gpu.wait();
            self.check_device();
            // The next submission's rounds, by this one's pace.
            let per_round = begun.elapsed().as_secs_f64() / rounds as f64;
            rounds = ((DISPATCH_SECONDS / per_round.max(1e-6)) as u32).clamp(1, (rounds * 2).min(SPLIT_ROUNDS_MOST));
            let going = {
                let view = buffers.counts_back.slice(..).get_mapped_range().expect("the lanes' counts are mapped");
                bytemuck::cast_slice::<u8, u32>(&view[..])[5]
            };
            buffers.counts_back.unmap();
            if going == 0 {
                break;
            }
        }
        if let Some(started) = traced {
            eprintln!("  split: {lanes} pixels, {set_out} lanes, {queued} rounds in {submits} submissions, {:.1} ms", started.elapsed().as_secs_f64() * 1e3);
        }
    }

    /// The kernel as one pipeline the next pass renders with: the one built
    /// aside once it is ready, else the one built first; none while the
    /// first build on a machine renders split.
    fn pipeline_now(&self) -> Option<&wgpu::ComputePipeline> {
        match &self.aside {
            Some(aside) if aside.take_up => aside.ready.get().or(self.pipeline.as_ref()),
            _ => self.pipeline.as_ref(),
        }
    }

    /// Whether the next pass renders split: always where it was asked to,
    /// else until the kernel as one pipeline is there.
    fn renders_split(&self) -> bool {
        self.split.is_some() && (self.split_only || self.pipeline_now().is_none())
    }

    /// Build the kernel again with the parts `kernel` keeps, widened to the
    /// parts the scene reaches, and render with it from the next pass: the
    /// same picture whichever it is.
    pub fn set_kernel(&mut self, kernel: KernelFeatures) {
        let kernel = kernel | self.features;
        self.wait_for_aside();
        self.aside = None;
        if kernel != self.kernel || self.pipeline.is_none() {
            self.pipeline = Some(transport_pipeline(&self.gpu.device, &self.layout, None, kernel));
            self.kernel = kernel;
        }
    }

    /// [`GpuRenderer::set_kernel`] with the kernel's source as `edit`
    /// leaves it: for finding what of a variant moves a picture.
    #[doc(hidden)]
    pub fn set_kernel_edited(&mut self, kernel: KernelFeatures, edit: &dyn Fn(String) -> String) {
        self.wait_for_aside();
        self.aside = None;
        self.kernel = kernel | self.features;
        self.pipeline = Some(transport_pipeline_of(&self.gpu.device, &self.layout, None, edit(kernel_source(&self.gpu.device, self.kernel)), self.kernel));
    }

    /// [`floor_limits`] of the scene this renders, under `config`.
    pub fn floor_limits(&self, config: &IntegratorConfig) -> Vec<&'static str> {
        self.floor_scene.limits(config)
    }

    /// [`crate::lights::lamp_limits`] of the scene this renders, under `config`.
    pub fn lamp_limits(&self, config: &IntegratorConfig) -> Vec<&'static str> {
        self.lamp_scene.limits(config)
    }

    /// [`glass_limits`] of the scene this renders, under `config`.
    pub fn glass_limits(&self, config: &IntegratorConfig) -> Vec<&'static str> {
        self.glass_scene.limits(config)
    }

    /// [`crate::textures::texture_limits`] of the scene this renders.
    pub fn texture_limits(&self, _config: &IntegratorConfig) -> Vec<&'static str> {
        self.texture_limits.clone()
    }

    /// [`part_limits`] of the scene this renders.
    pub fn part_limits(&self, _config: &IntegratorConfig) -> Vec<&'static str> {
        self.part_limits.clone()
    }

    fn params(&self, settings: &FrameSettings, width: usize, height: usize, sample_base: u32, samples: u32) -> FrameParams {
        let aspect = width as f32 / height as f32;
        // The frame's half-height and half-width as Camera::generate_ray
        // works them out: tan(fov / 2) for a lens, half the scale in scene
        // units for a parallel projection, unread for a 360-degree one.
        let (half_height, projection_flags, shift) = match settings.camera.projection {
            Projection::Orthographic { scale } => (scale * 0.5, CAMERA_ORTHOGRAPHIC, (0.0, 0.0)),
            Projection::Equirectangular => (0.0, CAMERA_EQUIRECTANGULAR, (0.0, 0.0)),
            Projection::Shift { shift_x, shift_y, .. } if shift_x != 0.0 || shift_y != 0.0 => {
                ((settings.camera.vertical_fov(aspect) * 0.5).tan(), CAMERA_SHIFT, (shift_x, shift_y))
            }
            Projection::Perspective { .. } | Projection::Shift { .. } => ((settings.camera.vertical_fov(aspect) * 0.5).tan(), 0, (0.0, 0.0)),
        };
        let m = settings.camera.camera_to_world.m;
        let (direct, indirect) = settings.clamps();
        let e = &self.environment.layout;
        // The thin lens, as Camera::generate_ray has it: an opening of this
        // radius (none for a pinhole, or a projection with no lens), round
        // or of `blades` (at least 3) turned by `rotation`.
        let lens_radius = settings.camera.aperture_radius(aspect);
        // Where in or around its pixel a sample goes (FilterSampler::place):
        // one pixel's box where its jitter falls, another box spread by its
        // width, a Gaussian or Blackman-Harris by its table.
        let filter = settings.config.pixel_filter.sampler();
        let mut filter_table = [[0.0f32; 4]; 256];
        let mut filter_last = 0.0;
        let filter_flags = match filter.table() {
            Some(table) => {
                assert_eq!(table.len(), 1025, "the filter's table has 1025 steps, as the card reads it");
                for (i, v) in table[..1024].iter().enumerate() {
                    filter_table[i / 4][i % 4] = *v;
                }
                filter_last = table[1024];
                CAMERA_FILTER_TABLE
            }
            None if filter.width() == 1.0 => 0,
            None => CAMERA_FILTER_BOX,
        };
        let (blades, rotation) = match settings.camera.aperture {
            tequila_render_core::camera::Aperture::Bladed { blades, rotation } => (blades.max(3), rotation),
            tequila_render_core::camera::Aperture::Circular => (0, 0.0),
        };
        FrameParams {
            camera_to_world: [m[0], m[1], m[2]],
            half_height,
            half_width: half_height * aspect,
            width: width as u32,
            height: height as u32,
            sample_base,
            samples,
            scene_seed: settings.scene_seed,
            max_bounces: settings.config.max_bounces,
            rr_start: settings.config.russian_roulette_start_bounce,
            clamp_direct: direct.unwrap_or(-1.0),
            clamp_indirect: indirect.unwrap_or(-1.0),
            shadow_far: self.shadow_far,
            env_rotation: e.rotation,
            env_inverse_rotation: e.inverse_rotation,
            env_width: e.width,
            env_height: e.height,
            env_tiles_x: e.tiles_x,
            env_tiles_y: e.tiles_y,
            env_intensity: e.intensity,
            env_weighted_sum: e.weighted_sum,
            env_infinite: e.infinite as u32,
            mode: if self.accumulate_on_card { MODE_ON_CARD } else { 0 }
                | if settings.reject_fireflies { MODE_REJECT } else { 0 }
                | if self.spectral(&settings.config) { MODE_SPECTRAL } else { 0 }
                | if self.spectral(&settings.config) && !settings.config.spectral_companions { MODE_ALONE } else { 0 },
            off_luminance: e.off_luminance,
            off_cdf: e.off_cdf,
            off_power: e.off_power,
            off_rows: e.off_rows,
            off_choice: e.off_choice,
            off_tile_column: e.off_tile_column,
            off_tile_row: e.off_tile_row,
            off_row_start: e.off_row_start,
            regularization_start: settings.config.regularization_start_bounce,
            regularization_roughness: settings.config.regularization_roughness,
            off_marginal: e.off_marginal,
            off_upward: e.off_upward,
            env_upward_sum: e.upward_sum,
            shadows: settings.config.shadows as u32,
            ground_illumination: settings.config.ground_illumination as u32,
            light_count: self.lights.count,
            light_hierarchy: self.lights.hierarchy as u32,
            lamp_flags: self.lamp_scene.flags(&settings.config),
            // As tequila-render-cpu's render_pass sets it: the pixel's angle
            // for this camera at this resolution, the default for a camera
            // with none.
            pixel_spread: if settings.camera.vertical_fov(aspect) > 0.0 {
                settings.camera.vertical_fov(aspect) / height as f32
            } else {
                tequila_render_core::settings::DEFAULT_PIXEL_SPREAD
            },
            max_transmission_bounces: settings.config.max_transmission_bounces,
            shadow_glass: match settings.config.shadow_glass() {
                ShadowGlass::Solid => GLASS_SOLID,
                ShadowGlass::Clear => GLASS_CLEAR,
                ShadowGlass::Unbent => GLASS_UNBENT,
            },
            glass_flags: self.glass_scene.flags()
                | if settings.config.light_source_materials { SCENE_LIGHT_MATERIALS } else { 0 }
                | if settings.config.light_source_materials && self.has_emitters { SCENE_EMITTERS } else { 0 }
                | if self.cut_programs { SCENE_CUT_PROGRAMS } else { 0 }
                | if self.bevels { SCENE_BEVEL } else { 0 }
                | self.background_flags,
            row_base: 0,
            row_stride: 1,
            background: self.background,
            plate_offset: e.plate_offset,
            plate_width: e.plate_width,
            plate_height: e.plate_height,
            camera_flags: projection_flags | filter_flags | if lens_radius > 0.0 { CAMERA_THIN_LENS | if blades > 0 { CAMERA_BLADED } else { 0 } } else { 0 },
            lens_radius,
            focus_distance: settings.camera.focus_distance,
            aperture_blades: blades,
            aperture_rotation: rotation,
            shift_x: shift.0,
            shift_y: shift.1,
            filter_width: filter.width(),
            filter_last,
            cutters: self.cutters,
            filter_table,
            dome_radius: self.dome.radius.unwrap_or(0.0),
            dome_height: self.dome.height,
            dome_flatten: self.dome.flatten as u32,
            spectral_base: if self.pictures.spectral_base != 0 || !self.spectral(&settings.config) { self.pictures.spectral_base } else { self.late_spectral().1 },
            list_base: 0,
            list_count: 0,
            window_x: 0,
            window_y: 0,
            film_width: width as u32,
            film_height: height as u32,
            glass_offset: e.glass_offset,
            ground_height: self.ground_height,
            photon_base: 0,
            photon_raw: 0,
            photon_sorted: 0,
            photon_starts: 0,
            photon_total: 0,
            photon_buckets: 0,
            photon_sources: 0,
            photon_targets: 0,
            photon_sky: 0,
            photon_pass: 0,
            photon_from: 0,
            photon_to: 0,
            photon_radius: 0.0,
            photon_cell: 0.0,
            photon_far: 0.0,
            photon_pad: 0,
        }
    }

    /// `samples` more samples into every pixel of `framebuffer`, as the
    /// processor's `render_pass` adds them with adaptive sampling not yet on:
    /// each pixel's next sample indices, accumulated in order (`docs/07` D7).
    /// Added up on the card, each pixel goes on from its own count, as the
    /// processor numbers a pixel's samples, where the pixels hold several -
    /// the processor's adaptive sampling stopped the settled ones early, or a
    /// pass of its was given up. Handed back to the processor
    /// ([`GpuRenderer::accumulate_on_card`] off), every pixel's samples are
    /// numbered on from the most any holds, so none draws a sample it holds
    /// already.
    pub fn render_pass(&self, framebuffer: &mut Framebuffer, settings: &FrameSettings, samples: u32) {
        self.pass(framebuffer, settings, samples, None, false);
    }

    /// [`GpuRenderer::render_pass`] with the processor's adaptive sampling
    /// (`docs/01` §4.4, `tequila_render_cpu::render_pass` with adaptive
    /// sampling on): every pixel still sampling is brought to the most any
    /// pixel holds and `samples` more, and pixels whose noise has fallen
    /// under the threshold (`IntegratorConfig::adaptive_sampling_threshold`;
    /// none at nought) settle and take no more. The card judges which have
    /// settled by `Framebuffer::update_adaptive_retirement`'s rule
    /// (`settle.wgsl`), at fixed counts ([`settle_after`]), so that the
    /// picture is the same however the samples are cut into passes; and
    /// catches up the pixels a noisy neighbour woke, as the processor does,
    /// before it goes on. Each pixel's `retired` comes back with its sums.
    /// The sums must be added up on the card.
    pub fn render_pass_settling(&self, framebuffer: &mut Framebuffer, settings: &FrameSettings, samples: u32) {
        self.pass(framebuffer, settings, samples, None, true);
    }

    /// [`GpuRenderer::render_pass`], or where `settle`
    /// [`GpuRenderer::render_pass_settling`], into the sums `kept` on the
    /// card for `framebuffer`'s frame (`docs/07` R4.6): taken from
    /// `framebuffer` only where `kept` does not hold them (the first pass, or
    /// one after [`KeptPixels::forget`]), and brought back into it only when
    /// `read_back`, else `framebuffer` is left as it was. The card adds the
    /// samples up ([`GpuRenderer::accumulate_on_card`]), and keeps which
    /// pixels have settled with them.
    pub fn render_pass_kept(&self, kept: &mut KeptPixels, framebuffer: &mut Framebuffer, settings: &FrameSettings, samples: u32, read_back: bool, settle: bool) {
        assert!(self.accumulate_on_card, "the sums are kept on the card only where it adds them up");
        self.pass(framebuffer, settings, samples, Some((kept, read_back)), settle);
    }

    fn pass(&self, framebuffer: &mut Framebuffer, settings: &FrameSettings, samples: u32, mut kept: Option<(&mut KeptPixels, bool)>, settle: bool) {
        assert!(
            !settings.config.floor_reflection_only,
            "the floor's reflection alone is the processor's (tequila-render-cpu's floor.rs); the card renders the whole picture"
        );
        if !self.said_floor_limits.swap(true, std::sync::atomic::Ordering::Relaxed) {
            for limit in self
                .floor_limits(&settings.config)
                .iter()
                .chain(&self.lamp_limits(&settings.config))
                .chain(&self.glass_limits(&settings.config))
                .chain(&self.texture_limits(&settings.config))
                .chain(&self.part_limits(&settings.config))
                .chain(&camera_limits(&settings.camera, &settings.config))
            {
                eprintln!("  on the graphics card for now, {limit} (docs/07 R3)");
            }
        }
        let (width, height) = (framebuffer.width, framebuffer.height);
        let pixels = width * height;
        let film = kept.as_ref().and_then(|(k, _)| k.window).unwrap_or(Window { x: 0, y: 0, width, height });
        assert!(film.x + width <= film.width && film.y + height <= film.height, "a window lies inside its frame");
        let device = &self.gpu.device;
        // Whether the sums kept on the card are this frame's, and the
        // buffers kept for one of its size.
        let sized = |held: &Held| held.width == width && held.height == height;
        let holds = kept.as_ref().and_then(|(k, _)| k.held.as_ref()).is_some_and(|held| sized(held) && !held.stale);
        let start = match kept.as_ref().and_then(|(k, _)| k.held.as_ref()).filter(|_| holds) {
            Some(held) => held.samples,
            None => framebuffer.max_samples(),
        };
        // Caustic photons: a fresh set for every sample, each read nearer
        // than the last, as the processor traces one for every pass.
        let plan = self.photon_plan(&settings.config);
        let batch = if plan.is_some() { 1 } else { SAMPLES_PER_DISPATCH.min(samples.max(1)) };
        let on_card = self.accumulate_on_card;
        assert!(!settle || on_card, "the card settles pixels only where it adds their samples up");
        let settling = settle && settings.config.adaptive_sampling_threshold > 0.0;
        // Each sample back, when the processor adds them up; settling, the
        // lists of pixels still sampling (`settle.wgsl`); else a word.
        let sample_bytes = if !on_card {
            (pixels * batch as usize * SAMPLE_VECTORS * 16) as u64
        } else if settling {
            list_bytes(width, height)
        } else {
            16
        };
        let room = plan.map(|plan| Photons::room(plan, sample_bytes, pixels));
        let output = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("samples"),
            size: room.map_or(sample_bytes, |room| room.bytes()),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let photons = plan.zip(room).map(|(plan, room)| {
            let tools = self.gpu.kept.photon_grid.get_or_init(|| GridTools::new(device));
            Photons::new(device, &self.gpu.queue, tools, plan, room, &output)
        });
        // The pixels' sums so far, when the card adds them up and does not
        // hold them already; else a pixel.
        let sums: Vec<PixelSums> = if on_card && holds {
            Vec::new()
        } else if on_card {
            framebuffer
                .pixels()
                .iter()
                .map(|p| {
                    let high = p.sum_squared_luminance as f32;
                    PixelSums {
                        sum: [p.sum.r, p.sum.g, p.sum.b, p.clamped_energy],
                        background: [p.background_sum.r, p.background_sum.g, p.background_sum.b, p.coverage_sum],
                        squares_high: high,
                        squares_low: (high as f64 - p.sum_squared_luminance) as f32,
                        samples: p.samples,
                        first_instance: p.first_instance,
                        albedo: [p.albedo_sum.r, p.albedo_sum.g, p.albedo_sum.b, if p.retired { 1.0 } else { 0.0 }],
                        normal: [p.normal_sum.x, p.normal_sum.y, p.normal_sum.z, 0.0],
                    }
                })
                .collect()
        } else {
            vec![PixelSums::default()]
        };
        let pixel_bytes = (if on_card { pixels } else { 1 } * std::mem::size_of::<PixelSums>()) as u64;
        // Kept, the buffers held for a frame of this size, made where there
        // are none; the sums written in where they are not there already.
        if let Some((kept, _)) = kept.as_mut() {
            if !kept.held.as_ref().is_some_and(sized) {
                let buffer = |label, usage| device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size: pixel_bytes, usage, mapped_at_creation: false });
                kept.held = Some(Held {
                    pixels: buffer("kept pixels", wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST),
                    readback: buffer("kept read back", wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST),
                    passes: kept.passes.as_ref().map(|asked| asked.room(&self.gpu, width, height)),
                    width,
                    height,
                    samples: start,
                    settled: 0,
                    stale: true,
                });
            }
            let held = kept.held.as_ref().expect("made above");
            if !holds {
                self.gpu.queue.write_buffer(&held.pixels, 0, bytemuck::cast_slice(&sums));
                if let (Some(asked), Some(buffer)) = (&kept.passes, &held.passes) {
                    assert!(start == 0, "a frame's passes are kept from its first sample on");
                    asked.empty(&self.gpu, buffer);
                }
            }
        }
        let passes = kept.as_ref().and_then(|(k, _)| k.held.as_ref()).and_then(|held| held.passes.clone());
        let made;
        let (pixel_buffer, readback) = match kept.as_ref().and_then(|(k, _)| k.held.as_ref()) {
            Some(held) => (&held.pixels, &held.readback),
            None => {
                made = (
                    wgpu::util::DeviceExt::create_buffer_init(
                        device,
                        &wgpu::util::BufferInitDescriptor {
                            label: Some("pixels"),
                            contents: bytemuck::cast_slice(&sums),
                            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                        },
                    ),
                    device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("read back"),
                        size: sample_bytes.max(pixel_bytes),
                        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    }),
                );
                (&made.0, &made.1)
            }
        };
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("frame"),
            size: std::mem::size_of::<FrameParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        // Taken up at the pass's start, so one pass is one kernel's; widened
        // to the parts this frame's camera reaches that it left out. Split,
        // the split's pipelines and the lanes they hand each other. A pass
        // that keeps passes has a kernel of its own, never split, with them
        // where the split has its lanes.
        let frame_parts = self.frame_features(settings, film.width, film.height);
        let reads_photons = self.reads_photons(&settings.config);
        let split = (passes.is_none() && !reads_photons && self.renders_split()).then(|| self.split_for(frame_parts));
        let lane_buffers = split.as_ref().map(|_| self.lane_buffers(pixels));
        let lanes = lane_buffers.as_ref().map(|b| b.lanes.clone());
        let mut frame_entries = vec![
            wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: output.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 2, resource: pixel_buffer.as_entire_binding() },
        ];
        let beside = passes.as_ref().or(lanes.as_ref());
        if let Some(beside) = beside {
            frame_entries.push(wgpu::BindGroupEntry { binding: 3, resource: beside.as_entire_binding() });
        }
        let frame_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("frame"),
            layout: if beside.is_some() { &self.split_frame_layout } else { &self.frame_layout },
            entries: &frame_entries,
        });
        // What traces a pass's photons, and its own frame's group: it keeps
        // no passes.
        let tracer = photons.as_ref().map(|_| {
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("frame, photons"), layout: &self.frame_layout, entries: &frame_entries[..3] });
            (self.photon_kernels(self.features | frame_parts).get(TRACING_PHOTONS, None), group)
        });
        let pipeline = &match split {
            Some(_) => None,
            None if reads_photons => Some(self.photon_kernels(self.features | frame_parts).get(if passes.is_some() { WITH_PHOTONS_AND_PASSES } else { WITH_PHOTONS }, None)),
            None if passes.is_some() => Some(self.passes_pipeline(frame_parts, None)),
            None => Some(self.pipeline_for(frame_parts)),
        };
        // The pass whose photons are on the card.
        let traced = std::cell::Cell::new(None);
        // The most a dispatch may do: every pixel, `batch` samples each.
        let most = pixels as u64 * batch as u64;
        // A round of dispatches, each pixel's samples as `sample_base` and
        // `count` say (FrameParams; frame.wgsl's next_sample), over the
        // `items`; timed for the card's pace where `paced` says how (the
        // whole frame or not), else drawn without a wait.
        let draw = |sample_base: u32, count: u32, items: Items, paced: Option<bool>| {
            let slices = match items {
                Items::Rows { stride } => stride,
                Items::Listed { len, per, .. } => len.div_ceil(per.max(1)),
            };
            for slice in 0..slices {
                let mut params = self.params(settings, film.width, film.height, sample_base, count);
                (params.width, params.height) = (width as u32, height as u32);
                (params.window_x, params.window_y) = (film.x as u32, film.y as u32);
                if let Some(photons) = &photons {
                    photons.tell(&mut params, traced.get().expect("a pass's photons are traced before it is drawn"));
                }
                let (drawn, blocks) = match items {
                    Items::Rows { stride } => {
                        let rows = (height - slice).div_ceil(stride);
                        params.row_base = slice as u32;
                        params.row_stride = stride as u32;
                        (width * rows, (width.div_ceil(8), rows.div_ceil(8)))
                    }
                    Items::Listed { first, len, per } => {
                        let drawn = per.min(len - slice * per);
                        params.mode |= MODE_LISTED;
                        params.list_base = (first + slice * per) as u32;
                        params.list_count = drawn as u32;
                        (drawn, (width.div_ceil(8), drawn.div_ceil(64 * width.div_ceil(8))))
                    }
                };
                self.gpu.queue.write_buffer(&uniform, 0, bytemuck::bytes_of(&params));
                if let (Some(split), Some(buffers)) = (&split, &lane_buffers) {
                    let begun = std::time::Instant::now();
                    self.split_dispatch(split, buffers, self.scene_group_for(&settings.config), &frame_group, drawn as u32);
                    self.check_device();
                    if paced.is_some() {
                        self.timed(drawn as u64 * count as u64, begun.elapsed().as_secs_f64(), most);
                    }
                    continue;
                }
                let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("transport") });
                {
                    let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("transport"), timestamp_writes: None });
                    pass.set_pipeline(pipeline.as_ref().expect("the kernel as one pipeline"));
                    pass.set_bind_group(0, self.scene_group_for(&settings.config), &[]);
                    pass.set_bind_group(1, &self.tables.bind_group, &[]);
                    pass.set_bind_group(2, &self.environment_group, &[]);
                    pass.set_bind_group(3, &frame_group, &[]);
                    pass.dispatch_workgroups(blocks.0 as u32, blocks.1 as u32, 1);
                }
                let begun = std::time::Instant::now();
                self.gpu.queue.submit(Some(encoder.finish()));
                // Timed while the pace is being found, and wherever a
                // dispatch came near its time; at full size and well inside
                // it, dispatches queue up without a wait between them.
                let last = f64::from_bits(self.dispatch_seconds.load(std::sync::atomic::Ordering::Relaxed));
                if paced.is_some_and(|part| !on_card || part || last > DISPATCH_SECONDS / 4.0) {
                    self.gpu.wait();
                    self.check_device();
                    self.timed(drawn as u64 * count as u64, begun.elapsed().as_secs_f64(), most);
                }
            }
        };
        // How many pixel samples a dispatch should draw, as the card's pace
        // so far says.
        let work = || self.dispatch_work.load(std::sync::atomic::Ordering::Relaxed).clamp(width as u64, most);
        // The photons of pass `number`, traced and put in order, where they
        // are not there already: cut, where the card is slow, as a frame is.
        let trace = |number: u32| {
            let (Some(photons), Some((pipeline, group))) = (&photons, &tracer) else { return };
            if traced.replace(Some(number)) == Some(number) {
                return;
            }
            let total = photons.total();
            let per = (work().min(total as u64) as u32).next_multiple_of(PHOTON_GROUP);
            let mut params = self.params(settings, film.width, film.height, 0, 1);
            photons.tell(&mut params, number);
            for from in (0..total).step_by(per as usize) {
                (params.photon_from, params.photon_to) = (from, (from + per).min(total));
                self.gpu.queue.write_buffer(&uniform, 0, bytemuck::bytes_of(&params));
                let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("photons") });
                {
                    let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("photons"), timestamp_writes: None });
                    pass.set_pipeline(pipeline);
                    pass.set_bind_group(0, self.scene_group_for(&settings.config), &[]);
                    pass.set_bind_group(1, &self.tables.bind_group, &[]);
                    pass.set_bind_group(2, &self.environment_group, &[]);
                    pass.set_bind_group(3, group, &[]);
                    pass.dispatch_workgroups((params.photon_to - from).div_ceil(PHOTON_GROUP), 1, 1);
                }
                if params.photon_to == total {
                    photons.sort(&self.gpu.queue, &mut encoder, number);
                }
                self.gpu.queue.submit(Some(encoder.finish()));
                if per < total {
                    self.gpu.wait();
                    self.check_device();
                }
            }
        };
        // Settling, the pixels still sampling that hold fewer than `level`
        // - woken by a noisy neighbour, or left behind by the processor -
        // brought to it from their list (`settle.wgsl`), CATCH_UP samples a
        // dispatch, so that none waits long on one pixel; `lagging` of them
        // to begin with.
        let catch_up = |level: u32, mut lagging: u32| {
            let mut rounds = 0;
            while lagging > 0 {
                let per = ((work() / CATCH_UP as u64) as usize).max(width);
                draw(level, CATCH_UP, Items::Listed { first: pixels, len: lagging as usize, per }, None);
                lagging = self.settle(pixel_buffer, &output, width, height, &settings.config, level, Settle::Lag).lagging;
                rounds += 1;
                assert!(rounds <= level / CATCH_UP + 2, "{lagging} pixels still short of {level} samples after {rounds} rounds");
            }
        };
        // Kept, how many pixels have settled, as last judged: to begin
        // with, as the card or the framebuffer holds them.
        let mut settled = match kept.as_ref().map(|(k, _)| k.held.as_ref().filter(|_| holds)) {
            Some(Some(held)) => held.settled,
            Some(None) => framebuffer.pixels().iter().filter(|p| p.retired).count(),
            None => 0,
        };
        // Settling, the pixels still sampling, listed.
        let mut live = pixels;
        if settling {
            let found = self.settle(pixel_buffer, &output, width, height, &settings.config, start, Settle::List);
            live = found.live as usize;
            trace(start);
            catch_up(start, found.lagging);
        }
        let end = start + samples;
        let mut done = start;
        while done < end {
            // Every pixel settled: none will wake, as nothing changes their
            // sums, and the pass is done.
            if live == 0 {
                break;
            }
            // As many samples and rows as the card does in DISPATCH_SECONDS:
            // up to `batch` samples of the whole frame, else one sample of
            // every `stride`-th row at a time; settling, of the pixels still
            // sampling, as many as that. Each pixel still takes its samples
            // in order, so the picture is the same however it is cut.
            // Settling, never past the next count at which pixels settle.
            let work = work();
            let settles = if settling { settle_after(done) } else { u32::MAX };
            let count = ((work / live as u64) as u32).clamp(1, batch.min(end - done)).min(settles - done);
            let items = if settling {
                // Split, never fewer than there are lanes for (below).
                let per = ((work / count as u64) as usize).max(width).max(lane_buffers.as_ref().map_or(0, |b| b.capacity as usize));
                Items::Listed { first: 0, len: live, per }
            } else {
                let rows = if count > 1 { height } else { ((work / width as u64) as usize).clamp(1, height) };
                // Split, never fewer rows than there are lanes for: a slice
                // waits for its longest path, a walk's thousands of steps,
                // and paced down by that wait it would leave most of the
                // card idle (its submissions are paced apart,
                // `split_dispatch`).
                let rows = lane_buffers.as_ref().map_or(rows, |b| rows.max(b.capacity as usize / width).clamp(1, height));
                Items::Rows { stride: height.div_ceil(rows) }
            };
            // Handed back, this dispatch's sample indices; added up on the
            // card, each pixel's own next, `count` of them, and settling
            // only up to the count the rest reach.
            let sample_base = if !on_card {
                done
            } else if settling {
                done + count
            } else {
                NO_SAMPLE
            };
            trace(done);
            draw(sample_base, count, items, Some(work < most));
            done += count;
            if settling && done == settles {
                let found = self.settle(pixel_buffer, &output, width, height, &settings.config, done, Settle::Judge);
                settled = found.settled as usize;
                live = found.live as usize;
                catch_up(done, found.lagging);
            }
            if on_card {
                continue;
            }
            let used = (pixels * count as usize * SAMPLE_VECTORS * 16) as u64;
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("read back") });
            encoder.copy_buffer_to_buffer(&output, 0, &readback, 0, used);
            self.gpu.queue.submit(Some(encoder.finish()));
            readback.slice(..used).map_async(wgpu::MapMode::Read, |r| {
                if let Err(why) = r {
                    eprintln!("  the card's samples did not come back: {why}");
                }
            });
            self.gpu.wait();
            self.check_device();
            {
                let view = readback.slice(..used).get_mapped_range().expect("the samples are mapped");
                let values: &[[f32; 4]] = bytemuck::cast_slice(&view[..]);
                let reject = settings.reject_fireflies;
                let spectral = self.spectral(&settings.config);
                for (index, pixel) in framebuffer.pixels_mut().iter_mut().enumerate() {
                    for i in 0..count as usize {
                        let at = (i * pixels + index) * SAMPLE_VECTORS;
                        let (r, b, a, n) = (values[at], values[at + 1], values[at + 2], values[at + 3]);
                        let result = PathResult {
                            radiance: Spectrum { r: r[0], g: r[1], b: r[2] },
                            background: Spectrum { r: b[0], g: b[1], b: b[2] },
                            coverage: r[3],
                            escaped: r[3] == 0.0,
                            // The one wavelength a dispersed path carried,
                            // or how luminous a spectral path's are, which
                            // the firefly rejection judges it by.
                            wavelength: (!spectral && b[3] > 0.0).then_some(b[3]),
                            hue: spectral.then_some(b[3]),
                            albedo: Spectrum { r: a[0], g: a[1], b: a[2] },
                            normal: tequila_core::math::Vec3 { x: n[0], y: n[1], z: n[2] },
                            // A part's index, exact as a float below 2^24;
                            // below nought for none.
                            object_id: if a[3] < 0.0 { u32::MAX } else { a[3] as u32 },
                            ..Default::default()
                        };
                        pixel.accumulate_with(&result, reject, None);
                    }
                }
            }
            readback.unmap();
        }
        let read_back = kept.as_ref().is_none_or(|(_, read)| *read);
        if on_card && !read_back {
            // Done before the call returns, so a call takes the time its
            // samples take, and the next waits on none of this one's.
            self.gpu.wait();
            self.check_device();
        }
        if on_card && read_back {
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("read back") });
            encoder.copy_buffer_to_buffer(pixel_buffer, 0, readback, 0, pixel_bytes);
            self.gpu.queue.submit(Some(encoder.finish()));
            readback.slice(..pixel_bytes).map_async(wgpu::MapMode::Read, |r| {
                if let Err(why) = r {
                    eprintln!("  the card's pixels did not come back: {why}");
                }
            });
            self.gpu.wait();
            self.check_device();
            {
                let view = readback.slice(..pixel_bytes).get_mapped_range().expect("the pixels are mapped");
                let back: &[PixelSums] = bytemuck::cast_slice(&view[..]);
                for (pixel, s) in framebuffer.pixels_mut().iter_mut().zip(back) {
                    pixel.sum = Spectrum { r: s.sum[0], g: s.sum[1], b: s.sum[2] };
                    pixel.clamped_energy = s.sum[3];
                    pixel.background_sum = Spectrum { r: s.background[0], g: s.background[1], b: s.background[2] };
                    pixel.coverage_sum = s.background[3];
                    pixel.sum_squared_luminance = s.squares_high as f64 - s.squares_low as f64;
                    pixel.samples = s.samples;
                    pixel.first_instance = s.first_instance;
                    pixel.albedo_sum = Spectrum { r: s.albedo[0], g: s.albedo[1], b: s.albedo[2] };
                    pixel.normal_sum = tequila_core::math::Vec3 { x: s.normal[0], y: s.normal[1], z: s.normal[2] };
                    pixel.retired = s.albedo[3] != 0.0;
                }
            }
            readback.unmap();
        }
        // The card holds the frame's sums now, these samples added.
        if let Some((kept, _)) = kept.as_mut() {
            let held = kept.held.as_mut().expect("made above");
            held.samples = done;
            held.settled = settled;
            held.stale = false;
        }
    }

    /// On the frame's sums in `pixels`, what `step` says (`settle.wgsl`):
    /// which pixels have settled, by `config`'s threshold; the list of the
    /// pixels still sampling, into `list`'s first words; and the list of
    /// those of them that hold fewer than `level`, which the transport
    /// catches up, from its `width * height`-th. Waits for the counts.
    #[allow(clippy::too_many_arguments)]
    fn settle(&self, pixels: &wgpu::Buffer, list: &wgpu::Buffer, width: usize, height: usize, config: &IntegratorConfig, level: u32, step: Settle) -> Settled {
        let device = &self.gpu.device;
        let tools = self.settle_tools.get_or_init(|| SettleTools::new(device));
        let params = SettleParams {
            width: width as u32,
            height: height as u32,
            threshold: config.adaptive_sampling_threshold,
            warmup: SETTLE_WARMUP,
            level,
            lag_base: (width * height) as u32,
            block_base: (2 * width * height) as u32,
            blocks: blocks(width, height) as u32,
        };
        self.gpu.queue.write_buffer(&tools.params, 0, bytemuck::bytes_of(&params));
        // The counts afresh; listing again those to catch up, the count of
        // those still sampling kept.
        let counts: &[u8] = if step == Settle::Lag { &[0u8; 8] } else { &[0u8; 16] };
        self.gpu.queue.write_buffer(&tools.lagging, 0, counts);
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("settle"),
            layout: &tools.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: tools.params.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: pixels.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: tools.lagging.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: list.as_entire_binding() },
            ],
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("settle") });
        let frame = ((width as u32).div_ceil(8), (height as u32).div_ceil(8));
        // A workgroup for each 64 of the frame's pixels, in rows of at
        // most 65,535 (a dimension's most: a 4K frame has 129,600).
        let groups = ((width * height) as u32).div_ceil(64);
        let lag = (&tools.lag, (groups.min(65_535), groups.div_ceil(65_535)));
        let list = [(&tools.count, frame), (&tools.place, (1, 1)), (&tools.list, frame), lag];
        let steps: Vec<(&wgpu::ComputePipeline, (u32, u32))> = match step {
            Settle::Judge => std::iter::once((&tools.settle, frame)).chain(list).collect(),
            Settle::List => list.to_vec(),
            Settle::Lag => vec![lag],
        };
        // Each in a pass of its own, so that each reads what the one before
        // wrote.
        for (pipeline, (x, y)) in steps {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("settle"), timestamp_writes: None });
            pass.set_bind_group(0, &group, &[]);
            pass.set_pipeline(pipeline);
            pass.dispatch_workgroups(x, y, 1);
        }
        encoder.copy_buffer_to_buffer(&tools.lagging, 0, &tools.lagging_back, 0, 16);
        self.gpu.queue.submit(Some(encoder.finish()));
        tools.lagging_back.slice(..).map_async(wgpu::MapMode::Read, |r| {
            if let Err(why) = r {
                eprintln!("  the card's count of settled pixels did not come back: {why}");
            }
        });
        self.gpu.wait();
        self.check_device();
        let found = {
            let view = tools.lagging_back.slice(..).get_mapped_range().expect("the counts are mapped");
            let words = bytemuck::cast_slice::<u8, u32>(&view[..]);
            Settled { lagging: words[0], settled: words[1], live: words[2] }
        };
        tools.lagging_back.unmap();
        found
    }

    /// Which of `framebuffer`'s pixels have settled, judged on the card as
    /// [`GpuRenderer::render_pass_settling`] judges them, by `threshold`,
    /// into each pixel's `retired`, and nothing else changed; and how many
    /// still sampling hold fewer samples than the most any holds, which the
    /// card would catch up. For tests, against
    /// `Framebuffer::update_adaptive_retirement`.
    pub fn settle_on_card(&self, framebuffer: &mut Framebuffer, threshold: f32) -> u32 {
        let sums: Vec<PixelSums> = framebuffer.pixels().iter().map(|p| {
            let high = p.sum_squared_luminance as f32;
            PixelSums {
                sum: [p.sum.r, p.sum.g, p.sum.b, p.clamped_energy],
                squares_high: high,
                squares_low: (high as f64 - p.sum_squared_luminance) as f32,
                samples: p.samples,
                albedo: [0.0, 0.0, 0.0, if p.retired { 1.0 } else { 0.0 }],
                ..PixelSums::default()
            }
        }).collect();
        let device = &self.gpu.device;
        let bytes = (sums.len() * std::mem::size_of::<PixelSums>()) as u64;
        let pixels = wgpu::util::DeviceExt::create_buffer_init(device, &wgpu::util::BufferInitDescriptor {
            label: Some("pixels to settle"),
            contents: bytemuck::cast_slice(&sums),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        });
        let back = device.create_buffer(&wgpu::BufferDescriptor { label: Some("settled back"), size: bytes, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let config = IntegratorConfig { adaptive_sampling_threshold: threshold, ..IntegratorConfig::default() };
        let list = device.create_buffer(&wgpu::BufferDescriptor { label: Some("list"), size: list_bytes(framebuffer.width, framebuffer.height), usage: wgpu::BufferUsages::STORAGE, mapped_at_creation: false });
        let found = self.settle(&pixels, &list, framebuffer.width, framebuffer.height, &config, framebuffer.max_samples(), Settle::Judge);
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("settled back") });
        encoder.copy_buffer_to_buffer(&pixels, 0, &back, 0, bytes);
        self.gpu.queue.submit(Some(encoder.finish()));
        back.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        self.gpu.wait();
        {
            let view = back.slice(..).get_mapped_range().expect("the pixels are mapped");
            let settled: &[PixelSums] = bytemuck::cast_slice(&view[..]);
            for (pixel, s) in framebuffer.pixels_mut().iter_mut().zip(settled) {
                pixel.retired = s.albedo[3] != 0.0;
            }
        }
        back.unmap();
        found.lagging
    }

    /// A lost card hands back nothing to trust (a black picture, once, with
    /// no other sign): say so rather than pass it on.
    fn check_device(&self) {
        if self.gpu.is_lost() {
            panic!("the graphics card was lost during the render: the system reset it, or its driver failed (see above)");
        }
    }

    /// What a dispatch of `work` pixel samples that took `seconds` says of
    /// the card's pace: the next dispatches' work, aimed at
    /// [`DISPATCH_SECONDS`], at most twice the last and at most `most`.
    fn timed(&self, work: u64, seconds: f64, most: u64) {
        use std::sync::atomic::Ordering::Relaxed;
        let pace = work as f64 / seconds.max(1e-6);
        let last = self.dispatch_work.load(Relaxed);
        let next = ((pace * DISPATCH_SECONDS) as u64).min(last.saturating_mul(2)).clamp(1, most.max(1));
        self.dispatch_work.store(next, Relaxed);
        self.dispatch_seconds.store(seconds.to_bits(), Relaxed);
    }

    /// Sets the work, in pixel samples, the next dispatch starts from, as
    /// [`GpuRenderer::render_pass`] would have learnt it: for tests that cut
    /// a frame finely, and for a caller that knows the card's pace already.
    pub fn set_dispatch_work(&self, work: u64) {
        self.dispatch_work.store(work.max(1), std::sync::atomic::Ordering::Relaxed);
        self.dispatch_seconds.store(f64::INFINITY.to_bits(), std::sync::atomic::Ordering::Relaxed);
    }

    /// For differential tests of what reads the scene (`docs/07` R2.4): the
    /// transport's source with `kernel` after it, run from its entry point
    /// `entry` over `groups` workgroups against this renderer's scene,
    /// tables and environment, the frame as `settings` has it at one pixel.
    /// `words` are in `frame_samples` as it starts, read as four words a
    /// vector, and what it has there when it ends is handed back. Only what
    /// `entry` reaches is compiled: a module with two entry points is
    /// pared down to the one a pipeline takes.
    pub fn run_on_scene(&self, settings: &FrameSettings, kernel: &str, entry: &str, words: &[u32], groups: u32) -> Vec<u32> {
        self.run_on_scene_at(settings, (1, 1), kernel, entry, words, groups)
    }

    /// [`GpuRenderer::run_on_scene`] with the frame `width` by `height`, for
    /// what reads the frame's size: the camera's half-widths, its aspect.
    pub fn run_on_scene_at(&self, settings: &FrameSettings, size: (usize, usize), kernel: &str, entry: &str, words: &[u32], groups: u32) -> Vec<u32> {
        let source = format!("{}\n{kernel}\n", crate::shader::source("transport"));
        self.run_source_on_scene(settings, size, source, &self.scene_group, entry, words, groups)
    }

    /// [`GpuRenderer::run_on_scene_at`] with the transport's source as
    /// `edit` makes it first, against the scene's bind group as a frame of
    /// `settings` takes it: for a test that traces what the transport itself
    /// does, its records written where the edit puts them, in
    /// `frame_samples`. The kernel the renderer renders with is untouched.
    #[allow(clippy::too_many_arguments)]
    pub fn run_on_scene_edited(&self, settings: &FrameSettings, size: (usize, usize), edit: &dyn Fn(String) -> String, kernel: &str, entry: &str, words: &[u32], groups: u32) -> Vec<u32> {
        let source = format!("{}\n{kernel}\n", edit(crate::shader::source("transport")));
        self.run_source_on_scene(settings, size, source, self.scene_group_for(&settings.config), entry, words, groups)
    }

    #[allow(clippy::too_many_arguments)]
    fn run_source_on_scene(&self, settings: &FrameSettings, (width, height): (usize, usize), source: String, scene_group: &wgpu::BindGroup, entry: &str, words: &[u32], groups: u32) -> Vec<u32> {
        let device = &self.gpu.device;
        let module = kernel_module(device, entry, source);
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some(entry),
            layout: Some(&self.layout),
            module: &module,
            entry_point: Some(entry),
            compilation_options: Default::default(),
            cache: None,
        });
        let mut padded = words.to_vec();
        padded.resize(words.len().div_ceil(4).max(1) * 4, 0);
        let bytes = (padded.len() * 4) as u64;
        let init = |label: &str, contents: &[u8], usage| wgpu::util::DeviceExt::create_buffer_init(device, &wgpu::util::BufferInitDescriptor { label: Some(label), contents, usage });
        let io = init("scene test", bytemuck::cast_slice(&padded), wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC);
        let pixel = init("scene test pixel", bytemuck::bytes_of(&PixelSums::default()), wgpu::BufferUsages::STORAGE);
        let params = self.params(settings, width, height, 0, 1);
        let uniform = init("scene test frame", bytemuck::bytes_of(&params), wgpu::BufferUsages::UNIFORM);
        let readback = device.create_buffer(&wgpu::BufferDescriptor { label: Some("scene test back"), size: bytes, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let frame_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene test frame"),
            layout: &self.frame_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: io.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: pixel.as_entire_binding() },
            ],
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(entry) });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some(entry), timestamp_writes: None });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, scene_group, &[]);
            pass.set_bind_group(1, &self.tables.bind_group, &[]);
            pass.set_bind_group(2, &self.environment_group, &[]);
            pass.set_bind_group(3, &frame_group, &[]);
            pass.dispatch_workgroups(groups.max(1), 1, 1);
        }
        encoder.copy_buffer_to_buffer(&io, 0, &readback, 0, bytes);
        self.gpu.queue.submit(Some(encoder.finish()));
        readback.slice(..).map_async(wgpu::MapMode::Read, |r| r.expect("the scene test's words map"));
        self.gpu.wait();
        let view = readback.slice(..).get_mapped_range().expect("the scene test's words are mapped");
        let mut out: Vec<u32> = bytemuck::cast_slice::<u8, u32>(&view[..]).to_vec();
        out.truncate(words.len());
        out
    }
}

