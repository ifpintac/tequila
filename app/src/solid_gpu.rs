//! The Solid viewport, drawn by the graphics card.
//!
//! Solid was a ray tracer: every frame traced every pixel on the CPU, shaded
//! it, developed it and uploaded it as a texture. At its best that is tens of
//! milliseconds a frame, and it is why orbiting a model felt nothing like
//! Blender's solid view — which is not traced at all. The GPU rasterizes the
//! triangles, and a few hundred parts cost it well under a millisecond.
//!
//! So this draws the same picture the same way everyone else does. The look is
//! [`tequila_render_core::preview`]'s, carried over term for term — the
//! hemisphere, the camera-fixed three-point rig, the highlight, the rim, the
//! backdrop sweep, the transmission see-through — in the same colour space,
//! through the same sRGB display transform, so switching between the two
//! paths changes the speed and not the image. The CPU path remains, as the
//! fallback when there is no usable OpenGL.
//!
//! Textures: a parameter driven by a texture (or by one channel of one, the
//! packed roughness/metalness maps glTF writes), either times a constant
//! (glTF's factor beside its map), is sampled on the GPU with the same UV
//! transform. Anything more elaborate — procedurals, tri-planar, chains of
//! nodes — falls back to the material's folded constant, which is what a
//! solid view is for anyway.

use eframe::glow::{self, HasContext};
use tequila_core::math::{Mat4, Vec3};
use tequila_core::spectrum::Spectrum;
use tequila_materials::graph::{Channel, CompiledGraph, Instruction, NodeKind, Register, Value};
use tequila_materials::material_type::Param;
use tequila_render_core::camera::{Camera, Projection};
use tequila_render_core::preview;
use tequila_render_core::scene::{Mesh, SceneSnapshot};
use tequila_texture::mip::Wrap;
use tequila_texture::projection::{Mapping, Projection as UvProjection};
use tequila_texture::texture::{MapRole, Texture};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

// ---- what a material looks like to the GPU --------------------------------------

/// A UV transform in the order [`Mapping`] applies one: scale, rotate about
/// the pivot, offset, flip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UvTransform {
    pub scale: [f32; 2],
    pub pivot: [f32; 2],
    pub offset: [f32; 2],
    /// Radians.
    pub rotation: f32,
    pub flip: [bool; 2],
    pub wrap: [Wrap; 2],
    /// Turned as a whole (`Mapping::rigid`).
    pub rigid: bool,
}

impl UvTransform {
    fn of(mapping: &Mapping) -> Option<UvTransform> {
        // Only what a vertex attribute can carry: the first UV set, in UV
        // projection. Real-world units scale by the inverse, as `finish` does.
        if mapping.projection != UvProjection::Uv || mapping.uv_set != 0 {
            return None;
        }
        let (su, sv) = if mapping.real_world_units {
            (1.0 / mapping.scale.x.abs().max(1e-6), 1.0 / mapping.scale.y.abs().max(1e-6))
        } else {
            (mapping.scale.x, mapping.scale.y)
        };
        Some(UvTransform {
            scale: [su, sv],
            pivot: [mapping.pivot.x, mapping.pivot.y],
            offset: [mapping.offset.x, mapping.offset.y],
            rotation: mapping.rotation * std::f32::consts::TAU,
            flip: [mapping.flip_u, mapping.flip_v],
            wrap: [mapping.wrap_u, mapping.wrap_v],
            rigid: mapping.rigid,
        })
    }

    /// The same arithmetic as `Mapping::finish_anisotropic`, for tests.
    #[cfg(test)]
    fn apply(&self, u: f32, v: f32) -> (f32, f32) {
        let (mut u, mut v) = (u * self.scale[0], v * self.scale[1]);
        if self.rotation != 0.0 {
            let (sin, cos) = self.rotation.sin_cos();
            let (mut pu, mut pv) = (u - self.pivot[0], v - self.pivot[1]);
            if self.rigid {
                pu /= self.scale[0];
                pv /= self.scale[1];
            }
            (u, v) = (pu * cos - pv * sin, pu * sin + pv * cos);
            if self.rigid {
                u *= self.scale[0];
                v *= self.scale[1];
            }
            u += self.pivot[0];
            v += self.pivot[1];
        }
        u += self.offset[0];
        v += self.offset[1];
        if self.flip[0] {
            u = -u;
        }
        if self.flip[1] {
            v = -v;
        }
        (u, v)
    }
}

/// Where a parameter's value comes from.
#[derive(Clone, Debug)]
pub enum Source {
    /// The material's folded constant.
    Constant,
    /// A texture lookup, whole (a colour) or one channel of it (a scalar),
    /// times `scale`: in the rendering space for a colour, the same number
    /// three times for a scalar, and ones where nothing multiplies it.
    Texture { texture: Arc<Texture>, channel: Option<usize>, uv: UvTransform, scale: [f32; 3] },
}

// Textures compare by identity: two uploads of one file are one texture.
impl PartialEq for Source {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Source::Constant, Source::Constant) => true,
            (
                Source::Texture { texture: a, channel: ca, uv: ua, scale: sa },
                Source::Texture { texture: b, channel: cb, uv: ub, scale: sb },
            ) => Arc::ptr_eq(a, b) && ca == cb && ua == ub && sa == sb,
            _ => false,
        }
    }
}

/// The image lookup a register holds, as the view's texture path draws
/// one: the lookup itself or one channel of it, either times a constant.
/// The lookup, the channel (`None` for the whole colour), and the constant
/// (one where nothing multiplies it).
///
/// The constant is glTF's factor beside its map: a tinted colour picture,
/// a roughness map at half strength. Without it here a tinted map showed
/// as a flat colour, the procedural path writing the image as its
/// fallback. Shared with that path (`procedural_gpu::generate`), so a
/// parameter is drawn by exactly one of the two.
pub(crate) fn image_read(program: &CompiledGraph, register: Register) -> Option<(&Instruction, Option<usize>, Value)> {
    let writer = |register: Register| program.instructions.iter().rev().find(|i| i.destination() == register);
    let (register, factor) = match writer(register) {
        Some(Instruction::Apply { kind, args, .. }) if matches!(**kind, NodeKind::Multiply) && args.len() == 2 => {
            let constant = |r: Register| match writer(r) {
                Some(Instruction::Load { value, .. }) => Some(*value),
                _ => None,
            };
            match (constant(args[0]), constant(args[1])) {
                (None, Some(value)) => (args[0], value),
                (Some(value), None) => (args[1], value),
                _ => return None,
            }
        }
        _ => (register, Value::Float(1.0)),
    };
    match writer(register) {
        Some(sample @ Instruction::Sample { .. }) => Some((sample, None, factor)),
        Some(Instruction::Apply { kind, args, .. }) if args.len() == 1 => match kind.as_ref() {
            NodeKind::Channel { channel } => match writer(args[0]) {
                Some(sample @ Instruction::Sample { .. }) => {
                    let channel = match channel {
                        Channel::Red => 0,
                        Channel::Green => 1,
                        Channel::Blue => 2,
                    };
                    Some((sample, Some(channel), factor))
                }
                _ => None,
            },
            _ => None,
        },
        _ => None,
    }
}

/// A material, reduced to what the Solid shader reads and where each value
/// comes from.
#[derive(Clone, Debug)]
pub struct SolidMaterial {
    /// Rendering space (ACEScg).
    pub base_color: Spectrum,
    pub base_weight: f32,
    pub metalness: f32,
    pub specular_weight: f32,
    pub roughness: f32,
    pub coat_weight: f32,
    pub coat_roughness: f32,
    pub transmission: f32,
    pub transmission_color: Spectrum,
    pub ior: f32,
    /// What a cloudy volume sends back, before lighting.
    pub cloud: Spectrum,
    /// A Volume Map's grid, where one drives the medium's Density: the view
    /// marches it through the part, so a VDB shows its shape here as it
    /// does in the render.
    pub volume: Option<Arc<tequila_texture::volume::VolumeGrid>>,
    /// The medium's extinction per unit length at density 1, as one number,
    /// and the colour its scattering sends back, for the march.
    pub volume_extinction: f32,
    pub volume_albedo: Spectrum,
    pub emission: Spectrum,
    /// The picture that glows, where one drives the emission colour: what
    /// is on a screen. Its scale is the tint beside it, and the luminance
    /// is `emission_luminance`. A constant where the material gives no
    /// light.
    pub emission_source: Source,
    pub emission_luminance: f32,
    pub base_color_source: Source,
    pub metalness_source: Source,
    pub roughness_source: Source,
    /// A tangent-space normal map wired straight into Bump, as the ray
    /// tracer reads one.
    pub normal_source: Source,
    /// The material's graph written out for the graphics card: its
    /// patterns, and heights through a Bump node, which a shader variant
    /// computes per pixel (`procedural_gpu`).
    pub procedural: Option<Arc<crate::procedural_gpu::Generated>>,
    /// Where the material sits on its part (`CompiledGraph::placement`),
    /// which its patterns read the part through.
    pub placement: Option<tequila_materials::placement::Placement>,
    /// Its labels, bottom to top: the top [`MAX_LABELS`].
    pub labels: Vec<SolidLabel>,
}

/// How many labels a part shows in Solid and Material Preview; the
/// render shows them all. Eight: with the maps, the environment, the
/// background and the shadow they take all sixteen texture units OpenGL
/// 3.3 promises (and a Mac's 4.1 gives).
pub const MAX_LABELS: usize = 8;
/// The texture unit of the picture that glows. The ground shadow is read
/// from it too, by a program of its own, and is drawn before the parts.
const EMISSION_UNIT: u32 = 7;
/// The texture units the labels' artwork is bound to, from this one up.
const LABEL_UNIT: u32 = 8;
const LABEL_SAMPLERS: [&str; MAX_LABELS] =
    ["t_label0", "t_label1", "t_label2", "t_label3", "t_label4", "t_label5", "t_label6", "t_label7"];

/// A label as the Solid shader lays one over its part. Labels were drawn
/// only in the render, so a label could be placed, sized and turned only by
/// rendering to see where it went.
#[derive(Clone, Debug)]
pub struct SolidLabel {
    pub texture: Arc<Texture>,
    /// Projection (0 UV, 1 planar, 2 cylindrical, 3 spherical), axis (x, y,
    /// z), sized in scene units, colour-managed artwork.
    pub mode: [i32; 4],
    /// Scale, pivot, offset, rotation and flips, as `transform_uv` takes them.
    pub uv: [f32; 8],
    pub opacity: f32,
    pub roughness: f32,
    pub metallic: bool,
}

impl SolidLabel {
    /// `None` for a label the shader cannot place: tri-planar, or a second
    /// UV set.
    fn of(decal: &tequila_materials::decal::Decal, texture: Arc<Texture>) -> Option<SolidLabel> {
        let m = &decal.mapping;
        let projection = match m.projection {
            UvProjection::Uv if m.uv_set == 0 => 0,
            UvProjection::Planar => 1,
            UvProjection::Cylindrical => 2,
            UvProjection::Spherical => 3,
            _ => return None,
        };
        let axis = match m.axis {
            tequila_texture::projection::Axis::X => 0,
            tequila_texture::projection::Axis::Y => 1,
            tequila_texture::projection::Axis::Z => 2,
        };
        let (su, sv) = if m.real_world_units {
            (1.0 / m.scale.x.abs().max(1e-6), 1.0 / m.scale.y.abs().max(1e-6))
        } else {
            (m.scale.x, m.scale.y)
        };
        // The flips in the low two bits, rigid in the third.
        let flips = m.flip_u as i32 as f32 + 2.0 * m.flip_v as i32 as f32 + 4.0 * m.rigid as i32 as f32;
        let colour_managed = texture.role == MapRole::Color && texture.source_color_space != tequila_texture::image::ColorSpace::Raw;
        Some(SolidLabel {
            mode: [projection, axis, (m.real_world_units && projection != 0) as i32, colour_managed as i32],
            uv: [su, sv, m.pivot.x, m.pivot.y, m.offset.x, m.offset.y, m.rotation * std::f32::consts::TAU, flips],
            opacity: decal.opacity.clamp(0.0, 1.0),
            roughness: decal.roughness.clamp(0.0, 1.0),
            metallic: decal.metallic,
            texture,
        })
    }
}

/// A material's labels the shader can draw, the top [`MAX_LABELS`].
fn labels_of(program: &CompiledGraph, scene: &SceneSnapshot) -> Vec<SolidLabel> {
    let mut labels: Vec<SolidLabel> = program
        .decals
        .iter()
        .filter(|d| d.enabled && d.opacity > 0.0)
        .filter_map(|d| SolidLabel::of(d, scene.textures.get(d.texture)?.clone()))
        .collect();
    let extra = labels.len().saturating_sub(MAX_LABELS);
    labels.drain(..extra);
    labels
}

fn source(program: &CompiledGraph, scene: &SceneSnapshot, param: Param, scalar: bool) -> Source {
    let Some((_, register)) = program.driven.iter().find(|(p, _)| *p == param) else {
        return Source::Constant;
    };
    let Some((sample, channel, factor)) = image_read(program, *register) else {
        return Source::Constant;
    };
    // A scalar driven straight from a colour texture is read by luminance on
    // the CPU; the red channel is the closest single one, and exact for the
    // grey maps that case almost always is.
    let channel = if scalar { Some(channel.unwrap_or(0)) } else { channel };
    // A scalar's factor as the CPU reads a number, and a colour's in the
    // rendering space, where the CPU multiplies it.
    let scale = if scalar { [factor.as_float(); 3] } else { rgb(factor.as_color()) };
    let Instruction::Sample { texture, mapping, .. } = sample else { unreachable!() };
    match (scene.textures.get(*texture), UvTransform::of(mapping)) {
        (Some(texture), Some(uv)) => Source::Texture { texture: texture.clone(), channel, uv, scale },
        _ => Source::Constant,
    }
}

/// A medium's extinction per unit length at density 1, grey.
fn volume_extinction(material: &tequila_render_core::material::Material) -> f32 {
    let unit = tequila_render_core::material::Material { volume_density: 1.0, ..material.clone() };
    match unit.volume_scattering() {
        Some(medium) => medium.extinction.luminance(),
        None if unit.transmission_depth > 0.0 => {
            let c = unit.transmission_color.luminance().clamp(1e-4, 1.0);
            -c.ln() / unit.transmission_depth
        }
        None => 0.0,
    }
}

/// The colour a medium's scattering sends back: its single-scattering
/// albedo, which is black for a medium that only absorbs.
fn volume_albedo(material: &tequila_render_core::material::Material) -> Spectrum {
    let unit = tequila_render_core::material::Material { volume_density: 1.0, ..material.clone() };
    unit.volume_scattering().map_or(Spectrum::ZERO, |medium| medium.albedo)
}

impl SolidMaterial {
    pub fn of(scene: &SceneSnapshot, index: usize) -> SolidMaterial {
        let program = scene.programs.get(index).and_then(|p| p.as_ref());
        let constants = match program {
            Some(program) => &program.constants,
            None => &scene.materials[index],
        };
        let sources = |param, scalar| match program {
            Some(program) => source(program, scene, param, scalar),
            None => Source::Constant,
        };
        SolidMaterial {
            // A metal as the colour it is seen to be, not its white tint.
            base_color: constants.solid_color(),
            base_weight: constants.base_weight,
            metalness: constants.base_metalness,
            specular_weight: constants.specular_weight,
            roughness: constants.specular_roughness,
            coat_weight: constants.coat_weight,
            coat_roughness: constants.coat_roughness,
            transmission: constants.transmission_weight,
            transmission_color: constants.see_through_tint(),
            ior: constants.specular_ior,
            cloud: constants.preview_cloud(),
            volume: program
                .and_then(|p| tequila_render_core::density::volume_of(p))
                .and_then(|volume| scene.textures.volume(volume).cloned()),
            volume_extinction: volume_extinction(constants),
            volume_albedo: volume_albedo(constants),
            emission: constants.emission(),
            // One channel of a picture is a number, not the picture, and no
            // light is given off at no luminance: both are the constant's.
            emission_source: match sources(Param::EmissionColor, false) {
                source @ Source::Texture { channel: None, .. } if constants.emission_luminance > 0.0 => source,
                _ => Source::Constant,
            },
            emission_luminance: constants.emission_luminance,
            base_color_source: sources(Param::BaseColor, false),
            metalness_source: sources(Param::BaseMetalness, true),
            roughness_source: sources(Param::SpecularRoughness, true),
            // A direction, which nothing scales: a normal map times a
            // constant is not one the shader knows how to draw.
            normal_source: match scene.bump(tequila_core::ids::MaterialId(index as u32)) {
                Some(tequila_render_core::surface_bump::BumpSource::NormalMap { .. }) => match sources(Param::Bump, false) {
                    source @ Source::Texture { scale, .. } if scale == [1.0; 3] => source,
                    _ => Source::Constant,
                },
                _ => Source::Constant,
            },
            procedural: program.and_then(|p| crate::procedural_gpu::generate(p)).map(Arc::new),
            placement: program.and_then(|p| p.placement),
            labels: program.map(|p| labels_of(p, scene)).unwrap_or_default(),
        }
    }

    /// What the picture that glows is multiplied by: its tint and its
    /// luminance, as they are in Material Preview, which the display's
    /// exposure brings down as it does the render's. Solid has no exposure,
    /// and a screen is often lit to several times white to hold its own
    /// against a studio's lights, so there it is no brighter than the
    /// picture itself, or all but its darkest parts would be white.
    fn glow(&self, mode: GpuMode) -> [f32; 3] {
        let Source::Texture { scale: tint, .. } = self.emission_source else { return [0.0; 3] };
        if mode == GpuMode::MaterialPreview {
            return tint.map(|c| c * self.emission_luminance);
        }
        let brightest = tint.into_iter().fold(1.0, f32::max);
        tint.map(|c| c / brightest * self.emission_luminance.clamp(0.0, 1.0))
    }
}

/// A placement's rows (`Placement::inverse_rows`) as the column-major
/// `mat3` the shader's `u_place_rows` takes.
pub(crate) fn place_columns(placement: &tequila_materials::placement::Placement) -> [f32; 9] {
    let r = placement.inverse_rows();
    [r[0].x, r[1].x, r[2].x, r[0].y, r[1].y, r[2].y, r[0].z, r[1].z, r[2].z]
}

// ---- what one frame draws ----------------------------------------------------------

/// Everything a frame needs, gathered on the UI thread and handed to the
/// paint callback.
pub struct Frame {
    pub scene: Arc<SceneSnapshot>,
    pub camera: Camera,
    /// Instance ids to ring, as the CPU path's outline does.
    pub selected: Vec<u32>,
    pub pixels_per_point: f32,
    pub mode: GpuMode,
    /// The document's exposure, as a factor, for Material Preview.
    pub exposure: f32,
    /// Draw the parts' own edges over the shading: a CAD part's B-rep
    /// edges, or the creases and borders of a mesh that has none.
    pub model_edges: bool,
    /// The UV editor's checker, on the part it shows: for looking only.
    pub checker: Option<CheckerFrame>,
    /// Read this frame back once drawn, for P's Screenshot
    /// ([`SolidView::take_capture`]). Its `selected` is empty then: the
    /// outline is the viewport's, not the picture's.
    pub capture: bool,
}

/// A pattern drawn on some parts in place of their base colour, through
/// one of their UV sets (`crate::uv_editor::checker`): nothing in the
/// scene, the material or the render, only in the viewport's picture.
#[derive(Clone, Debug)]
pub struct CheckerFrame {
    /// Instance ids to draw it on.
    pub instances: Vec<u32>,
    /// Its picture: the side in pixels, and sRGB bytes, four a pixel, the
    /// top row first.
    pub image: Arc<(usize, Vec<u8>)>,
    /// What the picture is, to know when to send it again.
    pub key: u64,
    /// The UV set it is drawn through, a place for each vertex of the
    /// parts' mesh, where it is not the first (the one the scene's meshes
    /// carry); and what that set is, to know when to send it again.
    pub uvs: Option<(u64, Arc<Vec<tequila_core::math::Vec2>>)>,
}

/// What the GPU view draws, as Blender's viewport shading offers it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GpuMode {
    /// Every edge of every mesh, the hidden ones faint: the structure of a
    /// model, seen through itself.
    Wireframe,
    /// Flat studio shading: form and colour, at once.
    #[default]
    Solid,
    /// Materials as they are, lit by the scene's own environment and its
    /// lights: metals reflect them, glass lets the environment through,
    /// roughness blurs it - fast, and a close guess at the render.
    MaterialPreview,
}

// ---- the GL side ------------------------------------------------------------------

struct GpuMesh {
    /// The mesh's own bounding box, which a Volume Map is fitted to.
    bounds: (Vec3, Vec3),
    vao: glow::VertexArray,
    buffers: Vec<glow::Buffer>,
    count: i32,
    indexed: bool,
    /// Every edge once, as line pairs, for the wireframe.
    edge_vao: glow::VertexArray,
    edge_count: i32,
    /// The part's own edges, positions in pairs, for Model edges.
    model_vao: glow::VertexArray,
    model_count: i32,
    /// Held so the pointer the map is keyed by cannot be reused by a new mesh.
    _mesh: Arc<Mesh>,
}

struct GpuTexture {
    texture: glow::Texture,
    _source: Arc<Texture>,
}

struct GpuVolume {
    texture: glow::Texture,
    _source: Arc<tequila_texture::volume::VolumeGrid>,
}

struct Programs {
    surface: glow::Program,
    backdrop: glow::Program,
    backdrop_vao: glow::VertexArray,
    lines: glow::Program,
    /// The parts' depth alone, before Material Preview shades them.
    depth: glow::Program,
    /// The ground shadow's three passes: the model from above, a blur, and
    /// the shadow laid on the ground.
    shadow_caster: glow::Program,
    shadow_blur: glow::Program,
    shadow_ground: glow::Program,
}

/// Where Material Preview's ground shadow lies, and how it falls off.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ShadowFootprint {
    /// The square of ground it covers: its centre in x and z, and half its
    /// side.
    centre: (f32, f32),
    half: f32,
    /// The ground's height.
    plane: f32,
    /// How far above the ground a surface stops darkening it: the broad
    /// shadow of the light from overhead, and the tight dark of contact.
    falloff: f32,
    contact_falloff: f32,
    /// How dark each makes the ground at most, 0 to 1.
    strength: f32,
    contact_strength: f32,
    /// How far the broad shadow leans, in x and z, per unit of height: away
    /// from where the environment's light comes from.
    skew: (f32, f32),
}

/// The ground under the model, darkened where the model is close to it: a
/// contact shadow, as the render's floor catches one.
///
/// The model is drawn once from straight above into a small map — each texel
/// keeping how near to the ground the model comes over it — and blurred.
/// That is redone only when the scene changes; each frame just lays the map
/// on the ground. It is not the render's shadow, which depends on where the
/// light comes from, but it puts the model on the floor rather than floating
/// over it, which is most of what a shadow does for a preview.
struct GpuShadow {
    /// The blurred map, and the target the blur bounces through.
    textures: [glow::Texture; 2],
    framebuffers: [glow::Framebuffer; 2],
    footprint: ShadowFootprint,
    /// What it was drawn from: [`shadow_source`].
    source: u64,
}

/// The shadow map's side, in texels.
const SHADOW_SIZE: i32 = 512;

/// The scene's environment as Material Preview lights with it: radiance
/// over the sphere as a mipmapped equirectangular map, blurrier mip by mip
/// for rougher reflections, and its irradiance as nine spherical-harmonic
/// coefficients for the diffuse light.
struct GpuEnvironment {
    texture: glow::Texture,
    levels: f32,
    irradiance: [f32; 27],
    /// What the camera sees behind the model, as the render shows it: the
    /// environment's backdrop over the sphere, or a backplate over the
    /// frame (`background_on_film`).
    background: glow::Texture,
    background_on_film: bool,
    /// The environment and background it was made from.
    source: u64,
}

/// The most lights Material Preview lights with: those that bring the most
/// to the model, where a scene has more.
const MAX_LIGHTS: usize = 16;
/// What the shader reads of each ([`PreviewLights::of`]).
const LIGHT_FLOATS: usize = 20;
/// The most measured fittings that keep their own beam.
const MAX_WEBS: usize = 4;
/// The angles off a fitting's axis its beam is told at, closer together
/// near the axis: the first at it, the last straight behind.
const WEB_ANGLES: usize = 16;

/// The scene's lights as Material Preview draws with them: the panels,
/// bulbs, spots, suns and fittings the renderers sample
/// (`tequila_render_core::light`), as numbers for the surface shader, which
/// works each one's light out at once, without samples and without shadows.
#[derive(Debug, Default, PartialEq)]
struct PreviewLights {
    /// [`LIGHT_FLOATS`] for each, as the shader's `u_light` says.
    lights: Vec<f32>,
    /// [`WEB_ANGLES`] for each fitting: how bright it is there, against its
    /// intensity.
    webs: Vec<f32>,
    /// Which of them light each instance, a bit for each light.
    masks: Vec<u32>,
}

impl PreviewLights {
    fn of(scene: &SceneSnapshot) -> PreviewLights {
        use tequila_render_core::light::LightKind;
        let mut lit: Vec<&tequila_render_core::light::Light> = scene.lights.lights().iter().filter(|light| light.power() > 0.0).collect();
        if lit.len() > MAX_LIGHTS {
            let places = places_on_the_product(scene);
            let brings = |light: &tequila_render_core::light::Light| places.iter().map(|&place| light_at(light, place)).fold(0.0f32, f32::max);
            let mut order: Vec<(usize, f32)> = lit.iter().map(|light| brings(light)).enumerate().collect();
            order.sort_by(|a, b| b.1.total_cmp(&a.1));
            order.truncate(MAX_LIGHTS);
            order.sort_by_key(|(index, _)| *index);
            lit = order.iter().map(|(index, _)| lit[*index]).collect();
        }

        let mut out = PreviewLights::default();
        let mut profiles: Vec<&Arc<tequila_render_core::ies::IesProfile>> = Vec::new();
        for light in &lit {
            let shows = light.visibility.diffuse as i32 as f32 + 2.0 * light.visibility.specular as i32 as f32;
            let mut put = |place: Vec3, kind: f32, first: Vec3, w1: f32, second: Vec3, w2: f32, bright: Spectrum, shows: f32, shape: [f32; 4]| {
                let bright = rgb(bright);
                out.lights.extend_from_slice(&[place.x, place.y, place.z, kind, first.x, first.y, first.z, w1, second.x, second.y, second.z, w2, bright[0], bright[1], bright[2], shows]);
                out.lights.extend_from_slice(&shape);
            };
            match &light.kind {
                LightKind::Area(panel) => {
                    // A grid's spread, as `AreaLight::spread_attenuation`
                    // has it: straight out it lets its gain times this
                    // tangent through, and nothing past the angle.
                    let (half, plain) = (0.5 * panel.spread.max(1e-3), panel.spread >= std::f32::consts::PI - 1e-4);
                    let (tangent, gain) = if plain { (0.0, 1.0) } else { (half.tan(), panel.spread_attenuation(1.0) / half.tan()) };
                    let shows = shows + 4.0 * panel.two_sided as i32 as f32;
                    put(panel.position, panel.disc as i32 as f32, panel.half_u, 0.0, panel.half_v, tangent, panel.radiance, shows, [panel.falloff.clamp(0.0, 1.0), panel.fade.clamp(-1.0, 1.0), gain, 0.0]);
                }
                LightKind::Point(bulb) => put(bulb.position, 2.0, Vec3::ZERO, bulb.radius, Vec3::ZERO, 0.0, bulb.intensity, shows, [0.0; 4]),
                LightKind::Spot(spot) => put(
                    spot.position,
                    3.0,
                    spot.direction,
                    spot.outer_angle.cos(),
                    Vec3::ZERO,
                    spot.inner_angle.cos(),
                    spot.intensity,
                    shows,
                    [spot.falloff.max(0.0), 0.0, 0.0, 0.0],
                ),
                LightKind::Distant(sun) => put(sun.direction, 4.0, Vec3::ZERO, sun.half_angle.sin(), Vec3::ZERO, 0.0, sun.irradiance, shows, [0.0; 4]),
                LightKind::Ies(fitting) => {
                    let table = profiles.iter().position(|profile| Arc::ptr_eq(profile, &fitting.profile)).or_else(|| {
                        (profiles.len() < MAX_WEBS).then(|| {
                            profiles.push(&fitting.profile);
                            profiles.len() - 1
                        })
                    });
                    match table {
                        Some(table) => put(fitting.position, 5.0, fitting.direction, 0.0, Vec3::ZERO, table as f32, fitting.intensity, shows, [0.0; 4]),
                        // One fitting too many shines every way alike.
                        None => put(fitting.position, 2.0, Vec3::ZERO, 0.0, Vec3::ZERO, 0.0, fitting.intensity * fitting.profile.mean(), shows, [0.0; 4]),
                    }
                }
            }
        }
        out.webs = profiles.iter().flat_map(|profile| web_of(profile)).collect();
        out.masks = scene
            .instances
            .iter()
            .enumerate()
            .map(|(instance, part)| {
                // A lamp's own stand-in only glows.
                let lights = |light: &tequila_render_core::light::Light| !part.light_proxy && light.links.lights(instance as u32);
                lit.iter().enumerate().fold(0, |mask, (bit, light)| mask | (lights(light) as u32) << bit)
            })
            .collect();
        out
    }

    fn count(&self) -> usize {
        self.lights.len() / LIGHT_FLOATS
    }
}

/// What a measured fitting sends at each of [`WEB_ANGLES`] off its axis,
/// all round it alike: the average about it, for one that is not.
fn web_of(profile: &tequila_render_core::ies::IesProfile) -> [f32; WEB_ANGLES] {
    const ROUND: usize = 24;
    std::array::from_fn(|i| {
        let along = i as f32 / (WEB_ANGLES - 1) as f32;
        let angle = 180.0 * along * along;
        (0..ROUND).map(|k| profile.candela_at(angle, 360.0 * k as f32 / ROUND as f32)).sum::<f32>() / ROUND as f32
    })
}

/// How many parts' depth Material Preview draws before it shades any. Of a
/// sneaker's 1,621 parts and a car's 921 the hundred largest hid as much as
/// all of them, and the rest only took the processor's time.
const DEPTH_FIRST: usize = 128;

/// The parts that hide the most, by the boxes they fill: the largest first.
fn largest_parts(scene: &SceneSnapshot) -> Vec<usize> {
    let size = |part: &tequila_render_core::scene::Instance| {
        let bounds = scene.mesh(part.mesh).bounds().transformed(&part.transform);
        let sides = bounds.max - bounds.min;
        sides.x * sides.y + sides.y * sides.z + sides.z * sides.x
    };
    let mut parts: Vec<(usize, f32)> = scene.instances.iter().map(size).enumerate().collect();
    parts.sort_by(|a, b| b.1.total_cmp(&a.1));
    parts.truncate(DEPTH_FIRST);
    parts.into_iter().map(|(part, _)| part).collect()
}

/// The middle and the corners of the box the product fills.
fn places_on_the_product(scene: &SceneSnapshot) -> Vec<Vec3> {
    let product = product_bounds(scene);
    if product.is_empty() {
        return vec![Vec3::ZERO];
    }
    let (low, high) = (product.min, product.max);
    let corner = |i: usize| tequila_core::math::vec3(if i & 1 == 0 { low.x } else { high.x }, if i & 2 == 0 { low.y } else { high.y }, if i & 4 == 0 { low.z } else { high.z });
    (0..8).map(corner).chain([(low + high) * 0.5]).collect()
}

/// How much light `light` brings onto a surface at `place` that faces it,
/// by its middle.
fn light_at(light: &tequila_render_core::light::Light, place: Vec3) -> f32 {
    let Some(sample) = light.sample(place, tequila_core::math::Vec2 { x: 0.5, y: 0.5 }) else { return 0.0 };
    let density = if sample.is_delta { 1.0 } else { sample.pdf };
    if density > 0.0 { sample.radiance.luminance() / density } else { 0.0 }
}

#[derive(Default)]
struct Gpu {
    programs: Option<Programs>,
    meshes: HashMap<usize, GpuMesh>,
    textures: HashMap<usize, GpuTexture>,
    /// Labels' artwork, premultiplied and clear past its edges: kept apart
    /// from `textures`, which hold the same picture as it is.
    label_textures: HashMap<usize, GpuTexture>,
    volumes: HashMap<usize, GpuVolume>,
    /// The scene the materials were analysed for, and the result.
    materials_for: Option<Arc<SceneSnapshot>>,
    materials: Vec<SolidMaterial>,
    /// The same scene's lights, for Material Preview.
    lights: PreviewLights,
    /// And its largest parts, by their place among its instances.
    largest: Vec<usize>,
    frame: Option<Frame>,
    environment: Option<GpuEnvironment>,
    shadow: Option<GpuShadow>,
    /// Set when the ground shadow could not be drawn on this machine: the
    /// preview goes on without it rather than falling back to the CPU.
    shadow_failed: bool,
    /// The surface shader with a material's program in it, by a hash of
    /// that program's source; `None` where the driver would not compile it,
    /// or macOS drew it on the processor, so the material draws with the
    /// plain shader rather than retrying.
    variants: HashMap<u64, Option<glow::Program>>,
    /// Each material's program, worked out once per scene: finding it
    /// generates and hashes the material's whole shader source, which per
    /// material per frame was work for nothing. `None` until worked out.
    material_programs: Option<Vec<Option<glow::Program>>>,
    /// Whether the graphics card drew with each of the surface shader's
    /// programs, in each pass it was drawn in. See [`Gpu::on_card`].
    on_card: std::cell::RefCell<HashMap<(glow::Program, Pass), bool>>,
    /// Uniform locations, by program and name. See [`Gpu::uniform`].
    uniforms: std::cell::RefCell<HashMap<(glow::Program, &'static str), Option<glow::UniformLocation>>>,
    /// The UV editor's checker as sent, and what it was sent for.
    checker: Option<(u64, glow::Texture)>,
    /// The checked part's mesh with the checker's UV set beside its own,
    /// by the scene's mesh and the set sent: drawn in place of the mesh for
    /// the checked parts.
    checker_mesh: Option<((usize, u64), GpuMesh)>,
    /// What the last frame showed, and its picture once it has been shown
    /// twice. See [`Gpu::show`].
    shown: Option<Shown>,
    kept: Option<Kept>,
    /// Set when a picture could not be kept on this machine: every frame is
    /// drawn, as they were.
    keep_failed: bool,
}

/// Everything a frame's picture is drawn from: two the same are the same
/// picture.
#[derive(Clone)]
struct Shown {
    /// Its parts, materials, environment and lights.
    scene: Arc<SceneSnapshot>,
    camera: Camera,
    selected: Vec<u32>,
    pixels_per_point: f32,
    mode: GpuMode,
    exposure: f32,
    model_edges: bool,
    /// The checked parts, the checker's picture and its UV set.
    checker: Option<(Vec<u32>, u64, Option<u64>)>,
    /// The ring's colour, which is the interface's.
    accent: egui::Color32,
    /// Where it is in the window, in pixels, and what of it is not cut off.
    place: [i32; 4],
    clip: [i32; 4],
}

impl Shown {
    fn of(frame: &Frame, info: &egui::PaintCallbackInfo) -> Shown {
        let (place, clip) = (info.viewport_in_pixels(), info.clip_rect_in_pixels());
        Shown {
            scene: frame.scene.clone(),
            camera: frame.camera,
            selected: frame.selected.clone(),
            pixels_per_point: frame.pixels_per_point,
            mode: frame.mode,
            exposure: frame.exposure,
            model_edges: frame.model_edges,
            checker: frame.checker.as_ref().map(|c| (c.instances.clone(), c.key, c.uvs.as_ref().map(|(key, _)| *key))),
            accent: crate::theme::p().accent,
            place: [place.left_px, place.from_bottom_px, place.width_px, place.height_px],
            clip: [clip.left_px, clip.from_bottom_px, clip.width_px, clip.height_px],
        }
    }
}

impl PartialEq for Shown {
    fn eq(&self, other: &Shown) -> bool {
        // Every field named, so that one added is one compared.
        let Shown { scene, camera, selected, pixels_per_point, mode, exposure, model_edges, checker, accent, place, clip } = self;
        Arc::ptr_eq(scene, &other.scene)
            && *camera == other.camera
            && *selected == other.selected
            && *pixels_per_point == other.pixels_per_point
            && *mode == other.mode
            && *exposure == other.exposure
            && *model_edges == other.model_edges
            && *checker == other.checker
            && *accent == other.accent
            && *place == other.place
            && *clip == other.clip
    }
}

/// A frame's picture, kept to be put up again.
struct Kept {
    texture: glow::Texture,
    size: (i32, i32),
    program: glow::Program,
    vertices: glow::VertexArray,
    /// Whether it is the picture of what was last shown.
    current: bool,
}

/// The GPU Solid view. Cheap to clone into a paint callback.
#[derive(Clone)]
pub struct SolidView {
    gpu: Arc<Mutex<Gpu>>,
    failed: Arc<AtomicBool>,
    error: Arc<Mutex<Option<String>>>,
    /// P's Screenshot of what the view drew, read back from a frame that
    /// asked for it ([`Frame::capture`]), until it is taken.
    captured: Arc<Mutex<Option<egui::ColorImage>>>,
}

impl SolidView {
    pub fn new(has_gl: bool) -> SolidView {
        // `TEQUILA_SOLID_ON_CPU` set draws Solid on the processor, as a
        // machine without OpenGL does: to see that path on one with it.
        let on_cpu = std::env::var_os("TEQUILA_SOLID_ON_CPU").is_some();
        let error = if !has_gl { Some("no OpenGL context".to_string()) } else if on_cpu { Some("TEQUILA_SOLID_ON_CPU is set".to_string()) } else { None };
        SolidView {
            gpu: Arc::new(Mutex::new(Gpu::default())),
            failed: Arc::new(AtomicBool::new(error.is_some())),
            error: Arc::new(Mutex::new(error)),
            captured: Arc::default(),
        }
    }

    /// The picture a frame asked to be read back ([`Frame::capture`]), once
    /// it has been drawn: the view alone, before anything egui paints over
    /// it - the grid, the gizmo, the statistics - at the screen's pixels.
    pub fn take_capture(&self) -> Option<egui::ColorImage> {
        self.captured.lock().unwrap().take()
    }

    /// Whether to draw Solid on the GPU. False after a failure, and the CPU
    /// path takes over.
    pub fn usable(&self) -> bool {
        !self.failed.load(Ordering::Acquire)
    }

    pub fn error(&self) -> Option<String> {
        self.error.lock().unwrap().clone()
    }

    /// Queue a frame and return the callback that draws it.
    pub fn paint(&self, rect: egui::Rect, frame: Frame) -> egui::PaintCallback {
        self.gpu.lock().unwrap().frame = Some(frame);
        let view = self.clone();
        egui::PaintCallback {
            rect,
            callback: Arc::new(eframe::egui_glow::CallbackFn::new(move |info, painter| {
                view.draw(painter.gl(), &info);
            })),
        }
    }

    fn draw(&self, gl: &glow::Context, info: &egui::PaintCallbackInfo) {
        if !self.usable() {
            return;
        }
        let mut gpu = self.gpu.lock().unwrap();
        // TEQUILA_GPU_TIMING: how long the graphics card takes over a
        // frame, waited for, to stderr - for weighing a heavy material.
        let timing = std::env::var_os("TEQUILA_GPU_TIMING").is_some();
        if timing {
            unsafe { gl.finish() };
        }
        let started = std::time::Instant::now();
        let capture = gpu.frame.as_ref().is_some_and(|frame| frame.capture);
        match unsafe { gpu.show(gl, info) } {
            Err(error) => {
                *self.error.lock().unwrap() = Some(error);
                self.failed.store(true, Ordering::Release);
            }
            // SAFETY: a read of the window's framebuffer, which the view has
            // just drawn into and bound again.
            Ok(()) if capture => *self.captured.lock().unwrap() = Some(unsafe { read_back(gl, info) }),
            Ok(()) => {}
        }
        if timing {
            unsafe { gl.finish() };
            eprintln!("gpu view frame {:.2} ms", started.elapsed().as_secs_f64() * 1000.0);
        }
        // What issuing the frame cost the window's thread, for
        // TEQUILA_PROFILE: egui's own frame leaves the painting out.
        crate::profile::record("paint: gpu view", started.elapsed().as_secs_f64() * 1000.0);
        unsafe { restore(gl) };
    }
}

/// How the surface shader is drawn with. macOS builds a shader for the
/// graphics card again for each of these, and one it cannot build for one
/// of them it may build for the next: a shader that fell back for the solid
/// parts was seen to run on the card for the see-through ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Pass {
    /// Over what is there: the parts, and the selection's outline.
    Parts,
    /// Blended with what is there: the parts light passes through.
    SeeThrough,
    /// Into the depth buffer alone, under Wireframe's lines.
    Depth,
}

/// Whether the graphics card is what draws, as OpenGL is set in this thread
/// now: the program in use, the blending, the framebuffer. Asked after a
/// draw, which is when macOS has made up its mind, it costs nothing to
/// speak of. `None` where the system does not say, which is everywhere but
/// on a Mac.
///
/// A Mac's OpenGL is drawn by Metal, whose compiler can crash on a shader
/// that OpenGL has reported compiled and linked. macOS then draws with that
/// shader on the processor and says nothing: seconds a frame, with parts
/// showing through one another (macOS 27 on an M3 Max, 2027-01-02).
#[cfg(target_os = "macos")]
fn card_draws() -> Option<bool> {
    use std::ffi::c_void;
    #[link(name = "OpenGL", kind = "framework")]
    extern "C" {
        fn CGLGetCurrentContext() -> *mut c_void;
        fn CGLGetParameter(context: *mut c_void, parameter: i32, value: *mut i32) -> i32;
    }
    const GPU_VERTEX_PROCESSING: i32 = 310;
    const GPU_FRAGMENT_PROCESSING: i32 = 311;
    // SAFETY: the context is this thread's own and is checked for null, and
    // each answer is one number, written where it is asked for.
    unsafe {
        let context = CGLGetCurrentContext();
        if context.is_null() {
            return None;
        }
        let ask = |parameter: i32| {
            let mut answer = 0;
            (CGLGetParameter(context, parameter, &mut answer) == 0).then_some(answer != 0)
        };
        Some(ask(GPU_VERTEX_PROCESSING)? && ask(GPU_FRAGMENT_PROCESSING)?)
    }
}

#[cfg(not(target_os = "macos"))]
fn card_draws() -> Option<bool> {
    None
}

/// Whether the graphics card draws with one of the surface shader's
/// programs in the pass OpenGL is set for: a triangle drawn with it, and
/// the system asked. Nothing shows: the triangle is read from no mesh, so
/// its corners are all in one place. Leaves the program in use and no
/// mesh bound.
unsafe fn card_draws_with(gl: &glow::Context, program: glow::Program) -> Result<Option<bool>, String> {
    gl.use_program(Some(program));
    set_samplers(gl, program);
    // OpenGL draws nothing at all without a vertex array bound.
    let nothing = gl.create_vertex_array()?;
    gl.bind_vertex_array(Some(nothing));
    gl.draw_arrays(glow::TRIANGLES, 0, 3);
    let answer = card_draws();
    gl.bind_vertex_array(None);
    gl.delete_vertex_array(nothing);
    Ok(answer)
}

/// Blending as the parts light passes through are drawn with: what the
/// shader gives, over what is there times how much of it comes through.
unsafe fn blend_see_through(gl: &glow::Context) {
    gl.enable(glow::BLEND);
    gl.blend_equation(glow::FUNC_ADD);
    gl.blend_func(glow::ONE, glow::SRC1_COLOR);
}

/// Each of the surface shader's samplers on its own unit. A program's all
/// start on the first, and OpenGL refuses to draw with a flat picture and a
/// volume read from the same one.
unsafe fn set_samplers(gl: &glow::Context, program: glow::Program) {
    let set = |name: &str, unit: u32| gl.uniform_1_i32(gl.get_uniform_location(program, name).as_ref(), unit as i32);
    for (unit, name) in ["t_base", "t_metal", "t_rough", "t_normal", "t_volume", "t_environment", "t_checker"].iter().enumerate() {
        set(name, unit as u32);
    }
    set("t_emission", EMISSION_UNIT);
    for (i, name) in LABEL_SAMPLERS.iter().enumerate() {
        set(name, LABEL_UNIT + i as u32);
    }
}

/// Whether the Solid view can be drawn by the graphics card here, for Help >
/// Test this computer: which card and driver this window's OpenGL is on,
/// whether every one of the view's shaders compiles and links there, and,
/// on a Mac, whether the card is then what draws with the surface's.
/// "ok: ..." or "failed: ...", as `tequila-cli --self-test --viewport`
/// takes it. Built and thrown away: the view keeps its own.
pub fn probe(gl: &glow::Context) -> String {
    // SAFETY: queries, and programs made and deleted on this context.
    unsafe {
        let (vendor, renderer, version) = (gl.get_parameter_string(glow::VENDOR), gl.get_parameter_string(glow::RENDERER), gl.get_parameter_string(glow::VERSION));
        let maker = vendor.split_whitespace().next().unwrap_or("");
        let card = if renderer.to_ascii_lowercase().contains(&maker.to_ascii_lowercase()) { renderer.trim().to_string() } else { format!("{} ({})", renderer.trim(), vendor.trim()) };
        let context = format!("{card} · OpenGL {}", version.trim());
        let started = std::time::Instant::now();
        let sources = [
            (SURFACE_VERTEX, SURFACE_FRAGMENT),
            (BACKDROP_VERTEX, BACKDROP_FRAGMENT),
            (LINES_VERTEX, LINES_FRAGMENT),
            (SHADOW_CASTER_VERTEX, SHADOW_CASTER_FRAGMENT),
            (SHADOW_BLUR_VERTEX, SHADOW_BLUR_FRAGMENT),
            (SHADOW_GROUND_VERTEX, SHADOW_GROUND_FRAGMENT),
        ];
        let mut failure = None;
        for (vertex, fragment) in sources {
            match compile(gl, vertex, fragment) {
                Ok(program) => gl.delete_program(program),
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            }
        }
        let built = started.elapsed().as_millis();
        let drawn = if failure.is_none() { surface_drawn_by_card(gl) } else { Ok(None) };
        restore(gl);
        match (failure, drawn) {
            (Some(error), _) | (None, Err(error)) => format!("failed: {context} · {}", error.replace(['\n', '\r'], " ")),
            (None, Ok(Some(false))) => format!("failed: {context} · {ON_PROCESSOR}"),
            (None, Ok(Some(true))) => format!("ok: {context} · Solid view shaders built in {built} ms and drawn by the graphics card"),
            (None, Ok(None)) => format!("ok: {context} · Solid view shaders built in {built} ms"),
        }
    }
}

/// What is wrong when macOS draws with the surface shader on the processor,
/// for the self-test's report, which cuts a long line short, and the log.
const ON_PROCESSOR: &str = "macOS draws the Solid view on the processor, not the graphics card: slow, and parts may show through one another";

/// Whether the graphics card draws with the surface shader, both the solid
/// parts and the see-through ones, in the framebuffer that is bound.
unsafe fn surface_drawn_by_card(gl: &glow::Context) -> Result<Option<bool>, String> {
    let program = compile(gl, SURFACE_VERTEX, SURFACE_FRAGMENT)?;
    gl.disable(glow::BLEND);
    let parts = card_draws_with(gl, program);
    blend_see_through(gl);
    let see_through = card_draws_with(gl, program);
    gl.disable(glow::BLEND);
    gl.use_program(None);
    gl.delete_program(program);
    Ok(match (parts?, see_through?) {
        (Some(parts), Some(see_through)) => Some(parts && see_through),
        _ => None,
    })
}

/// The view's pixels as just drawn, top row first. The window's
/// framebuffer is multisampled, and a read of it gets them resolved.
unsafe fn read_back(gl: &glow::Context, info: &egui::PaintCallbackInfo) -> egui::ColorImage {
    let viewport = info.viewport_in_pixels();
    let (width, height) = (viewport.width_px.max(1) as usize, viewport.height_px.max(1) as usize);
    let mut pixels = vec![0u8; width * height * 4];
    gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
    gl.read_pixels(
        viewport.left_px,
        viewport.from_bottom_px,
        width as i32,
        height as i32,
        glow::RGBA,
        glow::UNSIGNED_BYTE,
        glow::PixelPackData::Slice(&mut pixels),
    );
    gl.pixel_store_i32(glow::PACK_ALIGNMENT, 4);
    let rows: Vec<u8> = pixels.chunks_exact(width * 4).rev().flatten().copied().collect();
    // Opaque, as it is on screen: what is left of the clear is the panel.
    egui::ColorImage::from_rgb([width, height], &rows.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect::<Vec<u8>>())
}

/// Put up a kept picture where it was drawn, pixel for pixel.
unsafe fn put_up(gl: &glow::Context, kept: &Kept, place: [i32; 4]) {
    gl.disable(glow::DEPTH_TEST);
    gl.disable(glow::CULL_FACE);
    gl.disable(glow::BLEND);
    gl.use_program(Some(kept.program));
    gl.uniform_1_i32(gl.get_uniform_location(kept.program, "t_kept").as_ref(), 0);
    gl.uniform_2_i32(gl.get_uniform_location(kept.program, "u_corner").as_ref(), place[0], place[1]);
    gl.active_texture(glow::TEXTURE0);
    gl.bind_texture(glow::TEXTURE_2D, Some(kept.texture));
    gl.bind_vertex_array(Some(kept.vertices));
    gl.draw_arrays(glow::TRIANGLES, 0, 3);
    gl.bind_texture(glow::TEXTURE_2D, None);
}

unsafe fn restore(gl: &glow::Context) {
    gl.disable(glow::DEPTH_TEST);
    gl.disable(glow::CULL_FACE);
    gl.depth_mask(true);
    gl.bind_vertex_array(None);
    gl.active_texture(glow::TEXTURE0);
    gl.use_program(None);
}

/// The Solid view's picture kept from an earlier frame.
const KEPT_FRAGMENT: &str = r#"
uniform sampler2D t_kept;
uniform ivec2 u_corner;
out vec4 out_colour;
void main() {
    out_colour = vec4(texelFetch(t_kept, ivec2(gl_FragCoord.xy) - u_corner, 0).rgb, 1.0);
}
"#;

const SURFACE_VERTEX: &str = r#"
layout(location = 0) in vec3 a_position;
layout(location = 1) in vec3 a_normal;
layout(location = 2) in vec2 a_uv;
layout(location = 3) in vec4 a_tangent;
// The UV set the UV editor's checker reads, where it is not the first.
layout(location = 4) in vec2 a_checker_uv;
uniform int u_checker_uv;
uniform mat4 u_model;
uniform mat3 u_normal_matrix;
uniform mat4 u_view_projection;
uniform float u_outline;
uniform vec2 u_viewport;
out vec3 v_world;
out vec3 v_normal;
out vec2 v_uv;
out vec2 v_checker_uv;
out vec4 v_tangent;
out vec3 v_object;
out vec3 v_object_normal;
void main() {
    vec4 world = u_model * vec4(a_position, 1.0);
    v_world = world.xyz;
    v_object = a_position;
    v_object_normal = a_normal;
    v_normal = normalize(u_normal_matrix * a_normal);
    v_uv = a_uv;
    v_checker_uv = u_checker_uv == 1 ? a_checker_uv : a_uv;
    // A direction along the surface: it moves with the model matrix, not
    // the normal matrix. Zero when the mesh has no tangents.
    v_tangent = vec4(mat3(u_model) * a_tangent.xyz, a_tangent.w);
    vec4 clip = u_view_projection * world;
    if (u_outline > 0.0) {
        // Pushed out along the normal in screen space, by a fixed number of
        // pixels: an outline that keeps its width at any distance.
        vec4 n = u_view_projection * vec4(v_normal, 0.0);
        vec2 direction = n.xy;
        float length_ = length(direction);
        if (length_ > 1e-6) {
            clip.xy += direction / length_ * u_outline * 2.0 / u_viewport * clip.w;
        }
    }
    gl_Position = clip;
}
"#;

const SURFACE_FRAGMENT: &str = r#"
in vec3 v_world;
in vec3 v_normal;
in vec2 v_uv;
in vec2 v_checker_uv;
in vec4 v_tangent;
in vec3 v_object;
in vec3 v_object_normal;
// The colour, and in the see-through pass how much of what is already
// drawn behind passes through: the blend is colour + behind * through
// (dual-source blending, core since OpenGL 3.3).
layout(location = 0, index = 0) out vec4 out_colour;
layout(location = 0, index = 1) out vec4 out_through;
uniform int u_see_through;

// What a material's patterns read of the part (`procedural_gpu`): scene
// units per mesh unit, its random number, where it is, and its mesh's
// bounding box for generated coordinates.
uniform float u_object_scale;
uniform float u_object_random;
uniform vec3 u_object_color;
uniform float u_object_number;
uniform vec3 u_object_location;
uniform vec3 u_generated_centre;
uniform vec3 u_generated_half;
// Where the material sits on the part (`tequila_materials::placement`):
// the rows taking a point of the part, in scene units less the offset, to
// the material's, and the offset. The identity and nought where it was not
// moved.
uniform mat3 u_place_rows;
uniform vec3 u_place_offset;

uniform vec3 u_eye;
uniform vec3 u_forward;
uniform int u_orthographic;
uniform vec3 u_key;
uniform vec3 u_fill;
uniform vec3 u_rim;
uniform vec3 u_sky;
uniform vec3 u_ground;
uniform vec3 u_backdrop_top;
uniform vec3 u_backdrop_bottom;
uniform vec4 u_viewport_px;
uniform mat3 u_srgb_to_ap1;
uniform mat3 u_ap1_to_srgb;

uniform vec3 u_base;
uniform float u_base_weight;
uniform float u_metalness;
uniform float u_specular_weight;
uniform float u_roughness;
uniform float u_coat_weight;
uniform float u_coat_roughness;
uniform float u_transmission;
uniform vec3 u_transmission_colour;
uniform vec3 u_cloud;
uniform vec3 u_emission;

// A Volume Map: the grid as a 3D texture over the part's own bounding box,
// marched from the surface through the box.
uniform int u_volume;
uniform sampler3D t_volume;
uniform mat4 u_model_inverse;
uniform vec3 u_object_low;
uniform vec3 u_object_size;
uniform float u_volume_extinction;
uniform vec3 u_volume_albedo;

uniform sampler2D t_base;
uniform sampler2D t_metal;
uniform sampler2D t_rough;
uniform sampler2D t_normal;
uniform int u_normal_texture;
uniform vec4 u_normal_uv[2];
uniform int u_base_texture;
uniform int u_metal_channel;
uniform int u_rough_channel;
uniform vec4 u_base_uv[2];
uniform vec4 u_metal_uv[2];
uniform vec4 u_rough_uv[2];
// What each map is multiplied by: glTF's factor beside it, one otherwise.
uniform vec3 u_base_scale;
uniform float u_metal_scale;
uniform float u_rough_scale;

// The picture that glows, where one drives the emission colour, and what
// it is multiplied by: its tint and luminance, as the view shows them
// (`SolidMaterial::glow`), and worked out before it is sent: with both
// views' sent and one picked here by u_mode, Apple's shader compiler
// crashed (macOS 27, M3 Max), and macOS, saying nothing, drew Solid on the
// processor: seconds a frame, with parts showing through one another.
uniform int u_emission_texture;
uniform sampler2D t_emission;
uniform vec4 u_emission_uv[2];
uniform vec3 u_emission_scale;

uniform int u_outline_pass;
uniform vec3 u_outline_colour;

// The UV editor's checker, in place of the base colour, on the part it
// shows: for looking at the layout on the part, never in a render.
uniform int u_checker;
uniform sampler2D t_checker;

// Material Preview: the scene's environment, and the display's exposure.
// Its lights are further down.
uniform int u_mode;
uniform sampler2D t_environment;
uniform float u_environment_levels;
uniform vec3 u_irradiance[9];
uniform float u_exposure;
uniform float u_ior;

//@MATERIAL@

// Cutaways (`docs/02` §3): up to eight analytic cutters, each as the matrix
// into its own space and its shape. A fragment inside one is not drawn. A
// mesh cutter is the renderer's alone and is not listed here.
const int MAX_CUTTERS = 8;
uniform int u_cutter_count;
uniform mat4 u_cutter_inverse[MAX_CUTTERS];
uniform int u_cutter_shape[MAX_CUTTERS];
// rgb and 1 for a cap colour of its own; w 0 caps in the part's colour.
uniform vec4 u_cutter_cap[MAX_CUTTERS];

bool inside_cutter(int shape, vec3 p) {
    if (shape == 0) return p.z > 0.0;
    if (shape == 1) return all(lessThan(abs(p), vec3(1.0)));
    if (shape == 2) return dot(p, p) < 1.0;
    if (shape == 3) return dot(p.xy, p.xy) < 1.0 && abs(p.z) < 1.0;
    return false;
}

vec2 transform_uv(vec2 uv, vec4 a, vec4 b) {
    // a = (scale.u, scale.v, pivot.u, pivot.v); b = (offset.u, offset.v, rotation, flips)
    // with flips' third bit for a rigid turn (`Mapping::rigid`).
    bool rigid = b.w >= 4.0;
    vec2 p = uv * a.xy;
    if (b.z != 0.0) {
        vec2 q = p - a.zw;
        vec2 scale = vec2(abs(a.x) < 1e-12 ? 1e-12 : a.x, abs(a.y) < 1e-12 ? 1e-12 : a.y);
        if (rigid) q /= scale;
        float s = sin(b.z);
        float c = cos(b.z);
        q = vec2(q.x * c - q.y * s, q.x * s + q.y * c);
        if (rigid) q *= scale;
        p = q + a.zw;
    }
    p += b.xy;
    float flips = mod(b.w, 4.0);
    if (mod(flips, 2.0) >= 1.0) p.x = -p.x;
    if (flips >= 2.0) p.y = -p.y;
    return p;
}

float channel_of(vec4 texel, int channel) {
    if (channel == 0) return texel.r;
    if (channel == 1) return texel.g;
    return texel.b;
}

vec3 encode_srgb(vec3 linear) {
    vec3 c = clamp(linear, 0.0, 1.0);
    return mix(c * 12.92, 1.055 * pow(c, vec3(1.0 / 2.4)) - 0.055, step(0.0031308, c));
}

vec3 backdrop(float film_y) {
    return mix(u_backdrop_top, u_backdrop_bottom, clamp(film_y, 0.0, 1.0));
}

const float PI = 3.14159265;

// The environment map's own projection: what made it (`environment_map`)
// and what reads it agree, and nothing else needs to.
vec2 equirect(vec3 d) {
    return vec2(atan(d.x, d.z) / (2.0 * PI) + 0.5, acos(clamp(d.y, -1.0, 1.0)) / PI);
}

vec3 environment(vec3 d, float roughness) {
    float lod = clamp(sqrt(roughness) * (u_environment_levels - 1.0), 0.0, u_environment_levels - 1.0);
    return textureLod(t_environment, equirect(d), lod).rgb;
}

// Irradiance from nine spherical-harmonic coefficients (Ramamoorthi and
// Hanrahan), as cosine-convolved radiance: divide by pi for a Lambertian
// surface's outgoing radiance.
vec3 irradiance(vec3 n) {
    return u_irradiance[0] * 0.886227
        + u_irradiance[1] * (1.023328 * n.y)
        + u_irradiance[2] * (1.023328 * n.z)
        + u_irradiance[3] * (1.023328 * n.x)
        + u_irradiance[4] * (0.858086 * n.x * n.y)
        + u_irradiance[5] * (0.858086 * n.y * n.z)
        + u_irradiance[6] * (0.247708 * (3.0 * n.z * n.z - 1.0))
        + u_irradiance[7] * (0.858086 * n.x * n.z)
        + u_irradiance[8] * (0.429043 * (n.x * n.x - n.y * n.y));
}

// The split-sum's directional albedo, by Karis's analytic fit: how much of
// a GGX lobe's reflection comes back, as scale and bias on F0.
vec2 environment_brdf(float roughness, float n_dot_v) {
    const vec4 c0 = vec4(-1.0, -0.0275, -0.572, 0.022);
    const vec4 c1 = vec4(1.0, 0.0425, 1.04, -0.04);
    vec4 r = roughness * c0 + c1;
    float a004 = min(r.x * r.x, exp2(-9.28 * n_dot_v)) * r.x + r.y;
    return vec2(-1.04, 1.04) * a004 + r.zw;
}

// The scene's lights, as `PreviewLights` packs them: five to a light.
//   0  where it is, or the way a sun's light travels; its kind: a panel,
//      a round panel, a bulb, a spot, a sun, a measured fitting
//   1  a panel's half width, or the way a spot or a fitting points; a
//      bulb's radius, the sine a sun's disc spans, a spot's outer cosine
//   2  a panel's half height; the tangent of half the angle its grid
//      spreads light over, nought without one, or a spot's inner cosine,
//      or which table is a fitting's
//   3  how bright: radiance, intensity, or a sun's illuminance; 1 where it
//      lights matte surfaces, 2 where gloss shows it, 4 where both of its
//      sides shine
//   4  a panel's falloff, its fade and its grid's gain, or how a spot's
//      edge falls
// Nothing is in their way: they cast no shadows here.
const int MAX_LIGHTS = 16;
uniform int u_light_count;
// Which of them light this part, a bit each.
uniform int u_light_mask;
uniform vec4 u_light[5 * MAX_LIGHTS];
// What measured fittings send at sixteen angles off their axis, four
// tables of them.
uniform vec4 u_light_web[16];

// What one edge of a shape adds to the light it sends to the origin, its
// ends given as directions (Heitz, Dupuy, Hill and Neubelt 2016, with
// Hill's fit for the angle between them).
vec3 edge_light(vec3 a, vec3 b) {
    float x = dot(a, b);
    float y = abs(x);
    float v = (0.8543985 + (0.4965155 + 0.0145206 * y) * y) / (3.4175940 + (4.1616724 + y) * y);
    return cross(a, b) * (x > 0.0 ? v : 0.5 * inversesqrt(max(1.0 - x * x, 1e-7)) - v);
}

// The light a panel, `c` away and `u` and `v` from its middle to its sides,
// sends onto a surface at the origin that faces `up`, as a share of what a
// whole sky as bright would: what is below the surface is cut off. A round
// one is drawn with twelve sides and the same area.
float panel_light(vec3 c, vec3 u, vec3 v, bool is_round, vec3 up) {
    vec2 at = is_round ? vec2(1.0233, 0.0) : vec2(1.0);
    vec2 turn = is_round ? vec2(0.8660254, 0.5) : vec2(0.0, 1.0);
    vec3 last = normalize(c + u * at.x + v * at.y);
    float last_high = dot(last, up);
    vec3 goes_under = vec3(0.0);
    vec3 comes_up = vec3(0.0);
    float sum = 0.0;
    for (int i = is_round ? 12 : 4; i > 0; i--) {
        at = vec2(at.x * turn.x - at.y * turn.y, at.x * turn.y + at.y * turn.x);
        vec3 next = normalize(c + u * at.x + v * at.y);
        float high = dot(next, up);
        if (last_high > 0.0 || high > 0.0) {
            vec3 a = last;
            vec3 b = next;
            if (last_high <= 0.0) {
                a = normalize(mix(last, next, last_high / (last_high - high)));
                comes_up = a;
            }
            if (high <= 0.0) {
                b = normalize(mix(last, next, last_high / (last_high - high)));
                goes_under = b;
            }
            sum += dot(edge_light(a, b), up);
        }
        last = next;
        last_high = high;
    }
    // Along the surface, from where it goes under to where it comes up.
    sum += dot(edge_light(goes_under, comes_up), up);
    return abs(sum);
}

// The gloss lobe: GGX about the reflected view, as a cosine lobe pressed
// narrow, `wide` across in and out of the plane the view and the normal
// lie in. `frame` has the two ways across and the reflected view.
vec3 in_lobe(vec3 d, mat3 frame, vec2 wide) {
    vec3 q = d * frame;
    return vec3(q.xy / wide, q.z);
}

float lobe_at(vec3 d, mat3 frame, vec2 wide) {
    vec3 q = in_lobe(d, frame, wide);
    float l = dot(q, q);
    return max(q.z, 0.0) / (PI * wide.x * wide.y * l * l);
}

// The share of it that a panel fills.
float lobe_over(vec3 c, vec3 u, vec3 v, bool is_round, mat3 frame, vec2 wide) {
    return panel_light(in_lobe(c, frame, wide), in_lobe(u, frame, wide), in_lobe(v, frame, wide), is_round, vec3(0.0, 0.0, 1.0));
}

// GGX itself, which the renderers' gloss is: what a light along `way` shows
// for each unit of it that falls on the surface, as a share of `all` that
// the lobe sends back.
float ggx(vec3 way, vec3 normal, vec3 view, float alpha, float all_) {
    float n_dot_l = clamp(dot(normal, way), 1e-3, 1.0);
    float n_dot_v = clamp(dot(normal, view), 1e-3, 1.0);
    float n_dot_h = clamp(dot(normal, normalize(way + view)), 0.0, 1.0);
    float square = alpha * alpha;
    float d = 1.0 - n_dot_h * n_dot_h * (1.0 - square);
    float masked = 0.5 / (n_dot_l * mix(n_dot_v, 1.0, alpha) + n_dot_v * mix(n_dot_l, 1.0, alpha));
    return square * masked / (PI * d * d * all_);
}

// What the pressed lobe is short of GGX far from the highlight, where GGX
// goes on faintly to the surface's edge: seen where a light is strong.
float ggx_past(vec3 way, vec3 normal, vec3 view, float alpha, float all_, mat3 frame, vec2 wide) {
    return max(ggx(way, normal, view, alpha, all_) - lobe_at(way, frame, wide) / max(dot(normal, way), 0.05), 0.0);
}

// How bright a panel's face is at `at`, -1 to 1 across it each way, against
// its average (`AreaLight::face`).
float panel_face(vec2 at, vec4 shape, bool is_round) {
    vec2 square = at * at;
    float mean = 1.0 - shape.x / 3.0;
    float edge = is_round
        ? (1.0 - shape.x * min(square.x + square.y, 1.0)) / (1.0 - 0.5 * shape.x)
        : (1.0 - shape.x * square.x) * (1.0 - shape.x * square.y) / (mean * mean);
    float along = 0.5 * (1.0 - at.y * sign(shape.y));
    return edge * (1.0 - abs(shape.y) * along) / (1.0 - 0.5 * abs(shape.y));
}

// What the lights bring to the surface here. `matte` is the light falling
// on it, as `irradiance` gives the environment's, and `gloss` and `coat`
// what shows in its gloss and its coat's, as `environment` does.
void lights_here(vec3 normal, vec3 view, float rough, float coat_rough, bool coated, out vec3 matte, out vec3 gloss, out vec3 coat) {
    matte = vec3(0.0);
    gloss = vec3(0.0);
    coat = vec3(0.0);
    vec3 reflected = reflect(-view, normal);
    vec3 sideways = cross(reflected, normal);
    if (dot(sideways, sideways) < 1e-8) sideways = cross(reflected, abs(reflected.y) < 0.9 ? vec3(0.0, 1.0, 0.0) : vec3(1.0, 0.0, 0.0));
    sideways = normalize(sideways);
    mat3 frame = mat3(cross(sideways, reflected), sideways, reflected);
    // Near the mirror direction GGX of this alpha is the pressed lobe twice
    // as wide, and with an alpha of one about the cosine lobe itself; seen
    // at a slant it narrows across, which draws highlights out.
    float alpha = rough * rough;
    float coat_alpha = coat_rough * coat_rough;
    vec2 slant = vec2(1.0, clamp(dot(normal, view), 0.05, 1.0));
    vec2 wide = max(2.0 * alpha / (1.0 + alpha * alpha), 2e-3) * slant;
    vec2 coat_wide = max(2.0 * coat_alpha / (1.0 + coat_alpha * coat_alpha), 2e-3) * slant;
    float n_dot_v = clamp(dot(normal, view), 1e-4, 1.0);
    vec2 back = environment_brdf(rough, n_dot_v);
    float all_ = max(back.x + back.y, 0.05);
    back = environment_brdf(coat_rough, n_dot_v);
    float coat_all = max(back.x + back.y, 0.05);

    for (int i = 0; i < u_light_count; i++) {
        if ((u_light_mask & (1 << i)) == 0) continue;
        vec4 place = u_light[5 * i];
        vec4 first = u_light[5 * i + 1];
        vec4 second = u_light[5 * i + 2];
        vec4 bright = u_light[5 * i + 3];
        vec4 shape = u_light[5 * i + 4];
        int kind = int(place.w + 0.5);
        int shows = int(bright.w + 0.5);
        if (kind <= 1) {
            bool is_round = kind == 1;
            vec3 c = place.xyz - v_world;
            vec2 half_ = vec2(length(first.xyz), length(second.xyz));
            vec3 u = first.xyz / half_.x;
            vec3 v = second.xyz / half_.y;
            vec3 face = cross(u, v);
            // How far in front of it the surface is.
            float off = -dot(c, face);
            if (off <= 0.0 && (shows & 4) == 0) continue;
            float side = off > 0.0 ? -1.0 : 1.0;
            off = max(abs(off), 1e-4 * (half_.x + half_.y));
            float high = dot(normal, c);
            float reach = abs(dot(normal, first.xyz)) + abs(dot(normal, second.xyz));
            if (high + reach <= 0.0) continue;
            // Of a panel behind a grid, only the part across from here sends
            // light this way, and the further aside the less of it.
            vec2 size = half_;
            vec2 middle = vec2(0.0);
            float through = 1.0;
            if (second.w > 0.0) {
                vec2 facing = -vec2(dot(c, u), dot(c, v));
                vec2 low = max(-half_, facing - second.w * off);
                vec2 top = min(half_, facing + second.w * off);
                size = 0.5 * (top - low);
                if (size.x <= 0.0 || size.y <= 0.0) continue;
                middle = 0.5 * (top + low);
                vec2 aside = (middle - facing) / off;
                float spread = 0.2725 * dot(size, size) / (off * off);
                through = max(second.w - sqrt(dot(aside, aside) + spread / (1.0 + 0.734 * spread)), 0.0) * shape.z;
            }
            bool whole = is_round && size == half_;
            vec3 to = c + u * middle.x + v * middle.y;
            // A disc as the square as large.
            float square = whole ? 0.8862269 : 1.0;
            vec3 falls = bright.rgb * (PI * through * panel_light(to, u * (size.x * square), v * (size.y * square), false, normal));
            if ((shows & 1) != 0) matte += falls;
            if ((shows & 2) != 0) {
                // Where on it the reflected view lands, or the nearest edge.
                float towards = dot(reflected, face) * side;
                vec2 met = middle / half_;
                if (towards > 1e-4) {
                    vec3 landed = reflected * (off / towards) - to;
                    met = (middle + clamp(vec2(dot(landed, u), dot(landed, v)), -size, size)) / half_;
                    if (is_round) met /= max(length(met), 1.0);
                }
                // Gloss shows how bright the panel is there; the wider its
                // lobe, the more it is the panel's average.
                float there = panel_face(met, shape, is_round);
                float ahead = 1.0;
                if (second.w > 0.0) {
                    vec3 way = normalize(c + first.xyz * met.x + second.xyz * met.y);
                    float cosine = max(abs(dot(way, face)), 1e-4);
                    ahead = max(second.w - sqrt(max(1.0 - cosine * cosine, 0.0)) / cosine, 0.0) * shape.z;
                }
                float over = length(to) / min(size.x, size.y);
                float above = clamp((high + reach) / max(2.0 * reach, 1e-6), 0.0, 1.0);
                float blur = min(wide.x * over, 1.0);
                gloss += bright.rgb * (mix(there, 1.0, blur) * mix(ahead, through, blur) * mix(1.0, above, wide.x) * lobe_over(to, u * size.x, v * size.y, whole, frame, wide));
                gloss += falls * ggx_past(normalize(to), normal, view, alpha, all_, frame, wide);
                if (coated) {
                    blur = min(coat_wide.x * over, 1.0);
                    coat += bright.rgb * (mix(there, 1.0, blur) * mix(ahead, through, blur) * mix(1.0, above, coat_wide.x) * lobe_over(to, u * size.x, v * size.y, whole, frame, coat_wide));
                    coat += falls * ggx_past(normalize(to), normal, view, coat_alpha, coat_all, frame, coat_wide);
                }
            }
        } else {
            vec3 way = -place.xyz;
            vec3 light = bright.rgb;
            // The square of the sine of half the angle it spans.
            float span = first.w * first.w;
            if (kind != 4) {
                vec3 c = place.xyz - v_world;
                float square = max(dot(c, c), 1e-12);
                way = c * inversesqrt(square);
                light /= square;
                span = kind == 2 ? min(span / square, 0.96) : 0.0;
                float cosine = -dot(way, first.xyz);
                if (kind == 3) {
                    float t = clamp((cosine - first.w) / max(second.w - first.w, 1e-6), 0.0, 1.0);
                    light *= t > 0.0 ? pow(t * t * (3.0 - 2.0 * t), shape.x) : 0.0;
                } else if (kind == 5) {
                    float step_ = sqrt(acos(clamp(cosine, -1.0, 1.0)) / PI) * 15.0;
                    int below = min(int(step_), 14);
                    int table = 16 * int(second.w + 0.5) + below;
                    light *= mix(u_light_web[table >> 2][table & 3], u_light_web[(table + 1) >> 2][(table + 1) & 3], step_ - float(below));
                }
            }
            float high = dot(normal, way);
            float sine = sqrt(span);
            if (high + sine <= 0.0) continue;
            vec3 falls = light * max(high, 0.0);
            if ((shows & 1) != 0) matte += falls;
            if ((shows & 2) == 0) continue;
            if (sine > 0.04) {
                // Large enough to see the shape of: a round panel, its face
                // this way, as bright as its disc.
                float above = clamp((high + sine) / max(2.0 * sine, 0.1), 0.0, 1.0);
                vec3 u = normalize(cross(way, abs(way.y) < 0.9 ? vec3(0.0, 1.0, 0.0) : vec3(1.0, 0.0, 0.0)));
                vec3 v = cross(u, way);
                float size = sqrt(span / (1.0 - span));
                vec3 radiance = light * (above / (PI * span));
                gloss += radiance * lobe_over(way, u * size, v * size, true, frame, wide);
                gloss += falls * ggx_past(way, normal, view, alpha, all_, frame, wide);
                if (coated) {
                    coat += radiance * lobe_over(way, u * size, v * size, true, frame, coat_wide);
                    coat += falls * ggx_past(way, normal, view, coat_alpha, coat_all, frame, coat_wide);
                }
            } else {
                // A point, its highlight no finer than the picture can show.
                // A mirror shows none of one without a size, as in the
                // render.
                float least = 0.25 * max(span, 1e-4);
                if (span > 0.0 || alpha >= 1e-3) gloss += falls * ggx(way, normal, view, sqrt(alpha * alpha + least), all_);
                if (coated && (span > 0.0 || coat_alpha >= 1e-3)) coat += falls * ggx(way, normal, view, sqrt(coat_alpha * coat_alpha + least), coat_all);
            }
        }
    }
}

// Khronos PBR Neutral on linear sRGB: Camera's too, a new project's, for
// every colour that fits the screen.
vec3 pbr_neutral(vec3 color) {
    const float start = 0.8 - 0.04;
    const float desaturation = 0.15;
    float x = min(color.r, min(color.g, color.b));
    float offset = x < 0.08 ? x - 6.25 * x * x : 0.04;
    color -= offset;
    float peak = max(color.r, max(color.g, color.b));
    if (peak < start) return color;
    const float d = 1.0 - start;
    float new_peak = 1.0 - d * d / (peak + d - start);
    color *= new_peak / peak;
    float g = 1.0 - 1.0 / (desaturation * (peak - new_peak) + 1.0);
    return mix(color, vec3(new_peak), g);
}

vec3 display(vec3 rendering) {
    return encode_srgb(pbr_neutral(max(u_ap1_to_srgb * rendering * u_exposure, vec3(0.0))));
}

// Labels (`docs/01` §1.11): up to four, bottom to top, each its artwork
// premultiplied by its coverage and clear past its edges, placed as the
// renderer's `Mapping::project` places it and laid over the surface as its
// `shade` lays it - colour by coverage, foil as metal, its own roughness.
uniform int u_label_count;
uniform sampler2D t_label0;
uniform sampler2D t_label1;
uniform sampler2D t_label2;
uniform sampler2D t_label3;
uniform sampler2D t_label4;
uniform sampler2D t_label5;
uniform sampler2D t_label6;
uniform sampler2D t_label7;
// projection (0 UV, 1 planar, 2 cylindrical, 3 spherical), axis (x, y, z),
// sized in scene units, colour-managed artwork.
uniform ivec4 u_label_mode[8];
// Two each, as `transform_uv` takes them.
uniform vec4 u_label_uv[16];
// opacity, roughness, foil.
uniform vec4 u_label_finish[8];

vec2 label_frame(int i) {
    ivec4 mode = u_label_mode[i];
    if (mode.x == 0) return v_uv;
    vec3 p = mode.z == 1 ? v_object * u_object_scale : v_object;
    // The two components across the axis, then the one along it.
    vec3 q = mode.y == 0 ? p.yzx : (mode.y == 1 ? p.xzy : p);
    if (mode.x == 1) return q.xy;
    if (mode.x == 2) return vec2(atan(q.y, q.x) / (2.0 * PI) + 0.5, q.z);
    float r = length(p);
    if (r < 1e-6) return vec2(0.0, 0.5);
    vec3 d = p / r;
    return vec2(atan(d.z, d.x) / (2.0 * PI) + 0.5, acos(clamp(d.y, -1.0, 1.0)) / PI);
}

void lay_label(sampler2D artwork, int i, inout vec3 base, inout float metal, inout float rough, inout float transmission) {
    vec4 texel = texture(artwork, transform_uv(label_frame(i), u_label_uv[2 * i], u_label_uv[2 * i + 1]));
    vec3 colour = u_label_mode[i].w == 1 ? u_srgb_to_ap1 * texel.rgb : texel.rgb;
    float opacity = u_label_finish[i].x;
    float alpha = clamp(texel.a, 0.0, 1.0) * opacity;
    base = base * (1.0 - alpha) + colour * opacity;
    metal = metal * (1.0 - alpha) + (u_label_finish[i].z > 0.5 ? alpha : 0.0);
    rough = rough * (1.0 - alpha) + u_label_finish[i].y * alpha;
    transmission *= 1.0 - alpha;
}

void main() {
    out_through = vec4(0.0);
    for (int i = 0; i < u_cutter_count; i++) {
        if (inside_cutter(u_cutter_shape[i], (u_cutter_inverse[i] * vec4(v_world, 1.0)).xyz)) discard;
    }
    if (u_outline_pass == 1) {
        out_colour = vec4(u_outline_colour, 1.0);
        return;
    }
    vec3 view = u_orthographic == 1 ? -u_forward : normalize(u_eye - v_world);
    vec3 normal = normalize(v_normal);
    // The inside of a solid, seen where a cutter has opened it. The renderer
    // draws the cap at the cut itself; here it is the far wall, flat-lit in
    // the cap's colour, which reads the same from the front and costs
    // nothing.
    if (u_cutter_count > 0 && dot(normal, view) < 0.0) {
        vec3 cap = u_base;
        for (int i = 0; i < u_cutter_count; i++) {
            if (u_cutter_cap[i].w > 0.5) { cap = u_cutter_cap[i].rgb; break; }
        }
        vec3 lit = cap * (mix(u_ground, u_sky, 0.75) * 0.62 + vec3(0.42 * max(dot(view, u_key), 0.0) + 0.14));
        out_colour = vec4(encode_srgb(u_ap1_to_srgb * lit), 1.0);
        return;
    }
    // A medium whose density a Volume Map varies: march the grid through
    // the part along the view, and let the backdrop through by what it does
    // not stop, lit where it scatters. What the preview does for a uniform
    // cloudy volume, with the density read along the way.
    if (u_volume == 1) {
        vec3 dir = -view;
        vec3 o = (u_model_inverse * vec4(v_world, 1.0)).xyz;
        vec3 d = (u_model_inverse * vec4(dir, 0.0)).xyz;
        vec3 inv = 1.0 / d;
        vec3 ta = (u_object_low - o) * inv;
        vec3 tb = (u_object_low + u_object_size - o) * inv;
        vec3 far_ = max(ta, tb);
        float t_exit = max(min(min(far_.x, far_.y), far_.z), 0.0);
        // Front to back: each step adds what it scatters towards the eye,
        // dimmed by what lies in front of it, and lit by the key through a
        // few taps of the medium towards it — enough self-shadowing that a
        // cloud reads as a volume rather than a cut-out.
        const int STEPS = 64;
        const int TAPS = 4;
        float dt = t_exit / float(STEPS);
        vec3 key = (u_model_inverse * vec4(u_key, 0.0)).xyz;
        float reach = 0.25 * length(u_object_size) / max(length(key), 1e-6);
        float tap = reach / float(TAPS);
        vec3 ambient = mix(u_ground, u_sky, 0.75) * 0.45;
        vec3 gathered = vec3(0.0);
        float kept = 1.0;
        for (int i = 0; i < STEPS; i++) {
            vec3 p = o + d * ((float(i) + 0.5) * dt);
            float density = texture(t_volume, (p - u_object_low) / u_object_size).r;
            if (density <= 0.0) continue;
            float stopped = 1.0 - exp(-density * u_volume_extinction * dt);
            float towards_key = 0.0;
            for (int j = 1; j <= TAPS; j++) {
                towards_key += texture(t_volume, (p + key * (float(j) * tap) - u_object_low) / u_object_size).r;
            }
            float lit_by_key = exp(-towards_key * u_volume_extinction * tap);
            gathered += kept * stopped * u_volume_albedo * (ambient + vec3(0.55 * lit_by_key));
            kept *= 1.0 - stopped;
            if (kept < 0.004) break;
        }
        float film_y = 1.0 - (gl_FragCoord.y - u_viewport_px.y) / u_viewport_px.w;
        vec3 colour = backdrop(film_y) * kept + gathered;
        out_colour = vec4(encode_srgb(u_ap1_to_srgb * colour), 1.0);
        return;
    }
    // Facing the camera, as the ray tracer's `facing_forward` makes it.
    if (dot(normal, view) < 0.0) normal = -normal;

#ifdef FS_MATERIAL
    // The material's own program, written out by `procedural_gpu`.
    vec3 fs_base;
    float fs_metal, fs_rough, fs_height;
    // The part as its placement has the material read it (`Placement::place`):
    // labels, drawn above, read it as it is.
    fs_in_object = u_place_rows * (v_object * u_object_scale - u_place_offset);
    fs_in_generated = (v_object - u_generated_centre) / u_generated_half * 0.5 + 0.5;
    fs_in_uv = v_uv;
    fs_in_object_normal = normalize(u_place_rows * normalize(v_object_normal));
    fs_in_position = v_world;
    fs_in_normal = normal;
    vec3 fs_true = normalize(cross(dFdx(v_world), dFdy(v_world)));
    fs_in_true_normal = dot(fs_true, view) < 0.0 ? -fs_true : fs_true;
    fs_in_incoming = view;
    fs_in_backfacing = gl_FrontFacing ? 0.0 : 1.0;
    fs_in_object_location = u_object_location;
    fs_in_object_random = u_object_random;
    fs_in_object_color = u_object_color;
    fs_in_object_number = u_object_number;
    fs_material(fs_base, fs_metal, fs_rough, fs_height);
#ifdef FS_HEIGHT
    // The renderer's N - grad h, with the gradient from how the height and
    // the position change across the pixel (Mikkelsen's surface gradient).
    {
        vec3 dpdx = dFdx(v_world);
        vec3 dpdy = dFdy(v_world);
        float dhdx = dFdx(fs_height);
        float dhdy = dFdy(fs_height);
        vec3 r1 = cross(dpdy, normal);
        vec3 r2 = cross(normal, dpdx);
        float det = dot(dpdx, r1);
        vec3 surface_gradient = sign(det) * (dhdx * r1 + dhdy * r2);
        vec3 bumped = normalize(abs(det) * normal - surface_gradient);
        if (dot(bumped, view) > 1e-4) normal = bumped;
    }
#endif
#endif

    // A normal map, in the frame the UVs run in — the same frame the ray
    // tracer decodes against (`surface_bump.rs`), found here from how the
    // position and the UV change across the pixel rather than from stored
    // tangents: the tangent along u, the bitangent towards decreasing v,
    // because v runs down the image and green means up.
    if (u_normal_texture == 1) {
        vec2 uv = transform_uv(v_uv, u_normal_uv[0], u_normal_uv[1]);
        vec3 dp1 = dFdx(v_world);
        vec3 dp2 = dFdy(v_world);
        vec2 duv1 = dFdx(uv);
        vec2 duv2 = dFdy(uv);
        float det = duv1.x * duv2.y - duv1.y * duv2.x;
        vec3 mesh_t = v_tangent.xyz - normal * dot(normal, v_tangent.xyz);
        if (dot(mesh_t, mesh_t) > 1e-20) {
            // The mesh's own frame, smooth across triangles, as the ray
            // tracer uses it: the bitangent is the handedness times n x t.
            vec3 t = normalize(mesh_t);
            vec3 b = cross(normal, t) * (v_tangent.w < 0.0 ? -1.0 : 1.0);
            vec3 m = texture(t_normal, uv).rgb * 2.0 - 1.0;
            vec3 bumped = normalize(t * m.x + b * m.y + normal * max(m.z, 1e-4));
            if (dot(bumped, view) > 1e-4) normal = bumped;
        } else if (abs(det) > 1e-12) {
            vec3 dpdu = (dp1 * duv2.y - dp2 * duv1.y) / det;
            vec3 dpdv = (dp2 * duv1.x - dp1 * duv2.x) / det;
            vec3 t = dpdu - normal * dot(normal, dpdu);
            vec3 b = dpdv - normal * dot(normal, dpdv);
            if (dot(t, t) > 1e-20 && dot(b, b) > 1e-20) {
                t = normalize(t);
                b = -normalize(b);
                vec3 m = texture(t_normal, uv).rgb * 2.0 - 1.0;
                vec3 bumped = normalize(t * m.x + b * m.y + normal * max(m.z, 1e-4));
                // Never turned away from the eye: that is a surface inside
                // out, not a detail on it.
                if (dot(bumped, view) > 1e-4) normal = bumped;
            }
        }
    }

    vec3 base_colour = u_base;
    if (u_base_texture == 1) {
        vec3 texel = texture(t_base, transform_uv(v_uv, u_base_uv[0], u_base_uv[1])).rgb;
        base_colour = u_base_scale * (u_srgb_to_ap1 * texel);
    }
    float metalness = u_metalness;
    if (u_metal_channel >= 0) {
        metalness = u_metal_scale * channel_of(texture(t_metal, transform_uv(v_uv, u_metal_uv[0], u_metal_uv[1])), u_metal_channel);
    }
    float roughness_in = u_roughness;
    if (u_rough_channel >= 0) {
        roughness_in = u_rough_scale * channel_of(texture(t_rough, transform_uv(v_uv, u_rough_uv[0], u_rough_uv[1])), u_rough_channel);
    }

    vec3 emission = u_emission;
    if (u_emission_texture == 1) {
        vec3 texel = texture(t_emission, transform_uv(v_uv, u_emission_uv[0], u_emission_uv[1])).rgb;
        emission = u_emission_scale * (u_srgb_to_ap1 * texel);
        // The UV editor's checker is drawn in place of this picture too.
        if (u_checker == 1) emission = vec3(0.0);
    }

#ifdef FS_BASE
    base_colour = fs_base;
#endif
#ifdef FS_METAL
    metalness = fs_metal;
#endif
#ifdef FS_ROUGH
    roughness_in = fs_rough;
#endif

    float transmission_in = u_transmission;
    if (u_label_count > 0) lay_label(t_label0, 0, base_colour, metalness, roughness_in, transmission_in);
    if (u_label_count > 1) lay_label(t_label1, 1, base_colour, metalness, roughness_in, transmission_in);
    if (u_label_count > 2) lay_label(t_label2, 2, base_colour, metalness, roughness_in, transmission_in);
    if (u_label_count > 3) lay_label(t_label3, 3, base_colour, metalness, roughness_in, transmission_in);
    if (u_label_count > 4) lay_label(t_label4, 4, base_colour, metalness, roughness_in, transmission_in);
    if (u_label_count > 5) lay_label(t_label5, 5, base_colour, metalness, roughness_in, transmission_in);
    if (u_label_count > 6) lay_label(t_label6, 6, base_colour, metalness, roughness_in, transmission_in);
    if (u_label_count > 7) lay_label(t_label7, 7, base_colour, metalness, roughness_in, transmission_in);
    if (u_checker == 1) {
        base_colour = u_srgb_to_ap1 * texture(t_checker, v_checker_uv).rgb;
        metalness = 0.0;
        roughness_in = 0.6;
        transmission_in = 0.0;
    }

    vec3 base = base_colour * clamp(u_base_weight, 0.0, 1.0);

    if (u_mode == 2) {
        // Material Preview: the environment's light by the split sum, and
        // the lights' as more of the same.
        float metal = clamp(metalness, 0.0, 1.0);
        float rough = clamp(roughness_in, 0.02, 1.0);
        float n_dot_v = clamp(dot(normal, view), 1e-4, 1.0);
        vec3 reflected = reflect(-view, normal);
        float f0_dielectric = pow((u_ior - 1.0) / (u_ior + 1.0), 2.0) * clamp(u_specular_weight, 0.0, 1.0);
        vec3 f0 = mix(vec3(f0_dielectric), base, metal);
        vec2 ab = environment_brdf(rough, n_dot_v);
        float coat = clamp(u_coat_weight, 0.0, 1.0);
        float coat_rough = clamp(u_coat_roughness, 0.02, 1.0);
        vec3 light = irradiance(normal);
        vec3 shine = environment(reflected, rough);
        vec3 coat_shine = vec3(0.0);
        if (coat > 0.0) coat_shine = environment(reflected, coat_rough);
        vec3 matte = vec3(0.0), gloss = vec3(0.0), coat_gloss = vec3(0.0);
        if (u_light_count > 0) {
            lights_here(normal, view, rough, coat_rough, coat > 0.0, matte, gloss, coat_gloss);
            light += matte;
            shine += gloss;
            coat_shine += coat_gloss;
        }
        vec3 mirror = f0 * ab.x + ab.y * (metal > 0.5 ? 1.0 : clamp(u_specular_weight, 0.0, 1.0));
        vec3 specular = shine * mirror;
        vec3 kept = 1.0 - (f0 * ab.x + ab.y);
        vec3 diffuse = base * (1.0 - metal) * light / PI * kept;
        vec3 colour = diffuse + specular;
        float transmission = clamp(transmission_in, 0.0, 1.0) * (1.0 - metal);
        if (transmission > 0.0 && u_see_through == 1) {
            // Drawn over what is behind it: the parts inside a clear housing
            // and the backdrop past it come through, tinted, by the blend.
            colour = mix(colour, u_cloud * light / PI * kept + specular, transmission);
            out_through = vec4(pow(max(u_transmission_colour * kept, vec3(0.0)), vec3(1.0 / 2.2)) * transmission, 1.0);
        } else if (transmission > 0.0) {
            // Through the part: the environment along the refracted view,
            // once, tinted - not a path through glass, but what it shows.
            vec3 through = refract(-view, normal, 1.0 / max(u_ior, 1.0001));
            if (dot(through, through) < 1e-6) through = reflected;
            vec3 behind = environment(through, rough) * u_transmission_colour + u_cloud * light / PI;
            colour = mix(colour, behind * kept + specular, transmission);
        }
        float coated = 0.0;
        if (coat > 0.0) {
            vec2 cab = environment_brdf(coat_rough, n_dot_v);
            coated = coat * (0.04 * cab.x + cab.y);
            colour = colour * (1.0 - coated) + coat_shine * coated;
        }
        colour += emission;
        out_colour = vec4(display(colour), 1.0);
        if (transmission > 0.0 && u_see_through == 1 && u_light_count > 0) {
            // A softbox in both faces of a pane, over what is behind it: the
            // blend adds colours already made for the screen, and would be
            // white long before their light is. What the lights bring here
            // takes its share of what comes through, which is close to
            // adding the light itself.
            vec3 lamps = mix(base * (1.0 - metal), u_cloud, transmission) * matte / PI * kept + gloss * mirror;
            lamps = lamps * (1.0 - coated) + coat_gloss * coated;
            out_through.rgb *= 1.0 - clamp(out_colour.rgb - display(max(colour - lamps, vec3(0.0))), 0.0, 1.0);
        }
        return;
    }

    vec3 hemisphere = mix(u_ground, u_sky, 0.5 + 0.5 * normal.y);
    float key = max(dot(normal, u_key), 0.0);
    float fill = max(dot(normal, u_fill), 0.0);
    vec3 lighting = hemisphere * 0.62 + vec3(key * 0.42 + fill * 0.14);
    vec3 colour = base * lighting;

    float roughness = max(clamp(roughness_in, 0.02, 1.0), clamp(u_coat_roughness, 0.0, 1.0) * u_coat_weight);
    vec3 half_ = u_key + view;
    half_ = length(half_) > 0.0 ? normalize(half_) : normal;
    float cosine = dot(normal, half_);
    float weight = clamp(u_specular_weight, 0.0, 1.0) * (1.0 - roughness * 0.8);
    if (cosine > 0.0 && weight > 0.0) {
        float exponent = min(2.0 / max(roughness * roughness, 1e-4), 2048.0);
        vec3 tint = mix(vec3(1.0), base, clamp(metalness, 0.0, 1.0));
        colour += tint * (pow(cosine, exponent) * weight * 0.9);
    }

    float facing = clamp(abs(dot(normal, view)), 0.0, 1.0);
    float fresnel = (1.0 - facing) * (1.0 - facing);
    float rim = max(dot(normal, u_rim), 0.0);
    colour += vec3(fresnel * fresnel * (0.10 + 0.14 * rim));

    float transmission = clamp(transmission_in, 0.0, 1.0);
    if (transmission > 0.0 && u_see_through == 1) {
        colour = mix(colour, u_cloud * lighting, transmission * 0.8);
        out_through = vec4(pow(max(u_transmission_colour, vec3(0.0)), vec3(1.0 / 2.2)) * (transmission * 0.8), 1.0);
    } else if (transmission > 0.0) {
        float film_y = 1.0 - (gl_FragCoord.y - u_viewport_px.y) / u_viewport_px.w;
        vec3 behind = backdrop(film_y) * u_transmission_colour;
        colour = mix(colour, behind + u_cloud * lighting, transmission * 0.8);
    }
    colour += emission;

    out_colour = vec4(encode_srgb(u_ap1_to_srgb * colour), 1.0);
}
"#;

const BACKDROP_VERTEX: &str = r#"
out float v_film_y;
void main() {
    // One triangle that covers the viewport.
    vec2 corner = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
    v_film_y = 1.0 - corner.y;
    gl_Position = vec4(corner * 2.0 - 1.0, 0.0, 1.0);
}
"#;

const BACKDROP_FRAGMENT: &str = r#"
in float v_film_y;
out vec4 out_colour;
uniform vec3 u_backdrop_top;
uniform vec3 u_backdrop_bottom;
uniform mat3 u_ap1_to_srgb;
uniform int u_mode;
uniform mat4 u_inverse_view_projection;
uniform vec4 u_viewport_px;
uniform sampler2D t_environment;
uniform sampler2D t_background;
uniform int u_background_on_film;
uniform float u_environment_levels;
uniform float u_exposure;
const float PI = 3.14159265;
vec3 encode_srgb(vec3 linear) {
    vec3 c = clamp(linear, 0.0, 1.0);
    return mix(c * 12.92, 1.055 * pow(c, vec3(1.0 / 2.4)) - 0.055, step(0.0031308, c));
}
vec3 pbr_neutral(vec3 color) {
    const float start = 0.8 - 0.04;
    const float desaturation = 0.15;
    float x = min(color.r, min(color.g, color.b));
    float offset = x < 0.08 ? x - 6.25 * x * x : 0.04;
    color -= offset;
    float peak = max(color.r, max(color.g, color.b));
    if (peak < start) return color;
    const float d = 1.0 - start;
    float new_peak = 1.0 - d * d / (peak + d - start);
    color *= new_peak / peak;
    float g = 1.0 - 1.0 / (desaturation * (peak - new_peak) + 1.0);
    return mix(color, vec3(new_peak), g);
}
void main() {
    if (u_mode == 2) {
        // The environment behind the model, softened as a lookdev view has
        // it, so the model reads against it.
        vec2 ndc = vec2((gl_FragCoord.x - u_viewport_px.x) / u_viewport_px.z, (gl_FragCoord.y - u_viewport_px.y) / u_viewport_px.w) * 2.0 - 1.0;
        vec4 near_ = u_inverse_view_projection * vec4(ndc, -1.0, 1.0);
        vec4 far_ = u_inverse_view_projection * vec4(ndc, 1.0, 1.0);
        vec3 d = normalize(far_.xyz / far_.w - near_.xyz / near_.w);
        vec2 uv = vec2(atan(d.x, d.z) / (2.0 * PI) + 0.5, acos(clamp(d.y, -1.0, 1.0)) / PI);
        if (u_background_on_film == 1) {
            uv = vec2((gl_FragCoord.x - u_viewport_px.x) / u_viewport_px.z, 1.0 - (gl_FragCoord.y - u_viewport_px.y) / u_viewport_px.w);
        }
        vec3 radiance = textureLod(t_background, uv, 0.0).rgb;
        out_colour = vec4(encode_srgb(pbr_neutral(max(u_ap1_to_srgb * radiance * u_exposure, vec3(0.0)))), 1.0);
        return;
    }
    vec3 colour = mix(u_backdrop_top, u_backdrop_bottom, clamp(v_film_y, 0.0, 1.0));
    out_colour = vec4(encode_srgb(u_ap1_to_srgb * colour), 1.0);
}
"#;

/// The parts into the depth buffer, before they are shaded.
const DEPTH_VERTEX: &str = r#"
layout(location = 0) in vec3 a_position;
uniform mat4 u_model;
uniform mat4 u_view_projection;
void main() {
    vec4 clip = u_view_projection * (u_model * vec4(a_position, 1.0));
    // Pushed a hair away from the eye, so that what is in front still wins
    // the depth test when it is drawn for the eye.
    clip.z += 2e-5 * clip.w;
    gl_Position = clip;
}
"#;

const DEPTH_FRAGMENT: &str = r#"
out vec4 out_colour;
void main() {
    out_colour = vec4(0.0);
}
"#;

const LINES_VERTEX: &str = r#"
layout(location = 0) in vec3 a_position;
uniform mat4 u_model;
uniform mat4 u_view_projection;
void main() {
    vec4 clip = u_view_projection * u_model * vec4(a_position, 1.0);
    // Pulled a hair towards the eye, so an edge wins the depth test against
    // the faces it borders.
    clip.z -= 2e-5 * clip.w;
    gl_Position = clip;
}
"#;

const LINES_FRAGMENT: &str = r#"
out vec4 out_colour;
uniform vec4 u_colour;
void main() {
    out_colour = u_colour;
}
"#;

const SHADOW_CASTER_VERTEX: &str = r#"
layout(location = 0) in vec3 a_position;
uniform mat4 u_model;
uniform vec3 u_footprint;
uniform float u_plane;
uniform vec2 u_skew;
out float v_height;
void main() {
    vec4 world = u_model * vec4(a_position, 1.0);
    v_height = world.y - u_plane;
    // Onto the floor along the light — straight down when it has no lean —
    // and into the footprint: x across, z up the map.
    vec2 ground = world.xz + u_skew * max(v_height, 0.0);
    gl_Position = vec4((ground.x - u_footprint.x) / u_footprint.z, (ground.y - u_footprint.y) / u_footprint.z, 0.0, 1.0);
}
"#;

const SHADOW_CASTER_FRAGMENT: &str = r#"
in float v_height;
uniform float u_falloff;
uniform float u_contact_falloff;
out vec4 out_colour;
void main() {
    float h = max(v_height, 0.0);
    float overhead = clamp(1.0 - h / u_falloff, 0.0, 1.0);
    float contact = clamp(1.0 - h / u_contact_falloff, 0.0, 1.0);
    out_colour = vec4(overhead, contact * contact, 0.0, 0.0);
}
"#;

const SHADOW_BLUR_VERTEX: &str = r#"
out vec2 v_uv;
void main() {
    vec2 corner = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
    v_uv = corner;
    gl_Position = vec4(corner * 2.0 - 1.0, 0.0, 1.0);
}
"#;

const SHADOW_BLUR_FRAGMENT: &str = r#"
in vec2 v_uv;
uniform sampler2D t_source;
uniform vec2 u_step;
uniform float u_blur_contact;
out vec4 out_colour;
void main() {
    // Thirteen taps of a Gaussian three taps wide.
    vec2 centre = texture(t_source, v_uv).rg;
    vec2 sum = vec2(0.0);
    float total = 0.0;
    for (int i = -6; i <= 6; i++) {
        float w = exp(-float(i * i) / 18.0);
        sum += texture(t_source, v_uv + u_step * float(i)).rg * w;
        total += w;
    }
    sum /= total;
    out_colour = vec4(sum.r, mix(centre.g, sum.g, u_blur_contact), 0.0, 0.0);
}
"#;

const SHADOW_GROUND_VERTEX: &str = r#"
uniform mat4 u_view_projection;
uniform vec3 u_footprint;
uniform float u_plane;
out vec2 v_uv;
void main() {
    vec2 corners[6] = vec2[](vec2(-1.0, -1.0), vec2(1.0, -1.0), vec2(1.0, 1.0), vec2(-1.0, -1.0), vec2(1.0, 1.0), vec2(-1.0, 1.0));
    vec2 c = corners[gl_VertexID];
    v_uv = c * 0.5 + 0.5;
    vec3 world = vec3(u_footprint.x + c.x * u_footprint.z, u_plane, u_footprint.y + c.y * u_footprint.z);
    gl_Position = u_view_projection * vec4(world, 1.0);
}
"#;

const SHADOW_GROUND_FRAGMENT: &str = r#"
in vec2 v_uv;
uniform sampler2D t_shadow;
uniform vec2 u_strength;
out vec4 out_colour;
void main() {
    vec2 near = clamp(texture(t_shadow, v_uv).rg, 0.0, 1.0);
    // Each takes its share of the light that is left.
    float shade = 1.0 - (1.0 - near.r * u_strength.x) * (1.0 - near.g * u_strength.y);
    // To nothing at the map's edges, so its border never shows.
    vec2 edge = min(v_uv, 1.0 - v_uv);
    float fade = smoothstep(0.0, 0.08, min(edge.x, edge.y));
    // A tail this soft steps by less than a display level at a time, and
    // the steps show as contours: a dither of about a level breaks them up,
    // as the render's own noise does.
    float dither = (fract(sin(dot(gl_FragCoord.xy, vec2(12.9898, 78.233))) * 43758.5453) - 0.5) * (2.5 / 255.0) * step(0.002, shade);
    out_colour = vec4(0.0, 0.0, 0.0, clamp(shade * fade + dither, 0.0, 1.0));
}
"#;

unsafe fn compile(gl: &glow::Context, vertex: &str, fragment: &str) -> Result<glow::Program, String> {
    let program = gl.create_program()?;
    let mut shaders = Vec::new();
    for (kind, source) in [(glow::VERTEX_SHADER, vertex), (glow::FRAGMENT_SHADER, fragment)] {
        let shader = gl.create_shader(kind)?;
        gl.shader_source(shader, &format!("#version 330 core\n{source}"));
        gl.compile_shader(shader);
        if !gl.get_shader_compile_status(shader) {
            return Err(format!("a Solid shader did not compile: {}", gl.get_shader_info_log(shader)));
        }
        gl.attach_shader(program, shader);
        shaders.push(shader);
    }
    gl.link_program(program);
    if !gl.get_program_link_status(program) {
        return Err(format!("the Solid shaders did not link: {}", gl.get_program_info_log(program)));
    }
    for shader in shaders {
        gl.detach_shader(program, shader);
        gl.delete_shader(shader);
    }
    Ok(program)
}

fn column_major(m: &Mat4) -> [f32; 16] {
    let mut out = [0.0; 16];
    for column in 0..4 {
        for row in 0..4 {
            out[column * 4 + row] = m.m[row][column];
        }
    }
    out
}

fn mat3_column_major(columns: [Vec3; 3]) -> [f32; 9] {
    [
        columns[0].x, columns[0].y, columns[0].z,
        columns[1].x, columns[1].y, columns[1].z,
        columns[2].x, columns[2].y, columns[2].z,
    ]
}

/// A colour-space change as a matrix, read off the function that does it.
fn matrix_of(convert: impl Fn(Vec3) -> Vec3) -> [f32; 9] {
    mat3_column_major([convert(Vec3::X), convert(Vec3::Y), convert(Vec3::Z)])
}

fn rgb(s: Spectrum) -> [f32; 3] {
    let v = s.to_rendering_rgb();
    [v.x, v.y, v.z]
}

/// The projection matrix, reproducing `Camera::pick_ray`'s frustum.
fn projection(camera: &Camera, aspect: f32, near: f32, far: f32) -> Option<(Mat4, bool)> {
    let (fov, shift, ortho) = match camera.projection {
        Projection::Perspective { .. } => (camera.vertical_fov(aspect), (0.0, 0.0), None),
        Projection::Shift { shift_x, shift_y, .. } => (camera.vertical_fov(aspect), (shift_x, shift_y), None),
        Projection::Orthographic { scale } => (0.0, (0.0, 0.0), Some(scale)),
        Projection::Equirectangular => return None,
    };
    let rows = |r: [[f32; 4]; 4]| Mat4 { m: r };
    Some(match ortho {
        Some(scale) => {
            let (h, w) = (scale * 0.5, scale * 0.5 * aspect);
            (
                rows([
                    [1.0 / w, 0.0, 0.0, 0.0],
                    [0.0, 1.0 / h, 0.0, 0.0],
                    [0.0, 0.0, -2.0 / (far - near), -(far + near) / (far - near)],
                    [0.0, 0.0, 0.0, 1.0],
                ]),
                true,
            )
        }
        None => {
            let f = 1.0 / (fov * 0.5).tan();
            // A shift slides the frustum across the film: fractions of the
            // sensor, and the sensor spans 2 in normalized device units.
            (
                rows([
                    [f / aspect, 0.0, 2.0 * shift.0, 0.0],
                    [0.0, f, 2.0 * shift.1, 0.0],
                    [0.0, 0.0, (far + near) / (near - far), 2.0 * far * near / (near - far)],
                    [0.0, 0.0, -1.0, 0.0],
                ]),
                false,
            )
        }
    })
}

fn wrap_mode(wrap: Wrap) -> i32 {
    (match wrap {
        Wrap::Repeat => glow::REPEAT,
        Wrap::Clamp => glow::CLAMP_TO_EDGE,
        Wrap::Mirror => glow::MIRRORED_REPEAT,
    }) as i32
}

impl Gpu {
    /// A uniform's location, asked of the driver once per program and name.
    /// Asked per part per frame - about twenty for each part, and glow
    /// allocates each name to ask - it cost tens of milliseconds a frame on
    /// an assembly of thousands of parts. Programs are made once and never
    /// deleted while the view lives, so a location found stays right.
    unsafe fn uniform(&self, gl: &glow::Context, program: glow::Program, name: &'static str) -> Option<glow::UniformLocation> {
        self.uniforms.borrow_mut().entry((program, name)).or_insert_with(|| gl.get_uniform_location(program, name)).clone()
    }

    /// Whether the graphics card drew with one of the surface shader's
    /// programs in `pass`, which it has just been drawn in. The system is
    /// asked once for each, and where it does not say, it did. The plain
    /// shader falling back to the processor goes in the log, once.
    fn on_card(&self, program: glow::Program, pass: Pass) -> bool {
        let mut known = self.on_card.borrow_mut();
        if let Some(on_card) = known.get(&(program, pass)) {
            return *on_card;
        }
        let on_card = card_draws().unwrap_or(true);
        let plain = self.programs.as_ref().is_some_and(|p| p.surface == program);
        if !on_card && plain && !known.iter().any(|((p, _), on_card)| *p == program && !on_card) {
            eprintln!("{ON_PROCESSOR}");
        }
        known.insert((program, pass), on_card);
        on_card
    }

    /// Whether a material's own program, just drawn with in `pass`, is to be
    /// left out from here on: macOS drew it on the processor, and the plain
    /// shader it would draw with instead is drawn by the card. Where that
    /// one falls back as well, leaving the pattern out would gain nothing.
    unsafe fn leave_out(&self, gl: &glow::Context, program: glow::Program, pass: Pass) -> Result<bool, String> {
        let Some(plain) = self.programs.as_ref().map(|p| p.surface) else { return Ok(false) };
        if self.on_card(program, pass) || program == plain {
            return Ok(false);
        }
        if !self.on_card.borrow().contains_key(&(plain, pass)) {
            card_draws_with(gl, plain)?;
        }
        let gained = self.on_card(plain, pass);
        gl.use_program(Some(program));
        if gained {
            eprintln!("a material's pattern was left out of the Solid view: macOS drew it on the processor, not the graphics card");
        }
        Ok(gained)
    }

    /// The frame asked for: drawn, or the last one's picture put up again
    /// where nothing it is drawn from has changed.
    ///
    /// The window is drawn again for anything that changes in it - the
    /// pointer over a panel, a letter typed, a clock five times a second -
    /// and the model with it, all of it: a shoe of 1,600 parts and seven
    /// million triangles took 30 to 40 ms each time, so that every panel was
    /// slow in Solid and Material Preview and quick in the Rendered view,
    /// which puts up a picture it has. A frame is kept the second time it is
    /// asked for, so that a view being turned, where no two are the same,
    /// pays nothing for it.
    unsafe fn show(&mut self, gl: &glow::Context, info: &egui::PaintCallbackInfo) -> Result<(), String> {
        let Some(frame) = self.frame.as_ref() else { return Ok(()) };
        let shown = Shown::of(frame, info);
        let again = self.shown.as_ref() == Some(&shown);
        if let Some(kept) = self.kept.as_ref().filter(|kept| again && kept.current) {
            put_up(gl, kept, shown.place);
            self.frame = None;
            return Ok(());
        }
        if let Some(kept) = &mut self.kept {
            kept.current = false;
        }
        let drawn = self.draw(gl, info);
        if drawn.is_ok() && again && !self.keep_failed {
            if let Err(error) = self.keep(gl, shown.place) {
                eprintln!("the Solid view is drawn again each time the window is: {error}");
                self.keep_failed = true;
            }
        }
        self.shown = Some(shown);
        drawn
    }

    /// Keep what is at `place` in the window, which has just been drawn.
    unsafe fn keep(&mut self, gl: &glow::Context, place: [i32; 4]) -> Result<(), String> {
        let [left, bottom, width, height] = place;
        if width < 1 || height < 1 {
            return Ok(());
        }
        // Errors from before are not this one's. Bounded: a lost context
        // answers with one for ever.
        for _ in 0..16 {
            if gl.get_error() == glow::NO_ERROR {
                break;
            }
        }
        if self.kept.is_none() {
            let program = compile(gl, BACKDROP_VERTEX, KEPT_FRAGMENT)?;
            let texture = gl.create_texture()?;
            self.kept = Some(Kept { texture, size: (0, 0), program, vertices: gl.create_vertex_array()?, current: false });
        }
        let kept = self.kept.as_mut().expect("made above");
        gl.active_texture(glow::TEXTURE0);
        gl.bind_texture(glow::TEXTURE_2D, Some(kept.texture));
        if kept.size != (width, height) {
            gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, width, height, 0, glow::RGBA, glow::UNSIGNED_BYTE, None);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAX_LEVEL, 0);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::NEAREST as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::NEAREST as i32);
            kept.size = (width, height);
        }
        // From the window itself, its samples resolved, as `read_back` has
        // it: no second set of multisampled buffers the size of the view.
        gl.copy_tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, left, bottom, width, height);
        gl.bind_texture(glow::TEXTURE_2D, None);
        match gl.get_error() {
            glow::NO_ERROR => {
                kept.current = true;
                Ok(())
            }
            error => Err(format!("its picture could not be kept (OpenGL error {error:#x})")),
        }
    }

    unsafe fn draw(&mut self, gl: &glow::Context, info: &egui::PaintCallbackInfo) -> Result<(), String> {
        let Some(frame) = self.frame.take() else { return Ok(()) };
        if self.programs.is_none() {
            let surface = compile(gl, SURFACE_VERTEX, SURFACE_FRAGMENT)?;
            let backdrop = compile(gl, BACKDROP_VERTEX, BACKDROP_FRAGMENT)?;
            let backdrop_vao = gl.create_vertex_array()?;
            let lines = compile(gl, LINES_VERTEX, LINES_FRAGMENT)?;
            let depth = compile(gl, DEPTH_VERTEX, DEPTH_FRAGMENT)?;
            let shadow_caster = compile(gl, SHADOW_CASTER_VERTEX, SHADOW_CASTER_FRAGMENT)?;
            let shadow_blur = compile(gl, SHADOW_BLUR_VERTEX, SHADOW_BLUR_FRAGMENT)?;
            let shadow_ground = compile(gl, SHADOW_GROUND_VERTEX, SHADOW_GROUND_FRAGMENT)?;
            self.programs = Some(Programs { surface, backdrop, backdrop_vao, lines, depth, shadow_caster, shadow_blur, shadow_ground });
        }
        let viewport = info.viewport_in_pixels();
        let (width, height) = (viewport.width_px.max(1), viewport.height_px.max(1));
        let aspect = width as f32 / height as f32;

        self.sync_scene(gl, &frame.scene)?;
        // The UV editor's checker's picture, sent when it is another, and
        // the UV set it reads where that is not the first.
        let checker_texture = match &frame.checker {
            Some(checker) => self.checker_texture(gl, checker)?,
            None => None,
        };
        self.sync_checker_mesh(gl, &frame)?;
        if frame.mode == GpuMode::MaterialPreview {
            self.sync_environment(gl, &frame.scene)?;
            if !self.shadow_failed {
                if let Err(error) = self.sync_shadow(gl, &frame.scene) {
                    eprintln!("Material Preview goes on without its ground shadow: {error}");
                    self.shadow_failed = true;
                    self.shadow = None;
                }
                // The shadow's passes drew elsewhere; the viewport is the
                // frame's again.
                gl.viewport(viewport.left_px, viewport.from_bottom_px, width, height);
            }
        }

        // The shader variants this frame's materials need, compiled the
        // first time they are seen.
        let mut material_programs = match self.material_programs.clone() {
            Some(programs) => programs,
            None => {
                let mut material_programs: Vec<Option<glow::Program>> = Vec::with_capacity(self.materials.len());
                for index in 0..self.materials.len() {
                    let Some(generated) = self.materials[index].procedural.clone() else {
                        material_programs.push(None);
                        continue;
                    };
                    let source = generated.source();
                    let key = {
                        use std::hash::{Hash, Hasher};
                        let mut hasher = std::collections::hash_map::DefaultHasher::new();
                        source.hash(&mut hasher);
                        hasher.finish()
                    };
                    let program = match self.variants.get(&key) {
                        Some(program) => *program,
                        None => {
                            let fragment = SURFACE_FRAGMENT.replace("//@MATERIAL@", &source);
                            let program = match compile(gl, SURFACE_VERTEX, &fragment) {
                                Ok(program) => Some(program),
                                Err(error) => {
                                    eprintln!("a material's pattern could not be drawn on the graphics card: {error}");
                                    None
                                }
                            };
                            self.variants.insert(key, program);
                            program
                        }
                    };
                    material_programs.push(program);
                }
                self.material_programs = Some(material_programs.clone());
                material_programs
            }
        };

        let ap1_to_srgb = matrix_of(|v| Spectrum::from_rendering_rgb(v).to_linear_srgb());
        let srgb_to_ap1 = matrix_of(|v| Spectrum::from_linear_srgb(v).to_rendering_rgb());
        let programs = self.programs.as_ref().expect("compiled above");
        let set3 = |program, name: &str, v: [f32; 3]| {
            gl.uniform_3_f32(gl.get_uniform_location(program, name).as_ref(), v[0], v[1], v[2]);
        };
        let mode_code = match frame.mode {
            GpuMode::Solid => 0,
            GpuMode::Wireframe => 1,
            GpuMode::MaterialPreview => 2,
        };

        // --- the camera --------------------------------------------------------
        let bounds = frame.scene.bounds();
        let camera = &frame.camera;
        let eye = camera.position();
        let extent = (bounds.max - bounds.min).length().max(1e-3);
        let distance = (eye - (bounds.min + bounds.max) * 0.5).length();
        let far = (distance + extent * 2.0).max(1e-2);
        // A near plane a small fraction of the far one: depth precision is
        // spent near the camera, and a product viewport has nothing closer
        // than this worth seeing.
        let near = (far * 1e-4).max(1e-4);
        let Some((projection, orthographic)) = projection(camera, aspect, near, far) else {
            return Err("the Solid GPU view does not draw 360° cameras".into());
        };
        let view = camera.camera_to_world.inverse().ok_or("the camera matrix is singular")?;
        let view_projection = projection * view;

        // --- backdrop ---------------------------------------------------------
        gl.disable(glow::DEPTH_TEST);
        gl.disable(glow::BLEND);
        gl.use_program(Some(programs.backdrop));
        let (top, bottom) = match frame.mode {
            // Blender's wireframe ground: dark, so the lines carry it.
            GpuMode::Wireframe => ([0.032, 0.032, 0.034], [0.012, 0.012, 0.013]),
            _ => (rgb(preview::BACKDROP_TOP), rgb(preview::BACKDROP_BOTTOM)),
        };
        set3(programs.backdrop, "u_backdrop_top", top);
        set3(programs.backdrop, "u_backdrop_bottom", bottom);
        gl.uniform_matrix_3_f32_slice(gl.get_uniform_location(programs.backdrop, "u_ap1_to_srgb").as_ref(), false, &ap1_to_srgb);
        gl.uniform_1_i32(gl.get_uniform_location(programs.backdrop, "u_mode").as_ref(), mode_code);
        if let (GpuMode::MaterialPreview, Some(environment)) = (frame.mode, &self.environment) {
            let inverse = view_projection.inverse().ok_or("the view is singular")?;
            gl.uniform_matrix_4_f32_slice(gl.get_uniform_location(programs.backdrop, "u_inverse_view_projection").as_ref(), false, &column_major(&inverse));
            gl.uniform_4_f32(gl.get_uniform_location(programs.backdrop, "u_viewport_px").as_ref(), viewport.left_px as f32, viewport.from_bottom_px as f32, width as f32, height as f32);
            gl.uniform_1_f32(gl.get_uniform_location(programs.backdrop, "u_environment_levels").as_ref(), environment.levels);
            gl.uniform_1_f32(gl.get_uniform_location(programs.backdrop, "u_exposure").as_ref(), frame.exposure);
            gl.uniform_1_i32(gl.get_uniform_location(programs.backdrop, "t_background").as_ref(), 6);
            gl.uniform_1_i32(gl.get_uniform_location(programs.backdrop, "u_background_on_film").as_ref(), environment.background_on_film as i32);
            gl.active_texture(glow::TEXTURE6);
            gl.bind_texture(glow::TEXTURE_2D, Some(environment.background));
            gl.active_texture(glow::TEXTURE0);
        }
        gl.bind_vertex_array(Some(programs.backdrop_vao));
        gl.draw_arrays(glow::TRIANGLES, 0, 3);

        // --- the ground shadow -------------------------------------------------
        if let (GpuMode::MaterialPreview, Some(shadow)) = (frame.mode, &self.shadow) {
            let f = shadow.footprint;
            // From under the ground there is nothing to lay it on.
            if eye.y > f.plane {
                let program = programs.shadow_ground;
                gl.use_program(Some(program));
                gl.uniform_matrix_4_f32_slice(gl.get_uniform_location(program, "u_view_projection").as_ref(), false, &column_major(&view_projection));
                gl.uniform_3_f32(gl.get_uniform_location(program, "u_footprint").as_ref(), f.centre.0, f.centre.1, f.half);
                gl.uniform_1_f32(gl.get_uniform_location(program, "u_plane").as_ref(), f.plane);
                gl.uniform_2_f32(gl.get_uniform_location(program, "u_strength").as_ref(), f.strength, f.contact_strength);
                gl.uniform_1_i32(gl.get_uniform_location(program, "t_shadow").as_ref(), 7);
                gl.active_texture(glow::TEXTURE7);
                gl.bind_texture(glow::TEXTURE_2D, Some(shadow.textures[0]));
                gl.active_texture(glow::TEXTURE0);
                gl.enable(glow::BLEND);
                gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);
                gl.draw_arrays(glow::TRIANGLES, 0, 6);
                gl.disable(glow::BLEND);
            }
        }

        // --- the model --------------------------------------------------------
        gl.enable(glow::DEPTH_TEST);
        gl.depth_func(glow::LESS);
        gl.depth_mask(true);
        gl.clear_depth_f32(1.0);
        gl.clear(glow::DEPTH_BUFFER_BIT);

        let scene = frame.scene.clone();
        // Everything the surface shader needs for the frame, set on one of
        // its programs: the plain one, or a material's variant.
        let configure = |program: glow::Program| {
            gl.use_program(Some(program));
            let location = |name: &str| gl.get_uniform_location(program, name);
            let rig = preview::Rig::for_view(camera.forward(), Vec3::Y);
            gl.uniform_matrix_4_f32_slice(location("u_view_projection").as_ref(), false, &column_major(&view_projection));
            gl.uniform_2_f32(location("u_viewport").as_ref(), width as f32, height as f32);
            gl.uniform_4_f32(location("u_viewport_px").as_ref(), viewport.left_px as f32, viewport.from_bottom_px as f32, width as f32, height as f32);
            gl.uniform_3_f32(location("u_eye").as_ref(), eye.x, eye.y, eye.z);
            let forward = camera.forward();
            gl.uniform_3_f32(location("u_forward").as_ref(), forward.x, forward.y, forward.z);
            gl.uniform_1_i32(location("u_orthographic").as_ref(), orthographic as i32);
            for (name, v) in [("u_key", rig.key), ("u_fill", rig.fill), ("u_rim", rig.rim)] {
                gl.uniform_3_f32(location(name).as_ref(), v.x, v.y, v.z);
            }
            set3(program, "u_sky", rgb(preview::SKY));
            set3(program, "u_ground", rgb(preview::GROUND_BOUNCE));
            set3(program, "u_backdrop_top", rgb(preview::BACKDROP_TOP));
            set3(program, "u_backdrop_bottom", rgb(preview::BACKDROP_BOTTOM));
            gl.uniform_matrix_3_f32_slice(location("u_ap1_to_srgb").as_ref(), false, &ap1_to_srgb);
            gl.uniform_matrix_3_f32_slice(location("u_srgb_to_ap1").as_ref(), false, &srgb_to_ap1);
            set_samplers(gl, program);
            // The ring colour: the interface's accent, as display code.
            let accent = crate::theme::p().accent;
            gl.uniform_3_f32(location("u_outline_colour").as_ref(), accent.r() as f32 / 255.0, accent.g() as f32 / 255.0, accent.b() as f32 / 255.0);
            gl.uniform_1_i32(location("u_mode").as_ref(), mode_code);
            gl.uniform_1_f32(location("u_exposure").as_ref(), frame.exposure);
            if let (GpuMode::MaterialPreview, Some(environment)) = (frame.mode, &self.environment) {
                gl.uniform_1_f32(location("u_environment_levels").as_ref(), environment.levels);
                gl.uniform_3_f32_slice(location("u_irradiance").as_ref(), &environment.irradiance);
                gl.active_texture(glow::TEXTURE5);
                gl.bind_texture(glow::TEXTURE_2D, Some(environment.texture));
                gl.active_texture(glow::TEXTURE0);
                gl.uniform_1_i32(location("u_light_count").as_ref(), self.lights.count() as i32);
                if self.lights.count() > 0 {
                    gl.uniform_4_f32_slice(location("u_light").as_ref(), &self.lights.lights);
                }
                if !self.lights.webs.is_empty() {
                    gl.uniform_4_f32_slice(location("u_light_web").as_ref(), &self.lights.webs);
                }
            }
            self.set_cutters(gl, program, &scene);
            gl.uniform_1_i32(gl.get_uniform_location(program, "u_outline_pass").as_ref(), 0);
            gl.uniform_1_f32(gl.get_uniform_location(program, "u_outline").as_ref(), 0.0);
            gl.uniform_1_i32(gl.get_uniform_location(program, "u_checker").as_ref(), 0);
            gl.uniform_1_i32(gl.get_uniform_location(program, "u_checker_uv").as_ref(), 0);
        };
        let program = programs.surface;
        configure(program);
        let location = |name: &str| gl.get_uniform_location(program, name);

        let selected: std::collections::HashSet<u32> = frame.selected.iter().copied().collect();
        // (A part made a shadow catcher is drawn as the part it is: it has to
        // be seen to be worked on.)
        let drawable = |i: &&tequila_render_core::scene::Instance| i.visible_to_camera && i.shadow_catcher.is_none_or(|c| c.part);
        // The UV editor's checker, on the unit the backdrop's picture was
        // on, which is drawn by now.
        let checked: std::collections::HashSet<u32> = frame.checker.as_ref().map(|c| c.instances.iter().copied().collect()).unwrap_or_default();
        let checked = if checker_texture.is_some() { checked } else { Default::default() };
        if let Some(texture) = checker_texture.filter(|_| !checked.is_empty()) {
            gl.active_texture(glow::TEXTURE6);
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            gl.active_texture(glow::TEXTURE0);
        }
        // A checked part drawn with its checker: through the set sent beside
        // its mesh, or its first.
        let draw_checked = |program: glow::Program, instance: &tequila_render_core::scene::Instance| {
            gl.uniform_1_i32(self.uniform(gl, program, "u_checker").as_ref(), 1);
            match self.checker_gpu_mesh(instance, &scene) {
                Some(mesh) => {
                    gl.uniform_1_i32(self.uniform(gl, program, "u_checker_uv").as_ref(), 1);
                    self.draw_mesh(gl, program, instance, mesh);
                    gl.uniform_1_i32(self.uniform(gl, program, "u_checker_uv").as_ref(), 0);
                }
                None => self.draw_instance(gl, program, instance, &scene),
            }
            gl.uniform_1_i32(self.uniform(gl, program, "u_checker").as_ref(), 0);
        };

        if frame.mode == GpuMode::Wireframe {
            // A checked part drawn whole, shaded as Solid shades it, so its
            // checker shows under the lines.
            if !checked.is_empty() {
                gl.uniform_1_i32(location("u_mode").as_ref(), 0);
                for instance in scene.instances.iter().filter(drawable).filter(|i| checked.contains(&i.id.0)) {
                    self.set_material(gl, program, instance.material.index(), GpuMode::Solid);
                    draw_checked(program, instance);
                }
                gl.uniform_1_i32(location("u_mode").as_ref(), mode_code);
            }
            // The faces into the depth buffer only, so the edges in front of
            // them can be told from the edges behind.
            gl.color_mask(false, false, false, false);
            for instance in scene.instances.iter().filter(drawable) {
                self.draw_instance(gl, program, instance, &scene);
            }
            self.on_card(program, Pass::Depth);
            gl.color_mask(true, true, true, true);
            let lines = programs.lines;
            gl.use_program(Some(lines));
            gl.uniform_matrix_4_f32_slice(gl.get_uniform_location(lines, "u_view_projection").as_ref(), false, &column_major(&view_projection));
            gl.enable(glow::BLEND);
            gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);
            gl.depth_mask(false);
            // Hidden edges first and faint, then the visible ones over them.
            for (depth, strength) in [(glow::GREATER, 0.16), (glow::LEQUAL, 0.92)] {
                gl.depth_func(depth);
                for instance in scene.instances.iter().filter(drawable) {
                    let colour = if selected.contains(&instance.id.0) {
                        let a = crate::theme::p().accent;
                        [a.r() as f32 / 255.0, a.g() as f32 / 255.0, a.b() as f32 / 255.0]
                    } else {
                        [0.78, 0.78, 0.8]
                    };
                    gl.uniform_4_f32(self.uniform(gl, lines, "u_colour").as_ref(), colour[0], colour[1], colour[2], strength);
                    self.draw_edges(gl, lines, instance, &scene);
                }
            }
            gl.depth_func(glow::LESS);
            gl.depth_mask(true);
            gl.disable(glow::BLEND);
            return Ok(());
        }

        // The outline: selected parts pushed out and drawn back faces only,
        // before the parts themselves cover all but the ring.
        if !selected.is_empty() {
            gl.enable(glow::CULL_FACE);
            gl.cull_face(glow::FRONT);
            gl.uniform_1_i32(location("u_outline_pass").as_ref(), 1);
            gl.uniform_1_f32(location("u_outline").as_ref(), 2.0 * frame.pixels_per_point);
            for instance in scene.instances.iter().filter(drawable).filter(|i| selected.contains(&i.id.0)) {
                self.draw_instance(gl, program, instance, &scene);
            }
            self.on_card(program, Pass::Parts);
            gl.disable(glow::CULL_FACE);
        }
        gl.uniform_1_i32(location("u_outline_pass").as_ref(), 0);
        gl.uniform_1_f32(location("u_outline").as_ref(), 0.0);
        // Light passes through it: drawn last, over what is behind it.
        let see_through = |instance: &tequila_render_core::scene::Instance| {
            !checked.contains(&instance.id.0) && self.materials.get(instance.material.index()).is_some_and(|m| m.transmission > 0.01 && m.metalness < 0.5)
        };
        if frame.mode == GpuMode::MaterialPreview && scene.cutters().is_empty() {
            // (What a cutter opens shows what is behind it.)
            let largest = self.largest.iter().map(|&part| &scene.instances[part]);
            self.draw_depth(gl, programs.depth, &view_projection, &scene, largest.filter(drawable).filter(|i| !see_through(i)));
            gl.use_program(Some(program));
        }
        let mut current = program;
        let mut configured = vec![program];
        // The programs macOS would draw on the processor (`leave_out`),
        // found by asking after the first draw with each, in each pass.
        let mut left_out: Vec<glow::Program> = Vec::new();
        let mut asked: Vec<glow::Program> = Vec::new();
        // The program and material last sent: parts that share one mostly
        // come together, and sending it again for each was a fifth of what
        // issuing the 1,621 parts of a shoe cost, for 22 changes of it.
        let mut sent: Option<(glow::Program, usize)> = None;
        // And which lights light the part, which is the same for most.
        let lit_by = std::cell::Cell::new(None);
        let light_part = |program: glow::Program, instance: &tequila_render_core::scene::Instance| {
            if frame.mode != GpuMode::MaterialPreview || self.lights.count() == 0 {
                return;
            }
            let mask = self.lights.masks.get(instance.id.index()).copied().unwrap_or(0);
            if lit_by.get() != Some((program, mask)) {
                gl.uniform_1_i32(self.uniform(gl, program, "u_light_mask").as_ref(), mask as i32);
                lit_by.set(Some((program, mask)));
            }
        };
        // Parts light passes through are drawn after everything else, over
        // what is behind them: a clear housing showed only the environment
        // where the parts inside it are. A checked part is not see-through.
        let mut through: Vec<(f32, &tequila_render_core::scene::Instance)> = Vec::new();
        for instance in scene.instances.iter().filter(drawable) {
            if see_through(instance) {
                through.push(((instance.transform.point(Vec3::ZERO) - eye).length(), instance));
                continue;
            }
            let index = instance.material.index();
            let wanted = material_programs.get(index).copied().flatten().unwrap_or(program);
            if wanted != current {
                if configured.contains(&wanted) {
                    gl.use_program(Some(wanted));
                } else {
                    configure(wanted);
                    configured.push(wanted);
                }
                current = wanted;
            }
            if sent != Some((current, index)) {
                self.set_material(gl, current, index, frame.mode);
                sent = Some((current, index));
            }
            light_part(current, instance);
            self.set_volume(gl, current, instance, &scene);
            if current != program {
                self.set_object(gl, current, instance, &scene);
            }
            if checked.contains(&instance.id.0) {
                draw_checked(current, instance);
            } else {
                self.draw_instance(gl, current, instance, &scene);
            }
            if !asked.contains(&current) {
                asked.push(current);
                // Asking may draw with another program.
                sent = None;
                if self.leave_out(gl, current, Pass::Parts)? {
                    material_programs.iter_mut().filter(|p| **p == Some(current)).for_each(|p| *p = None);
                    left_out.push(current);
                }
            }
        }
        if !through.is_empty() {
            // Farthest first, each blended over what is drawn by then.
            through.sort_by(|a, b| b.0.total_cmp(&a.0));
            blend_see_through(gl);
            gl.depth_mask(false);
            asked.clear();
            for (_, instance) in through {
                let index = instance.material.index();
                let wanted = material_programs.get(index).copied().flatten().unwrap_or(program);
                if wanted != current {
                    if configured.contains(&wanted) {
                        gl.use_program(Some(wanted));
                    } else {
                        configure(wanted);
                        configured.push(wanted);
                    }
                    current = wanted;
                }
                gl.uniform_1_i32(gl.get_uniform_location(current, "u_see_through").as_ref(), 1);
                self.set_material(gl, current, index, frame.mode);
                light_part(current, instance);
                self.set_volume(gl, current, instance, &scene);
                if current != program {
                    self.set_object(gl, current, instance, &scene);
                }
                self.draw_instance(gl, current, instance, &scene);
                if !asked.contains(&current) {
                    asked.push(current);
                    if self.leave_out(gl, current, Pass::SeeThrough)? {
                        material_programs.iter_mut().filter(|p| **p == Some(current)).for_each(|p| *p = None);
                        left_out.push(current);
                    }
                }
            }
            gl.depth_mask(true);
            gl.disable(glow::BLEND);
        }
        for program in configured {
            gl.use_program(Some(program));
            gl.uniform_1_i32(gl.get_uniform_location(program, "u_volume").as_ref(), 0);
            gl.uniform_1_i32(gl.get_uniform_location(program, "u_see_through").as_ref(), 0);
        }
        // The frame again, with the plain shader where a program is left
        // out: what the processor drew does not hide what is behind it.
        if !left_out.is_empty() {
            for program in self.variants.values_mut().filter(|p| p.is_some_and(|p| left_out.contains(&p))) {
                *program = None;
            }
            self.material_programs = Some(material_programs);
            self.frame = Some(frame);
            return self.draw(gl, info);
        }

        // Model edges over the shading, where they are in front of it: the
        // faces are in the depth buffer, so a hidden edge stays hidden.
        if frame.model_edges {
            let lines = programs.lines;
            gl.use_program(Some(lines));
            gl.uniform_matrix_4_f32_slice(gl.get_uniform_location(lines, "u_view_projection").as_ref(), false, &column_major(&view_projection));
            let ink = if frame.mode == GpuMode::MaterialPreview { [0.06, 0.06, 0.07, 0.7] } else { [0.1, 0.1, 0.12, 0.85] };
            gl.uniform_4_f32(gl.get_uniform_location(lines, "u_colour").as_ref(), ink[0], ink[1], ink[2], ink[3]);
            gl.enable(glow::BLEND);
            gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);
            gl.depth_mask(false);
            gl.depth_func(glow::LEQUAL);
            for instance in scene.instances.iter().filter(drawable) {
                let mesh = &scene.meshes[instance.mesh.index()];
                let Some(gpu) = self.meshes.get(&(Arc::as_ptr(mesh) as usize)) else { continue };
                if gpu.model_count == 0 {
                    continue;
                }
                gl.uniform_matrix_4_f32_slice(gl.get_uniform_location(lines, "u_model").as_ref(), false, &column_major(&instance.transform.matrix));
                gl.bind_vertex_array(Some(gpu.model_vao));
                gl.draw_arrays(glow::LINES, 0, gpu.model_count);
            }
            gl.bind_vertex_array(None);
            gl.depth_func(glow::LESS);
            gl.depth_mask(true);
            gl.disable(glow::BLEND);
        }
        Ok(())
    }

    /// The checker's picture on the graphics card, sent again when it is
    /// another; none where the card would not take it.
    unsafe fn checker_texture(&mut self, gl: &glow::Context, checker: &CheckerFrame) -> Result<Option<glow::Texture>, String> {
        if let Some((key, texture)) = self.checker {
            if key == checker.key {
                return Ok(Some(texture));
            }
            gl.delete_texture(texture);
            self.checker = None;
        }
        let (side, bytes) = (&checker.image.0, &checker.image.1);
        if *side == 0 || bytes.len() != side * side * 4 {
            return Ok(None);
        }
        let handle = gl.create_texture()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(handle));
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
        gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::SRGB8_ALPHA8 as i32, *side as i32, *side as i32, 0, glow::RGBA, glow::UNSIGNED_BYTE, Some(bytes));
        gl.generate_mipmap(glow::TEXTURE_2D);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR_MIPMAP_LINEAR as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::REPEAT as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::REPEAT as i32);
        gl.bind_texture(glow::TEXTURE_2D, None);
        self.checker = Some((checker.key, handle));
        Ok(Some(handle))
    }

    /// What a material's patterns read of the part: its scale, its random
    /// number, where it is and its mesh's bounding box, as the renderer's
    /// shading point has them (`SceneSnapshot::shading_point`).
    unsafe fn set_object(&self, gl: &glow::Context, program: glow::Program, instance: &tequila_render_core::scene::Instance, scene: &SceneSnapshot) {
        let location = |name: &'static str| self.uniform(gl, program, name);
        gl.uniform_1_f32(location("u_object_scale").as_ref(), 1.0 / instance.transform.inv_length_scale());
        gl.uniform_1_f32(location("u_object_random").as_ref(), SceneSnapshot::object_random(instance.id.index()));
        // What the part says of itself to its material (`PartValues`).
        gl.uniform_3_f32(location("u_object_color").as_ref(), instance.colour.r, instance.colour.g, instance.colour.b);
        gl.uniform_1_f32(location("u_object_number").as_ref(), instance.number);
        let at = instance.transform.point(Vec3::ZERO);
        gl.uniform_3_f32(location("u_object_location").as_ref(), at.x, at.y, at.z);
        let bounds = scene.meshes[instance.mesh.index()].bounds();
        let centre = (bounds.min + bounds.max) * 0.5;
        let half = (bounds.max - bounds.min) * 0.5;
        let size = |h: f32| if h == 0.0 { 1.0 } else { h.max(1e-5) };
        gl.uniform_3_f32(location("u_generated_centre").as_ref(), centre.x, centre.y, centre.z);
        gl.uniform_3_f32(location("u_generated_half").as_ref(), size(half.x), size(half.y), size(half.z));
        let placement = self.materials.get(instance.material.index()).and_then(|m| m.placement).unwrap_or_default();
        gl.uniform_matrix_3_f32_slice(location("u_place_rows").as_ref(), false, &place_columns(&placement));
        gl.uniform_3_f32(location("u_place_offset").as_ref(), placement.offset.x, placement.offset.y, placement.offset.z);
    }

    /// A Volume Map's grid for this part, fitted to its bounding box, or
    /// none.
    unsafe fn set_volume(&self, gl: &glow::Context, program: glow::Program, instance: &tequila_render_core::scene::Instance, scene: &SceneSnapshot) {
        let location = |name: &'static str| self.uniform(gl, program, name);
        let material = self.materials.get(instance.material.index());
        let gpu = material
            .and_then(|m| m.volume.as_ref())
            .and_then(|grid| self.volumes.get(&(Arc::as_ptr(grid) as usize)));
        let mesh = self.meshes.get(&(Arc::as_ptr(&scene.meshes[instance.mesh.index()]) as usize));
        let (Some(material), Some(gpu), Some(mesh)) = (material, gpu, mesh) else {
            gl.uniform_1_i32(location("u_volume").as_ref(), 0);
            return;
        };
        let (low, high) = mesh.bounds;
        let size = high - low;
        gl.uniform_1_i32(location("u_volume").as_ref(), 1);
        gl.active_texture(glow::TEXTURE4);
        gl.bind_texture(glow::TEXTURE_3D, Some(gpu.texture));
        gl.active_texture(glow::TEXTURE0);
        gl.uniform_matrix_4_f32_slice(location("u_model_inverse").as_ref(), false, &column_major(&instance.transform.inverse));
        gl.uniform_3_f32(location("u_object_low").as_ref(), low.x, low.y, low.z);
        gl.uniform_3_f32(location("u_object_size").as_ref(), size.x.max(1e-9), size.y.max(1e-9), size.z.max(1e-9));
        gl.uniform_1_f32(location("u_volume_extinction").as_ref(), material.volume_extinction);
        let albedo = rgb(material.volume_albedo);
        gl.uniform_3_f32(location("u_volume_albedo").as_ref(), albedo[0], albedo[1], albedo[2]);
    }

    /// The analytic cutters, for the fragment shader to clip against.
    unsafe fn set_cutters(&self, gl: &glow::Context, program: glow::Program, scene: &SceneSnapshot) {
        use tequila_render_core::cutaway::CutterShape;
        const MAX: usize = 8;
        let mut inverses = Vec::with_capacity(MAX * 16);
        let mut shapes = Vec::with_capacity(MAX);
        let mut caps = Vec::with_capacity(MAX * 4);
        for cutter in scene.cutters() {
            let shape = match cutter.shape {
                CutterShape::Plane => 0,
                CutterShape::Box => 1,
                CutterShape::Sphere => 2,
                CutterShape::Cylinder => 3,
                CutterShape::Mesh(_) => continue,
            };
            if shapes.len() == MAX {
                break;
            }
            inverses.extend_from_slice(&column_major(&cutter.transform.inverse));
            shapes.push(shape);
            match cutter.cap {
                Some(material) => {
                    let base = scene.material(material).base_color;
                    caps.extend_from_slice(&[base.r, base.g, base.b, 1.0]);
                }
                None => caps.extend_from_slice(&[0.0, 0.0, 0.0, 0.0]),
            }
        }
        let location = |name: &str| gl.get_uniform_location(program, name);
        gl.uniform_1_i32(location("u_cutter_count").as_ref(), shapes.len() as i32);
        if !shapes.is_empty() {
            gl.uniform_matrix_4_f32_slice(location("u_cutter_inverse").as_ref(), false, &inverses);
            gl.uniform_1_i32_slice(location("u_cutter_shape").as_ref(), &shapes);
            gl.uniform_4_f32_slice(location("u_cutter_cap").as_ref(), &caps);
        }
    }

    unsafe fn draw_instance(&self, gl: &glow::Context, program: glow::Program, instance: &tequila_render_core::scene::Instance, scene: &SceneSnapshot) {
        let mesh = &scene.meshes[instance.mesh.index()];
        let Some(gpu) = self.meshes.get(&(Arc::as_ptr(mesh) as usize)) else { return };
        self.draw_mesh(gl, program, instance, gpu);
    }

    /// The checked part's mesh with the checker's UV set beside its own,
    /// where one was sent for this instance's mesh.
    fn checker_gpu_mesh(&self, instance: &tequila_render_core::scene::Instance, scene: &SceneSnapshot) -> Option<&GpuMesh> {
        let ((mesh, _), gpu) = self.checker_mesh.as_ref()?;
        (*mesh == Arc::as_ptr(&scene.meshes[instance.mesh.index()]) as usize).then_some(gpu)
    }

    /// Send the checked part's mesh again with the checker's UV set beside
    /// its own, when that is another set or another mesh; let it go when
    /// the checker reads the first set, or is off.
    unsafe fn sync_checker_mesh(&mut self, gl: &glow::Context, frame: &Frame) -> Result<(), String> {
        let wanted = frame.checker.as_ref().and_then(|checker| {
            let (key, uvs) = checker.uvs.as_ref()?;
            let instance = frame.scene.instances.iter().find(|i| checker.instances.contains(&i.id.0))?;
            let mesh = &frame.scene.meshes[instance.mesh.index()];
            (uvs.len() == mesh.positions.len()).then(|| ((Arc::as_ptr(mesh) as usize, *key), mesh.clone(), uvs.clone()))
        });
        if self.checker_mesh.as_ref().map(|(k, _)| *k) == wanted.as_ref().map(|(k, _, _)| *k) {
            return Ok(());
        }
        if let Some((_, old)) = self.checker_mesh.take() {
            delete_mesh(gl, old);
        }
        if let Some((key, mesh, uvs)) = wanted {
            let gpu = upload_mesh(gl, &mesh, &mesh_data(&mesh))?;
            gl.bind_vertex_array(Some(gpu.vao));
            let buffer = gl.create_buffer()?;
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(buffer));
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes_of(&checker_uv_data(&mesh, &uvs)), glow::STATIC_DRAW);
            gl.enable_vertex_attrib_array(4);
            gl.vertex_attrib_pointer_f32(4, 2, glow::FLOAT, false, 8, 0);
            gl.bind_vertex_array(None);
            let mut gpu = gpu;
            gpu.buffers.push(buffer);
            self.checker_mesh = Some((key, gpu));
        }
        Ok(())
    }

    /// `parts` into the depth buffer alone, before any is shaded: a pixel is
    /// then not shaded for what they hide, whatever the order the parts come
    /// in. With the lights to work out, a model of many parts took twice as
    /// long without.
    unsafe fn draw_depth<'a>(
        &self,
        gl: &glow::Context,
        program: glow::Program,
        view_projection: &Mat4,
        scene: &SceneSnapshot,
        parts: impl Iterator<Item = &'a tequila_render_core::scene::Instance>,
    ) {
        gl.use_program(Some(program));
        gl.uniform_matrix_4_f32_slice(self.uniform(gl, program, "u_view_projection").as_ref(), false, &column_major(view_projection));
        gl.color_mask(false, false, false, false);
        let model = self.uniform(gl, program, "u_model");
        for part in parts {
            let Some(mesh) = self.meshes.get(&(Arc::as_ptr(&scene.meshes[part.mesh.index()]) as usize)) else { continue };
            gl.uniform_matrix_4_f32_slice(model.as_ref(), false, &column_major(&part.transform.matrix));
            gl.bind_vertex_array(Some(mesh.vao));
            if mesh.indexed {
                gl.draw_elements(glow::TRIANGLES, mesh.count, glow::UNSIGNED_INT, 0);
            } else {
                gl.draw_arrays(glow::TRIANGLES, 0, mesh.count);
            }
        }
        gl.bind_vertex_array(None);
        gl.color_mask(true, true, true, true);
    }

    unsafe fn draw_mesh(&self, gl: &glow::Context, program: glow::Program, instance: &tequila_render_core::scene::Instance, gpu: &GpuMesh) {
        let model = instance.transform.matrix;
        let inverse = instance.transform.inverse;
        // The normal matrix is the inverse transpose; `inverse` is already
        // row-major, so reading it column-major transposes it.
        let normal = [
            inverse.m[0][0], inverse.m[0][1], inverse.m[0][2],
            inverse.m[1][0], inverse.m[1][1], inverse.m[1][2],
            inverse.m[2][0], inverse.m[2][1], inverse.m[2][2],
        ];
        gl.uniform_matrix_4_f32_slice(self.uniform(gl, program, "u_model").as_ref(), false, &column_major(&model));
        gl.uniform_matrix_3_f32_slice(self.uniform(gl, program, "u_normal_matrix").as_ref(), false, &normal);
        gl.bind_vertex_array(Some(gpu.vao));
        if gpu.indexed {
            gl.draw_elements(glow::TRIANGLES, gpu.count, glow::UNSIGNED_INT, 0);
        } else {
            gl.draw_arrays(glow::TRIANGLES, 0, gpu.count);
        }
    }

    unsafe fn draw_edges(&self, gl: &glow::Context, program: glow::Program, instance: &tequila_render_core::scene::Instance, scene: &SceneSnapshot) {
        let mesh = &scene.meshes[instance.mesh.index()];
        let Some(gpu) = self.meshes.get(&(Arc::as_ptr(mesh) as usize)) else { return };
        gl.uniform_matrix_4_f32_slice(self.uniform(gl, program, "u_model").as_ref(), false, &column_major(&instance.transform.matrix));
        gl.bind_vertex_array(Some(gpu.edge_vao));
        gl.draw_elements(glow::LINES, gpu.edge_count, glow::UNSIGNED_INT, 0);
    }

    /// The ground shadow for this scene: drawn from above and blurred when
    /// the geometry or the environment changes, kept while only the camera
    /// moves or a material is edited.
    unsafe fn sync_shadow(&mut self, gl: &glow::Context, scene: &Arc<SceneSnapshot>) -> Result<(), String> {
        let source = shadow_source(scene);
        if self.shadow.as_ref().is_some_and(|s| s.source == source) {
            return Ok(());
        }
        let Some(footprint) = shadow_footprint(scene) else {
            self.drop_shadow(gl);
            return Ok(());
        };
        if self.shadow.is_none() {
            let mut textures = Vec::new();
            let mut framebuffers = Vec::new();
            for _ in 0..2 {
                let texture = gl.create_texture()?;
                gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA16F as i32, SHADOW_SIZE, SHADOW_SIZE, 0, glow::RGBA, glow::HALF_FLOAT, None);
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
                textures.push(texture);
            }
            let previous = gl.get_parameter_framebuffer(glow::FRAMEBUFFER_BINDING);
            for texture in &textures {
                let framebuffer = gl.create_framebuffer()?;
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
                gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(*texture), 0);
                let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
                framebuffers.push(framebuffer);
                if status != glow::FRAMEBUFFER_COMPLETE {
                    gl.bind_framebuffer(glow::FRAMEBUFFER, previous);
                    for framebuffer in framebuffers {
                        gl.delete_framebuffer(framebuffer);
                    }
                    for texture in textures {
                        gl.delete_texture(texture);
                    }
                    return Err(format!("its framebuffer is incomplete ({status:#x})"));
                }
            }
            gl.bind_framebuffer(glow::FRAMEBUFFER, previous);
            self.shadow = Some(GpuShadow {
                textures: [textures[0], textures[1]],
                framebuffers: [framebuffers[0], framebuffers[1]],
                footprint,
                source: 0,
            });
        }

        let programs = self.programs.as_ref().expect("compiled before the shadow");
        let shadow = self.shadow.as_mut().expect("made above");
        shadow.footprint = footprint;
        shadow.source = source;
        let (textures, framebuffers) = (shadow.textures, shadow.framebuffers);

        let previous = gl.get_parameter_framebuffer(glow::FRAMEBUFFER_BINDING);
        let scissor = gl.is_enabled(glow::SCISSOR_TEST);
        gl.disable(glow::SCISSOR_TEST);
        gl.disable(glow::DEPTH_TEST);
        gl.disable(glow::CULL_FACE);
        gl.viewport(0, 0, SHADOW_SIZE, SHADOW_SIZE);

        // From above: each texel keeps the nearest the model comes to the
        // ground over it.
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffers[0]));
        gl.clear_color(0.0, 0.0, 0.0, 0.0);
        gl.clear(glow::COLOR_BUFFER_BIT);
        gl.enable(glow::BLEND);
        gl.blend_equation(glow::MAX);
        gl.blend_func(glow::ONE, glow::ONE);
        let caster = programs.shadow_caster;
        gl.use_program(Some(caster));
        gl.uniform_3_f32(gl.get_uniform_location(caster, "u_footprint").as_ref(), footprint.centre.0, footprint.centre.1, footprint.half);
        gl.uniform_1_f32(gl.get_uniform_location(caster, "u_plane").as_ref(), footprint.plane);
        gl.uniform_1_f32(gl.get_uniform_location(caster, "u_falloff").as_ref(), footprint.falloff);
        gl.uniform_1_f32(gl.get_uniform_location(caster, "u_contact_falloff").as_ref(), footprint.contact_falloff);
        // The broad shadow into red, cast along the light; the contact into
        // green, straight down, since it is the gap under the part that it
        // darkens wherever the light is.
        for (skew, mask) in [(footprint.skew, (true, false)), ((0.0, 0.0), (false, true))] {
            gl.color_mask(mask.0, mask.1, false, false);
            gl.uniform_2_f32(gl.get_uniform_location(caster, "u_skew").as_ref(), skew.0, skew.1);
            for instance in scene.instances.iter().filter(|i| casts_ground_shadow(i)) {
                let mesh = &scene.meshes[instance.mesh.index()];
                let Some(gpu) = self.meshes.get(&(Arc::as_ptr(mesh) as usize)) else { continue };
                gl.uniform_matrix_4_f32_slice(gl.get_uniform_location(caster, "u_model").as_ref(), false, &column_major(&instance.transform.matrix));
                gl.bind_vertex_array(Some(gpu.vao));
                if gpu.indexed {
                    gl.draw_elements(glow::TRIANGLES, gpu.count, glow::UNSIGNED_INT, 0);
                } else {
                    gl.draw_arrays(glow::TRIANGLES, 0, gpu.count);
                }
            }
        }
        gl.color_mask(true, true, true, true);
        gl.blend_equation(glow::FUNC_ADD);
        gl.disable(glow::BLEND);

        // Blurred across and down, ending back in the first map: the contact
        // a little, once; the overhead shadow wide — a studio's softboxes
        // are big, and the render's penumbra is near half the model's
        // radius — in sixteen more passes of a thirteen-tap kernel, close
        // enough together to stay smooth (spread-out taps ring).
        let blur = programs.shadow_blur;
        gl.use_program(Some(blur));
        gl.bind_vertex_array(Some(programs.backdrop_vao));
        gl.uniform_1_i32(gl.get_uniform_location(blur, "t_source").as_ref(), 0);
        gl.active_texture(glow::TEXTURE0);
        // Taps half a texel off the grid, so linear filtering mixes each
        // texel with its neighbour: at whole-texel spacing a pass only ever
        // mixes texels that far apart, and the floor came out combed.
        let passes = std::iter::once((1.0, true)).chain(std::iter::repeat((2.5, false)).take(16));
        for (reach, contact) in passes {
            let reach = reach / SHADOW_SIZE as f32;
            gl.uniform_1_f32(gl.get_uniform_location(blur, "u_blur_contact").as_ref(), if contact { 1.0 } else { 0.0 });
            for (from, to, step) in [(0usize, 1usize, (reach, 0.0)), (1, 0, (0.0, reach))] {
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffers[to]));
                gl.bind_texture(glow::TEXTURE_2D, Some(textures[from]));
                gl.uniform_2_f32(gl.get_uniform_location(blur, "u_step").as_ref(), step.0, step.1);
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
            }
        }

        gl.bind_framebuffer(glow::FRAMEBUFFER, previous);
        if scissor {
            gl.enable(glow::SCISSOR_TEST);
        }
        Ok(())
    }

    unsafe fn drop_shadow(&mut self, gl: &glow::Context) {
        if let Some(shadow) = self.shadow.take() {
            for framebuffer in shadow.framebuffers {
                gl.delete_framebuffer(framebuffer);
            }
            for texture in shadow.textures {
                gl.delete_texture(texture);
            }
        }
    }

    /// The scene's environment as Material Preview lights with it, made
    /// again when the environment changes.
    unsafe fn sync_environment(&mut self, gl: &glow::Context, scene: &SceneSnapshot) -> Result<(), String> {
        let source = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (Arc::as_ptr(&scene.environment) as usize).hash(&mut h);
            match &scene.background {
                tequila_render_core::environment::Background::Environment => 0u8.hash(&mut h),
                tequila_render_core::environment::Background::Color(c) => (1u8, c.r.to_bits(), c.g.to_bits(), c.b.to_bits()).hash(&mut h),
                tequila_render_core::environment::Background::Backplate { image } => (2u8, Arc::as_ptr(image) as usize).hash(&mut h),
            }
            h.finish()
        };
        if self.environment.as_ref().is_some_and(|e| e.source == source) {
            return Ok(());
        }
        let map = environment_map(&scene.environment);
        let (backdrop, on_film) = background_map(scene);
        let background = gl.create_texture()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(background));
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGB16F as i32,
            backdrop.0 as i32,
            backdrop.1 as i32,
            0,
            glow::RGB,
            glow::FLOAT,
            Some(bytes_of(&backdrop.2)),
        );
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, if on_film { glow::CLAMP_TO_EDGE } else { glow::REPEAT } as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
        let texture = gl.create_texture()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGB16F as i32,
            ENVIRONMENT_WIDTH as i32,
            ENVIRONMENT_HEIGHT as i32,
            0,
            glow::RGB,
            glow::FLOAT,
            Some(bytes_of(&map.radiance)),
        );
        gl.generate_mipmap(glow::TEXTURE_2D);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR_MIPMAP_LINEAR as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::REPEAT as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
        gl.bind_texture(glow::TEXTURE_2D, None);
        if let Some(old) = self.environment.take() {
            gl.delete_texture(old.texture);
            gl.delete_texture(old.background);
        }
        let levels = (ENVIRONMENT_WIDTH.max(ENVIRONMENT_HEIGHT) as f32).log2().floor() + 1.0;
        self.environment = Some(GpuEnvironment { texture, levels, irradiance: map.irradiance, background, background_on_film: on_film, source });
        Ok(())
    }

    unsafe fn set_material(&self, gl: &glow::Context, program: glow::Program, index: usize, mode: GpuMode) {
        let Some(material) = self.materials.get(index) else { return };
        let location = |name: &'static str| self.uniform(gl, program, name);
        let set3 = |name: &'static str, s: Spectrum| {
            let v = rgb(s);
            gl.uniform_3_f32(location(name).as_ref(), v[0], v[1], v[2]);
        };
        set3("u_base", material.base_color);
        set3("u_transmission_colour", material.transmission_color);
        set3("u_cloud", material.cloud);
        set3("u_emission", material.emission);
        for (name, value) in [
            ("u_base_weight", material.base_weight),
            ("u_metalness", material.metalness),
            ("u_specular_weight", material.specular_weight),
            ("u_roughness", material.roughness),
            ("u_coat_weight", material.coat_weight),
            ("u_coat_roughness", material.coat_roughness),
            ("u_transmission", material.transmission),
            ("u_ior", material.ior),
        ] {
            gl.uniform_1_f32(location(name).as_ref(), value);
        }
        let bind = |unit: u32, source: &Source, flag: &'static str, uv: &'static str, is_channel: bool| {
            match source {
                Source::Texture { texture, channel, uv: transform, .. } => {
                    let Some(gpu) = self.textures.get(&(Arc::as_ptr(texture) as usize)) else {
                        gl.uniform_1_i32(location(flag).as_ref(), -1);
                        return;
                    };
                    gl.active_texture(glow::TEXTURE0 + unit);
                    gl.bind_texture(glow::TEXTURE_2D, Some(gpu.texture));
                    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, wrap_mode(transform.wrap[0]));
                    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, wrap_mode(transform.wrap[1]));
                    let flips = transform.flip[0] as i32 as f32 + 2.0 * transform.flip[1] as i32 as f32 + 4.0 * transform.rigid as i32 as f32;
                    let packed = [
                        transform.scale[0], transform.scale[1], transform.pivot[0], transform.pivot[1],
                        transform.offset[0], transform.offset[1], transform.rotation, flips,
                    ];
                    gl.uniform_4_f32_slice(location(uv).as_ref(), &packed);
                    let value = if is_channel { channel.map(|c| c as i32).unwrap_or(0) } else { 1 };
                    gl.uniform_1_i32(location(flag).as_ref(), value);
                }
                Source::Constant => {
                    gl.uniform_1_i32(location(flag).as_ref(), if is_channel { -1 } else { 0 });
                }
            }
        };
        bind(0, &material.base_color_source, "u_base_texture", "u_base_uv", false);
        bind(1, &material.metalness_source, "u_metal_channel", "u_metal_uv", true);
        bind(2, &material.roughness_source, "u_rough_channel", "u_rough_uv", true);
        bind(3, &material.normal_source, "u_normal_texture", "u_normal_uv", false);
        bind(EMISSION_UNIT, &material.emission_source, "u_emission_texture", "u_emission_uv", false);
        // What each map is multiplied by. Ones where a parameter is not read
        // from a map, so the last part's factor never reaches the next.
        let scale_of = |source: &Source| match source {
            Source::Texture { scale, .. } => *scale,
            Source::Constant => [1.0; 3],
        };
        let base = scale_of(&material.base_color_source);
        gl.uniform_3_f32(location("u_base_scale").as_ref(), base[0], base[1], base[2]);
        gl.uniform_1_f32(location("u_metal_scale").as_ref(), scale_of(&material.metalness_source)[0]);
        gl.uniform_1_f32(location("u_rough_scale").as_ref(), scale_of(&material.roughness_source)[0]);
        let glow = material.glow(mode);
        gl.uniform_3_f32(location("u_emission_scale").as_ref(), glow[0], glow[1], glow[2]);

        // The labels, their artwork on units of their own.
        let mut modes = [0i32; 4 * MAX_LABELS];
        let mut uvs = [0f32; 8 * MAX_LABELS];
        let mut finishes = [0f32; 4 * MAX_LABELS];
        let mut count = 0;
        for label in &material.labels {
            let Some(gpu) = self.label_textures.get(&(Arc::as_ptr(&label.texture) as usize)) else { continue };
            gl.active_texture(glow::TEXTURE0 + LABEL_UNIT + count as u32);
            gl.bind_texture(glow::TEXTURE_2D, Some(gpu.texture));
            modes[4 * count..4 * count + 4].copy_from_slice(&label.mode);
            uvs[8 * count..8 * count + 8].copy_from_slice(&label.uv);
            finishes[4 * count..4 * count + 4].copy_from_slice(&[label.opacity, label.roughness, label.metallic as i32 as f32, 0.0]);
            count += 1;
        }
        gl.uniform_1_i32(location("u_label_count").as_ref(), count as i32);
        if count > 0 {
            gl.uniform_4_i32_slice(location("u_label_mode").as_ref(), &modes);
            gl.uniform_4_f32_slice(location("u_label_uv").as_ref(), &uvs);
            gl.uniform_4_f32_slice(location("u_label_finish").as_ref(), &finishes);
        }
        gl.active_texture(glow::TEXTURE0);
    }

    /// Upload what the scene has that the GPU does not, and let go of what it
    /// no longer has.
    unsafe fn sync_scene(&mut self, gl: &glow::Context, scene: &Arc<SceneSnapshot>) -> Result<(), String> {
        if self.materials_for.as_ref().is_some_and(|s| Arc::ptr_eq(s, scene)) {
            return Ok(());
        }
        let mut live_meshes = std::collections::HashSet::new();
        let mut new_meshes = Vec::new();
        for mesh in &scene.meshes {
            let key = Arc::as_ptr(mesh) as usize;
            if live_meshes.insert(key) && !self.meshes.contains_key(&key) {
                new_meshes.push(mesh);
            }
        }
        // Laid out side by side, then handed to the card one after another
        // as OpenGL has it. One at a time, a model of 2,000 parts held the
        // window for half a second as it opened.
        for some in batches(&new_meshes) {
            for (mesh, data) in some.iter().zip(mesh_data_of(some)) {
                self.meshes.insert(Arc::as_ptr(mesh) as usize, upload_mesh(gl, mesh, &data)?);
            }
        }
        let stale: Vec<usize> = self.meshes.keys().copied().filter(|k| !live_meshes.contains(k)).collect();
        for key in stale {
            if let Some(mesh) = self.meshes.remove(&key) {
                delete_mesh(gl, mesh);
            }
        }

        self.materials = (0..scene.materials.len()).map(|i| SolidMaterial::of(scene, i)).collect();
        self.lights = PreviewLights::of(scene);
        self.largest = largest_parts(scene);
        self.material_programs = None;
        let mut live_textures = std::collections::HashSet::new();
        for material in &self.materials {
            for source in [
                &material.base_color_source,
                &material.metalness_source,
                &material.roughness_source,
                &material.normal_source,
                &material.emission_source,
            ] {
                if let Source::Texture { texture, .. } = source {
                    let key = Arc::as_ptr(texture) as usize;
                    live_textures.insert(key);
                    if let std::collections::hash_map::Entry::Vacant(slot) = self.textures.entry(key) {
                        slot.insert(upload_texture(gl, texture)?);
                    }
                }
            }
        }
        let mut live_labels = std::collections::HashSet::new();
        for label in self.materials.iter().flat_map(|m| &m.labels) {
            let key = Arc::as_ptr(&label.texture) as usize;
            live_labels.insert(key);
            if let std::collections::hash_map::Entry::Vacant(slot) = self.label_textures.entry(key) {
                slot.insert(upload_label(gl, &label.texture)?);
            }
        }
        let stale_labels: Vec<usize> = self.label_textures.keys().copied().filter(|k| !live_labels.contains(k)).collect();
        for key in stale_labels {
            if let Some(texture) = self.label_textures.remove(&key) {
                gl.delete_texture(texture.texture);
            }
        }
        let mut live_volumes = std::collections::HashSet::new();
        for material in &self.materials {
            if let Some(grid) = &material.volume {
                let key = Arc::as_ptr(grid) as usize;
                live_volumes.insert(key);
                if let std::collections::hash_map::Entry::Vacant(slot) = self.volumes.entry(key) {
                    slot.insert(upload_volume(gl, grid)?);
                }
            }
        }
        let stale_volumes: Vec<usize> = self.volumes.keys().copied().filter(|k| !live_volumes.contains(k)).collect();
        for key in stale_volumes {
            if let Some(volume) = self.volumes.remove(&key) {
                gl.delete_texture(volume.texture);
            }
        }
        let stale: Vec<usize> = self.textures.keys().copied().filter(|k| !live_textures.contains(k)).collect();
        for key in stale {
            if let Some(texture) = self.textures.remove(&key) {
                gl.delete_texture(texture.texture);
            }
        }
        self.materials_for = Some(scene.clone());
        Ok(())
    }
}

/// Interleaved position, normal and UV. A mesh without vertex normals is
/// faceted, and is drawn faceted: each triangle gets its own three vertices
/// and its face normal, rather than a smooth normal nobody authored.
/// Floats per vertex: position, normal, UV, and the tangent frame (`xyzw`,
/// all zero for a mesh without one).
const VERTEX_FLOATS: usize = 12;

fn vertex_data(mesh: &Mesh) -> (Vec<f32>, Option<Vec<u32>>) {
    let has_uv = mesh.uvs.len() == mesh.positions.len();
    let uv = |i: usize| if has_uv { [mesh.uvs[i].x, mesh.uvs[i].y] } else { [0.0, 0.0] };
    let has_tangents = mesh.tangents.len() == mesh.positions.len();
    let tangent = |i: usize| {
        if has_tangents {
            let t = mesh.tangents[i];
            [t.x, t.y, t.z, t.w]
        } else {
            [0.0; 4]
        }
    };
    if mesh.normals.len() == mesh.positions.len() {
        let mut data = Vec::with_capacity(mesh.positions.len() * VERTEX_FLOATS);
        for (i, (p, n)) in mesh.positions.iter().zip(&mesh.normals).enumerate() {
            let (t, g) = (uv(i), tangent(i));
            data.extend_from_slice(&[p.x, p.y, p.z, n.x, n.y, n.z, t[0], t[1], g[0], g[1], g[2], g[3]]);
        }
        (data, Some(mesh.indices.clone()))
    } else {
        let mut data = Vec::with_capacity(mesh.indices.len() * VERTEX_FLOATS);
        for triangle in mesh.indices.chunks_exact(3) {
            let [a, b, c] = [triangle[0] as usize, triangle[1] as usize, triangle[2] as usize];
            let n = (mesh.positions[b] - mesh.positions[a])
                .cross(mesh.positions[c] - mesh.positions[a])
                .try_normalize()
                .unwrap_or(Vec3::Y);
            for i in [a, b, c] {
                let (p, t, g) = (mesh.positions[i], uv(i), tangent(i));
                data.extend_from_slice(&[p.x, p.y, p.z, n.x, n.y, n.z, t[0], t[1], g[0], g[1], g[2], g[3]]);
            }
        }
        (data, None)
    }
}

/// A UV set's places laid out as [`vertex_data`] lays the mesh's vertices
/// out: one a vertex where the mesh is drawn by its indices, one a corner
/// where it is drawn faceted.
fn checker_uv_data(mesh: &Mesh, uvs: &[tequila_core::math::Vec2]) -> Vec<f32> {
    let at = |i: usize| uvs.get(i).map_or([0.0, 0.0], |p| [p.x, p.y]);
    if mesh.normals.len() == mesh.positions.len() {
        (0..mesh.positions.len()).flat_map(at).collect()
    } else {
        mesh.indices.iter().flat_map(|&i| at(i as usize)).collect()
    }
}

unsafe fn delete_mesh(gl: &glow::Context, mesh: GpuMesh) {
    gl.delete_vertex_array(mesh.vao);
    gl.delete_vertex_array(mesh.edge_vao);
    gl.delete_vertex_array(mesh.model_vao);
    for buffer in mesh.buffers {
        gl.delete_buffer(buffer);
    }
}

/// What the card is given of a mesh, laid out for it.
struct MeshData {
    vertices: Vec<f32>,
    /// `None` for a faceted mesh, drawn a corner at a time.
    indices: Option<Vec<u32>>,
    /// The wireframe's lines: every edge once, over the same vertices.
    edges: Vec<u32>,
    /// The model's own edges: a CAD part's B-rep edges, or a mesh's creases
    /// and borders when it brought none. Positions, two a line.
    lines: Vec<f32>,
    bounds: (Vec3, Vec3),
}

impl MeshData {
    /// How many vertices are drawn. Each is VERTEX_FLOATS long: dividing by
    /// eight drew half as many again as there are, off the end of the buffer.
    fn count(&self) -> usize {
        self.indices.as_ref().map_or(self.vertices.len() / VERTEX_FLOATS, Vec::len)
    }
}

fn mesh_data(mesh: &Mesh) -> MeshData {
    let (vertices, indices) = vertex_data(mesh);
    let mut low = Vec3::splat(f32::INFINITY);
    let mut high = Vec3::splat(f32::NEG_INFINITY);
    for p in &mesh.positions {
        low = low.min(*p);
        high = high.max(*p);
    }
    let made;
    let lines = if mesh.edge_lines.len() >= 2 {
        &mesh.edge_lines
    } else {
        made = tequila_scene::measure::FeatureEdges::of(mesh).segments(mesh);
        &made
    };
    let lines = lines.iter().flat_map(|p| [p.x, p.y, p.z]).collect();
    let mut data = MeshData { vertices, indices, edges: Vec::new(), lines, bounds: (low, high) };
    data.edges = edge_indices(mesh, data.count(), data.indices.is_some());
    data
}

/// Fewer triangles than this are laid out on the thread that asks: sharing
/// out a part or two costs more than it saves.
const SIDE_BY_SIDE_TRIANGLES: usize = 50_000;

/// [`mesh_data`] of each of `meshes`, in order.
fn mesh_data_of(meshes: &[&Arc<Mesh>]) -> Vec<MeshData> {
    use rayon::prelude::*;
    if meshes.len() < 2 || meshes.iter().map(|m| m.triangle_count()).sum::<usize>() < SIDE_BY_SIDE_TRIANGLES {
        return meshes.iter().map(|mesh| mesh_data(mesh)).collect();
    }
    meshes.par_iter().map(|mesh| mesh_data(mesh)).collect()
}

/// `meshes` in runs of about four million triangles at most, so what is laid
/// out and not yet on the card stays within half a gigabyte or so, whatever
/// the size of the model.
fn batches<'a, 'b>(meshes: &'a [&'b Arc<Mesh>]) -> Vec<&'a [&'b Arc<Mesh>]> {
    const TRIANGLES: usize = 4_000_000;
    let mut batches = Vec::new();
    let (mut start, mut held) = (0, 0);
    for (i, mesh) in meshes.iter().enumerate() {
        if held > 0 && held + mesh.triangle_count() > TRIANGLES {
            batches.push(&meshes[start..i]);
            (start, held) = (i, 0);
        }
        held += mesh.triangle_count();
    }
    if start < meshes.len() {
        batches.push(&meshes[start..]);
    }
    batches
}

unsafe fn upload_mesh(gl: &glow::Context, mesh: &Arc<Mesh>, data: &MeshData) -> Result<GpuMesh, String> {
    let vao = gl.create_vertex_array()?;
    gl.bind_vertex_array(Some(vao));
    let vbo = gl.create_buffer()?;
    gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
    gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes_of(&data.vertices), glow::STATIC_DRAW);
    let stride = (VERTEX_FLOATS * 4) as i32;
    for (location, size, offset) in [(0u32, 3, 0), (1, 3, 12), (2, 2, 24), (3, 4, 32)] {
        gl.enable_vertex_attrib_array(location);
        gl.vertex_attrib_pointer_f32(location, size, glow::FLOAT, false, stride, offset);
    }
    let mut buffers = vec![vbo];
    if let Some(indices) = &data.indices {
        let ebo = gl.create_buffer()?;
        gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(ebo));
        gl.buffer_data_u8_slice(glow::ELEMENT_ARRAY_BUFFER, bytes_of(indices), glow::STATIC_DRAW);
        buffers.push(ebo);
    }
    gl.bind_vertex_array(None);

    let edge_vao = gl.create_vertex_array()?;
    gl.bind_vertex_array(Some(edge_vao));
    gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
    gl.enable_vertex_attrib_array(0);
    gl.vertex_attrib_pointer_f32(0, 3, glow::FLOAT, false, stride, 0);
    let edge_buffer = gl.create_buffer()?;
    gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(edge_buffer));
    gl.buffer_data_u8_slice(glow::ELEMENT_ARRAY_BUFFER, bytes_of(&data.edges), glow::STATIC_DRAW);
    buffers.push(edge_buffer);
    gl.bind_vertex_array(None);

    let model_vao = gl.create_vertex_array()?;
    gl.bind_vertex_array(Some(model_vao));
    let model_buffer = gl.create_buffer()?;
    gl.bind_buffer(glow::ARRAY_BUFFER, Some(model_buffer));
    gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes_of(&data.lines), glow::STATIC_DRAW);
    gl.enable_vertex_attrib_array(0);
    gl.vertex_attrib_pointer_f32(0, 3, glow::FLOAT, false, 12, 0);
    buffers.push(model_buffer);
    gl.bind_vertex_array(None);
    gl.bind_buffer(glow::ARRAY_BUFFER, None);
    Ok(GpuMesh {
        bounds: data.bounds,
        vao,
        buffers,
        count: data.count() as i32,
        indexed: data.indices.is_some(),
        edge_vao,
        edge_count: data.edges.len() as i32,
        model_vao,
        model_count: (data.lines.len() / 6 * 2) as i32,
        _mesh: mesh.clone(),
    })
}

/// Every edge of a mesh once, as pairs of indices into its vertex data: an
/// indexed mesh's from its triangles, shared edges counted once; a faceted
/// mesh's - three vertices a triangle - from each triangle's own three.
fn edge_indices(mesh: &Mesh, vertices: usize, indexed: bool) -> Vec<u32> {
    let mut edges = Vec::new();
    if indexed {
        let mut seen = std::collections::HashSet::with_capacity(mesh.indices.len());
        for t in mesh.indices.chunks_exact(3) {
            for (a, b) in [(t[0], t[1]), (t[1], t[2]), (t[2], t[0])] {
                let key = (a.min(b), a.max(b));
                if seen.insert(key) {
                    edges.extend_from_slice(&[key.0, key.1]);
                }
            }
        }
    } else {
        for t in 0..vertices / 3 {
            let i = (t * 3) as u32;
            edges.extend_from_slice(&[i, i + 1, i + 1, i + 2, i + 2, i]);
        }
    }
    edges
}

const ENVIRONMENT_WIDTH: usize = 256;
const ENVIRONMENT_HEIGHT: usize = 128;

/// An environment as Material Preview reads it.
struct EnvironmentMap {
    /// Linear radiance in the rendering space, RGB, row by row from the top.
    radiance: Vec<f32>,
    /// Nine spherical-harmonic coefficients of the radiance, RGB each.
    irradiance: [f32; 27],
}

/// The direction an equirectangular texel looks along, as the shader's
/// `equirect` reads it back.
fn texel_direction(u: f32, v: f32) -> Vec3 {
    let phi = (u - 0.5) * std::f32::consts::TAU;
    let theta = v * std::f32::consts::PI;
    tequila_core::math::vec3(theta.sin() * phi.sin(), theta.cos(), theta.sin() * phi.cos())
}

/// What the camera sees behind the model, as the render's background shows
/// it: (width, height, RGB), and whether it lies on the frame (a backplate)
/// rather than over the sphere.
fn background_map(scene: &SceneSnapshot) -> ((usize, usize, Vec<f32>), bool) {
    use tequila_render_core::environment::Background;
    match &scene.background {
        Background::Backplate { .. } => {
            let (w, h) = (512, 288);
            let mut data = Vec::with_capacity(w * h * 3);
            for y in 0..h {
                for x in 0..w {
                    let film = tequila_core::math::Vec2 { x: (x as f32 + 0.5) / w as f32, y: (y as f32 + 0.5) / h as f32 };
                    let c = scene.background.radiance(&scene.environment, Vec3::ZERO, Vec3::Y, film);
                    data.extend_from_slice(&[c.r, c.g, c.b]);
                }
            }
            ((w, h, data), true)
        }
        _ => {
            let (w, h) = (512, 256);
            let mut data = Vec::with_capacity(w * h * 3);
            for y in 0..h {
                for x in 0..w {
                    let d = texel_direction((x as f32 + 0.5) / w as f32, (y as f32 + 0.5) / h as f32);
                    let c = scene.background.radiance(&scene.environment, Vec3::ZERO, d, tequila_core::math::Vec2 { x: 0.5, y: 0.5 });
                    data.extend_from_slice(&[c.r, c.g, c.b]);
                }
            }
            ((w, h, data), false)
        }
    }
}

fn environment_map(environment: &tequila_render_core::environment::Environment) -> EnvironmentMap {
    let (w, h) = (ENVIRONMENT_WIDTH, ENVIRONMENT_HEIGHT);
    let mut radiance = Vec::with_capacity(w * h * 3);
    let mut irradiance = [0.0f32; 27];
    for y in 0..h {
        let v = (y as f32 + 0.5) / h as f32;
        // Each texel's solid angle.
        let area = (std::f32::consts::TAU / w as f32) * (std::f32::consts::PI / h as f32) * (v * std::f32::consts::PI).sin();
        for x in 0..w {
            let d = texel_direction((x as f32 + 0.5) / w as f32, v);
            let l = environment.radiance(d);
            radiance.extend_from_slice(&[l.r, l.g, l.b]);
            let basis = [
                0.282095,
                0.488603 * d.y,
                0.488603 * d.z,
                0.488603 * d.x,
                1.092548 * d.x * d.y,
                1.092548 * d.y * d.z,
                0.315392 * (3.0 * d.z * d.z - 1.0),
                1.092548 * d.x * d.z,
                0.546274 * (d.x * d.x - d.y * d.y),
            ];
            for (i, b) in basis.iter().enumerate() {
                irradiance[i * 3] += l.r * b * area;
                irradiance[i * 3 + 1] += l.g * b * area;
                irradiance[i * 3 + 2] += l.b * b * area;
            }
        }
    }
    EnvironmentMap { radiance, irradiance }
}

/// What the ground shadow depends on, as one number: where each part is and
/// whether it casts, and the environment it leans away from. Not the
/// materials, so dragging a colour slider does not redraw it.
fn shadow_source(scene: &SceneSnapshot) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (Arc::as_ptr(&scene.environment) as usize).hash(&mut h);
    for instance in &scene.instances {
        (Arc::as_ptr(&scene.meshes[instance.mesh.index()]) as usize).hash(&mut h);
        for row in &instance.transform.matrix.m {
            for v in row {
                v.to_bits().hash(&mut h);
            }
        }
        (casts_ground_shadow(instance), instance.shadow_catcher.as_ref().map(|c| (c.occlusion_only, c.shadows))).hash(&mut h);
    }
    h.finish()
}

/// Whether a part darkens the ground: what the camera sees and what casts
/// shadows in the render, and not the floor itself.
fn casts_ground_shadow(instance: &tequila_render_core::scene::Instance) -> bool {
    instance.visible_to_camera && instance.casts_shadows && instance.shadow_catcher.is_none_or(|c| c.part) && !instance.light_proxy
}

/// The box that holds the parts [`casts_ground_shadow`] takes for the model.
fn product_bounds(scene: &SceneSnapshot) -> tequila_core::math::Aabb {
    let mut model = tequila_core::math::Aabb::EMPTY;
    for instance in scene.instances.iter().filter(|i| casts_ground_shadow(i)) {
        model.extend(&scene.mesh(instance.mesh).bounds().transformed(&instance.transform));
    }
    model
}

/// Where the ground shadow lies for `scene`: under the parts that cast one,
/// on the floor the render catches shadows on. None without a floor, with a
/// floor that catches none, or with nothing near enough to it to darken it.
fn shadow_footprint(scene: &SceneSnapshot) -> Option<ShadowFootprint> {
    let floor = scene.instances.iter().find(|i| i.shadow_catcher.is_some_and(|c| c.shadows && !c.part))?;
    let plane = scene.mesh(floor.mesh).bounds().transformed(&floor.transform).max.y;
    let model = product_bounds(scene);
    if model.is_empty() {
        return None;
    }
    let size = model.diagonal();
    let across = size.x.max(size.z).max(1e-6);
    // A studio's light comes mostly from above, so the floor darkens under
    // the whole of the model seen from overhead, a little less where the
    // surface over it is higher: a sphere's shadow is its disc, softening
    // towards the rim. Measured against the model's own height, not its
    // top's height above the floor, so lifting it off the floor does not
    // stretch the shadow out.
    let falloff = (size.y * 2.5).max(across * 0.2);
    // And the floor goes nearly black right where the model meets it, as
    // the render's does: light cannot get into the gap.
    let contact_falloff = (size.y * 0.6).max(across * 0.05);
    if model.min.y - plane >= falloff {
        return None;
    }
    let catcher = floor.shadow_catcher.as_ref().expect("found by it");
    let centre = model.center();
    let skew = light_lean(&scene.environment);
    let lean = (skew.0 * skew.0 + skew.1 * skew.1).sqrt();
    Some(ShadowFootprint {
        centre: (centre.x, centre.z),
        // Room for the blur to spread beyond the silhouette, and for the
        // shadow to lean.
        half: across * 1.5 + lean * size.y,
        plane,
        falloff,
        contact_falloff,
        strength: if catcher.occlusion_only { 0.45 } else { 0.64 },
        contact_strength: 0.93,
        skew,
    })
}

/// Which way the environment's light leans, as the floor receives it: the
/// shift, in x and z per unit of height, of a shadow cast along it.
///
/// The irradiance-weighted mean direction of the sky over the floor. A sky
/// even all round has none, and its shadows fall straight down; a sun or a
/// softbox off to one side moves them away from itself, as far as the
/// light is one-sided.
fn light_lean(environment: &tequila_render_core::environment::Environment) -> (f32, f32) {
    let (w, h) = (48usize, 12usize);
    let (mut sum, mut total) = (Vec3::ZERO, 0.0f32);
    for y in 0..h {
        // The upper hemisphere only: light from below the floor casts no
        // shadow on it.
        let elevation = (y as f32 + 0.5) / h as f32 * std::f32::consts::FRAC_PI_2;
        let (up, around) = (elevation.sin(), elevation.cos());
        for x in 0..w {
            let azimuth = (x as f32 + 0.5) / w as f32 * std::f32::consts::TAU;
            let d = tequila_core::math::vec3(around * azimuth.cos(), up, around * azimuth.sin());
            let l = environment.radiance(d);
            let luminance = 0.2126 * l.r + 0.7152 * l.g + 0.0722 * l.b;
            // Received by the floor as its cosine, over a band that narrows
            // towards the zenith.
            let weight = luminance.max(0.0) * up * around;
            sum = sum + d * weight;
            total += weight;
        }
    }
    if total <= 0.0 {
        return (0.0, 0.0);
    }
    let mean = sum * (1.0 / total);
    // An even sky's mean is straight up at two thirds; anything sideways is
    // the light's lean. Kept within a long evening shadow's length.
    let even = 2.0 / 3.0;
    let tilt = (-mean.x / mean.y.max(even * 0.25), -mean.z / mean.y.max(even * 0.25));
    let length = (tilt.0 * tilt.0 + tilt.1 * tilt.1).sqrt();
    if length > 1.5 {
        (tilt.0 * 1.5 / length, tilt.1 * 1.5 / length)
    } else {
        tilt
    }
}

fn bytes_of<T: Copy>(data: &[T]) -> &[u8] {
    // SAFETY: f32 and u32 have no padding and every bit pattern is a valid
    // byte; the slice covers exactly the vector's initialized elements.
    unsafe { std::slice::from_raw_parts(data.as_ptr() as *const u8, std::mem::size_of_val(data)) }
}

/// The largest texture uploaded. Past this a solid view gains nothing a
/// person can see, and a few 8K maps would otherwise fill the card.
const TEXTURE_LIMIT: usize = 2048;

fn encode_srgb8(v: f32) -> u8 {
    let v = v.clamp(0.0, 1.0);
    let s = if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
    (s * 255.0 + 0.5) as u8
}

unsafe fn upload_texture(gl: &glow::Context, texture: &Arc<Texture>) -> Result<GpuTexture, String> {
    let pyramid = texture.pyramid();
    let level = (0..pyramid.levels())
        .find(|&l| pyramid.level(l).width.max(pyramid.level(l).height) <= TEXTURE_LIMIT)
        .unwrap_or(pyramid.levels() - 1);
    let image = pyramid.level(level);
    // Colour is stored linear; sent as sRGB-encoded bytes into an sRGB
    // texture, so filtering happens on linear values and eight bits are
    // spent where the eye needs them. Data maps are sent as they are.
    let colour = texture.role == MapRole::Color;
    let mut bytes = Vec::with_capacity(image.width * image.height * 4);
    for y in 0..image.height {
        for x in 0..image.width {
            // Grey reads as three equal channels, and no alpha as 1.
            let [r, g, b, a] = image.rgba(x, y);
            let encode = |v: f32| if colour { encode_srgb8(v) } else { (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8 };
            bytes.extend_from_slice(&[encode(r), encode(g), encode(b), (a.clamp(0.0, 1.0) * 255.0 + 0.5) as u8]);
        }
    }
    let handle = gl.create_texture()?;
    gl.bind_texture(glow::TEXTURE_2D, Some(handle));
    gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
    gl.tex_image_2d(
        glow::TEXTURE_2D,
        0,
        (if colour { glow::SRGB8_ALPHA8 } else { glow::RGBA8 }) as i32,
        image.width as i32,
        image.height as i32,
        0,
        glow::RGBA,
        glow::UNSIGNED_BYTE,
        Some(&bytes),
    );
    gl.generate_mipmap(glow::TEXTURE_2D);
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR_MIPMAP_LINEAR as i32);
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
    gl.bind_texture(glow::TEXTURE_2D, None);
    Ok(GpuTexture { texture: handle, _source: texture.clone() })
}

/// A label's artwork as `Texture::sample_decal` reads it: colour multiplied
/// by coverage before filtering, so an edge does not pick up whatever colour
/// the clear pixels happen to hold, and clear past the picture's edges.
unsafe fn upload_label(gl: &glow::Context, texture: &Arc<Texture>) -> Result<GpuTexture, String> {
    let pyramid = texture.pyramid();
    let level = (0..pyramid.levels())
        .find(|&l| pyramid.level(l).width.max(pyramid.level(l).height) <= TEXTURE_LIMIT)
        .unwrap_or(pyramid.levels() - 1);
    let image = pyramid.level(level);
    let colour = texture.role == MapRole::Color;
    let mut bytes = Vec::with_capacity(image.width * image.height * 4);
    for y in 0..image.height {
        for x in 0..image.width {
            let [r, g, b, a] = image.rgba(x, y);
            let a = a.clamp(0.0, 1.0);
            let encode = |v: f32| if colour { encode_srgb8(v * a) } else { ((v * a).clamp(0.0, 1.0) * 255.0 + 0.5) as u8 };
            bytes.extend_from_slice(&[encode(r), encode(g), encode(b), (a * 255.0 + 0.5) as u8]);
        }
    }
    let handle = gl.create_texture()?;
    gl.bind_texture(glow::TEXTURE_2D, Some(handle));
    gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
    gl.tex_image_2d(
        glow::TEXTURE_2D,
        0,
        (if colour { glow::SRGB8_ALPHA8 } else { glow::RGBA8 }) as i32,
        image.width as i32,
        image.height as i32,
        0,
        glow::RGBA,
        glow::UNSIGNED_BYTE,
        Some(&bytes),
    );
    gl.generate_mipmap(glow::TEXTURE_2D);
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR_MIPMAP_LINEAR as i32);
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
    // Clear past the edges: a label is printed once, never tiled.
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_BORDER as i32);
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_BORDER as i32);
    gl.tex_parameter_f32_slice(glow::TEXTURE_2D, glow::TEXTURE_BORDER_COLOR, &[0.0, 0.0, 0.0, 0.0]);
    gl.bind_texture(glow::TEXTURE_2D, None);
    Ok(GpuTexture { texture: handle, _source: texture.clone() })
}

/// A Volume Map's grid as a 3D texture: one float a voxel, filtered
/// trilinearly as the renderer samples it, and zero past its edges.
unsafe fn upload_volume(gl: &glow::Context, grid: &Arc<tequila_texture::volume::VolumeGrid>) -> Result<GpuVolume, String> {
    let handle = gl.create_texture()?;
    gl.bind_texture(glow::TEXTURE_3D, Some(handle));
    let [x, y, z] = grid.resolution;
    gl.tex_image_3d(
        glow::TEXTURE_3D,
        0,
        glow::R32F as i32,
        x as i32,
        y as i32,
        z as i32,
        0,
        glow::RED,
        glow::FLOAT,
        Some(bytes_of(&grid.data)),
    );
    for wrap in [glow::TEXTURE_WRAP_S, glow::TEXTURE_WRAP_T, glow::TEXTURE_WRAP_R] {
        gl.tex_parameter_i32(glow::TEXTURE_3D, wrap, glow::CLAMP_TO_BORDER as i32);
    }
    gl.tex_parameter_f32_slice(glow::TEXTURE_3D, glow::TEXTURE_BORDER_COLOR, &[0.0, 0.0, 0.0, 0.0]);
    gl.tex_parameter_i32(glow::TEXTURE_3D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
    gl.tex_parameter_i32(glow::TEXTURE_3D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
    gl.bind_texture(glow::TEXTURE_3D, None);
    Ok(GpuVolume { texture: handle, _source: grid.clone() })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The kept picture is put up only for the very frame it is of: a change
    /// to anything a frame is drawn from is another frame.
    #[test]
    fn a_frame_that_differs_in_anything_is_another() {
        let demo = tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.5);
        let scene = Arc::new(SceneSnapshot::new(demo.meshes.clone(), demo.instances.clone(), demo.materials.clone(), demo.environment.clone()));
        let checker = |key, uvs| CheckerFrame { instances: vec![1], image: Arc::new((1, vec![0; 4])), key, uvs };
        let frame = || Frame {
            scene: scene.clone(),
            camera: Camera::look_at(tequila_core::math::vec3(0.0, 2.0, 5.0), Vec3::Y, Vec3::Y),
            selected: vec![3],
            pixels_per_point: 2.0,
            mode: GpuMode::Solid,
            exposure: 1.0,
            model_edges: false,
            checker: Some(checker(7, None)),
            capture: false,
        };
        let whole = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(300.0, 200.0));
        let info = |viewport, clip_rect| egui::PaintCallbackInfo { viewport, clip_rect, pixels_per_point: 2.0, screen_size_px: [600, 400] };
        let first = Shown::of(&frame(), &info(whole, whole));
        assert!(first == Shown::of(&frame(), &info(whole, whole)));
        // The picture P takes is the one on screen, where nothing is ringed.
        assert!(first == Shown::of(&Frame { capture: true, ..frame() }, &info(whole, whole)));

        let others = [
            ("scene", Frame { scene: Arc::new((*scene).clone()), ..frame() }),
            ("camera", Frame { camera: Camera::look_at(tequila_core::math::vec3(0.0, 2.0, 5.001), Vec3::Y, Vec3::Y), ..frame() }),
            ("selection", Frame { selected: Vec::new(), ..frame() }),
            ("screen's scale", Frame { pixels_per_point: 1.0, ..frame() }),
            ("shading", Frame { mode: GpuMode::MaterialPreview, ..frame() }),
            ("exposure", Frame { exposure: 1.1, ..frame() }),
            ("edges", Frame { model_edges: true, ..frame() }),
            ("checker", Frame { checker: None, ..frame() }),
            ("checker's picture", Frame { checker: Some(checker(8, None)), ..frame() }),
            ("checker's UV set", Frame { checker: Some(checker(7, Some((1, Arc::new(Vec::new()))))), ..frame() }),
        ];
        for (what, other) in others {
            assert!(first != Shown::of(&other, &info(whole, whole)), "another {what} is the same frame");
        }
        let smaller = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(300.0, 180.0));
        assert!(first != Shown::of(&frame(), &info(smaller, whole)), "another size is the same frame");
        assert!(first != Shown::of(&frame(), &info(whole, smaller)), "another cut is the same frame");
        let mut accent = first.clone();
        accent.accent = egui::Color32::from_rgb(1, 2, 3);
        assert!(first != accent, "another accent is the same frame");
    }

    /// The Solid view places a material as the renderers do: the matrix it
    /// hands the shader, read column by column as GLSL reads a mat3, takes a
    /// point of the part where `Placement::to_material` takes it, and a
    /// material's placement reaches what the Solid view draws it with.
    #[test]
    fn the_solid_view_places_a_material_as_the_renderers_do() {
        use tequila_core::math::vec3;
        use tequila_materials::placement::Placement;
        let placement = Placement { offset: vec3(0.01, -0.02, 0.005), turn: vec3(15.0, -40.0, 70.0), scale: 2.5 };
        let c = place_columns(&placement);
        for q in [vec3(0.1, 0.2, 0.3), vec3(-0.05, 0.0, 0.4)] {
            let d = q - placement.offset;
            let glsl = vec3(c[0], c[1], c[2]) * d.x + vec3(c[3], c[4], c[5]) * d.y + vec3(c[6], c[7], c[8]) * d.z;
            assert!((glsl - placement.to_material(q)).length() < 1e-6, "{glsl:?} != {:?}", placement.to_material(q));
        }

        let mut graph = tequila_materials::graph::MaterialGraph::from_material(tequila_materials::material_type::MaterialType::Plastic.defaults());
        graph.placement = placement;
        let program = graph.compile().expect("compiles");
        let scene = SceneSnapshot::new(
            Vec::new(),
            Vec::new(),
            vec![graph.material().clone()],
            Arc::new(tequila_render_core::environment::Environment::uniform(Spectrum::splat(0.5))),
        )
        .with_programs(vec![Some(Arc::new(program))], Arc::new(tequila_render_core::shade::TextureTable::new()));
        assert_eq!(SolidMaterial::of(&scene, 0).placement, Some(placement));
    }

    /// Material Preview's environment: a uniform sky gives a uniform map,
    /// and irradiance pi times its radiance from every direction, as a
    /// Lambertian surface under it receives.
    #[test]
    fn a_uniform_sky_lights_evenly() {
        let environment = tequila_render_core::environment::Environment::uniform(Spectrum::splat(0.5));
        let map = environment_map(&environment);
        assert!(map.radiance.iter().all(|v| (v - 0.5).abs() < 1e-4));
        // The irradiance as the shader sums it, at a few normals.
        for n in [Vec3::Y, -Vec3::Y, tequila_core::math::vec3(0.6, 0.0, 0.8)] {
            let c = |i: usize| map.irradiance[i * 3];
            let e = c(0) * 0.886227
                + c(1) * 1.023328 * n.y
                + c(2) * 1.023328 * n.z
                + c(3) * 1.023328 * n.x
                + c(4) * 0.858086 * n.x * n.y
                + c(5) * 0.858086 * n.y * n.z
                + c(6) * 0.247708 * (3.0 * n.z * n.z - 1.0)
                + c(7) * 0.858086 * n.x * n.z
                + c(8) * 0.429043 * (n.x * n.x - n.y * n.y);
            assert!((e - std::f32::consts::PI * 0.5).abs() < 0.02, "irradiance {e} at {n:?}");
        }
    }

    /// The texel directions round-trip through the shader's projection.
    #[test]
    fn environment_texels_look_where_the_shader_reads() {
        for (u, v) in [(0.1f32, 0.3f32), (0.5, 0.5), (0.9, 0.8)] {
            let d = texel_direction(u, v);
            let back_u = d.x.atan2(d.z) / std::f32::consts::TAU + 0.5;
            let back_v = d.y.clamp(-1.0, 1.0).acos() / std::f32::consts::PI;
            assert!((back_u - u).abs() < 1e-4 && (back_v - v).abs() < 1e-4, "{u},{v} came back {back_u},{back_v}");
        }
    }

    /// Each edge of an indexed mesh once; a faceted one's from each triangle.
    #[test]
    fn edges_are_counted_once() {
        let quad = Mesh::new(
            vec![Vec3::ZERO, tequila_core::math::vec3(1.0, 0.0, 0.0), tequila_core::math::vec3(1.0, 1.0, 0.0), tequila_core::math::vec3(0.0, 1.0, 0.0)],
            vec![0, 1, 2, 0, 2, 3],
        );
        assert_eq!(edge_indices(&quad, 4, true).len() / 2, 5, "four sides and the diagonal");
        assert_eq!(edge_indices(&quad, 6, false).len() / 2, 6);
    }

    /// A medium whose Density a Volume Map drives reaches the Solid view
    /// with its grid, so the view can march it, and with the extinction and
    /// colour of the medium at density 1.
    #[test]
    fn a_volume_map_reaches_the_solid_view() {
        use tequila_materials::graph::{MaterialGraph, Node, NodeKind as Kind, Socket, TextureId};
        use tequila_materials::material_type::MaterialType;
        let grid = Arc::new(tequila_texture::volume::VolumeGrid::new(
            "density".into(),
            vec![1.0; 8],
            [2, 2, 2],
            Vec3::ZERO,
            Vec3::splat(0.5),
        ));
        let mut table = tequila_render_core::shade::TextureTable::new();
        table.insert_volume(TextureId(3), grid.clone());
        let medium = MaterialType::ScatteringMedium.defaults();
        let mut graph = MaterialGraph::from_material(medium.clone());
        let map = graph.add_node(Node::new(Kind::VolumeMap { volume: TextureId(3) }));
        let output = graph.output();
        graph.connect(map, output, Socket::Param(Param::VolumeDensity));
        let scene = SceneSnapshot::new(
            Vec::new(),
            Vec::new(),
            vec![medium],
            Arc::new(tequila_render_core::environment::Environment::uniform(tequila_core::spectrum::Spectrum::ONE)),
        )
        .with_programs(vec![Some(Arc::new(graph.compile().unwrap()))], Arc::new(table));
        let solid = SolidMaterial::of(&scene, 0);
        assert!(solid.volume.as_ref().is_some_and(|g| Arc::ptr_eq(g, &grid)), "the grid did not reach the Solid view");
        assert!(solid.volume_extinction > 0.0 && solid.volume_albedo.luminance() > 0.5);
    }

    /// The GPU's UV arithmetic is the CPU mapping's, for every option, turned
    /// as glTF turns a texture or as a whole.
    #[test]
    fn uv_transforms_match_the_cpu_mapping() {
        use tequila_texture::projection::SurfacePoint;
        for rigid in [false, true] {
        let mapping = Mapping {
            scale: tequila_core::math::vec3(2.0, 3.0, 1.0),
            offset: tequila_core::math::Vec2 { x: 0.25, y: -0.5 },
            rotation: 0.125,
            pivot: tequila_core::math::Vec2 { x: 0.5, y: 0.5 },
            flip_u: true,
            rigid,
            ..Default::default()
        };
        let transform = UvTransform::of(&mapping).expect("a UV mapping");
        for (u, v) in [(0.1f32, 0.2f32), (0.9, 0.7), (0.5, 0.5)] {
            let point = SurfacePoint {
                position: Vec3::ZERO,
                normal: Vec3::Z,
                uv: tequila_core::math::Vec2 { x: u, y: v },
                footprint: 0.0,
                scale: 1.0,
                uv_footprint: None,
                curvature: 0.0,
                occlusion: 0.0,
                vertex_color: tequila_core::spectrum::Spectrum::ONE,
                world: Default::default(),
            };
            let cpu = mapping.project(&point)[0].coords;
            let gpu = transform.apply(u, v);
            assert!((cpu.u - gpu.0).abs() < 1e-5 && (cpu.v - gpu.1).abs() < 1e-5, "({u},{v}) rigid {rigid}: cpu {:?} gpu {gpu:?}", (cpu.u, cpu.v));
        }
        }
    }

    #[test]
    fn only_first_set_uv_mappings_reach_the_gpu() {
        assert!(UvTransform::of(&Mapping { uv_set: 1, ..Default::default() }).is_none());
        assert!(UvTransform::of(&Mapping { projection: UvProjection::TriPlanar, ..Default::default() }).is_none());
    }

    /// A faceted mesh is split per triangle with its face normal; a smooth
    /// one keeps its vertices and indices.
    /// A box of the given size standing on the ground at `x`, with a floor.
    fn standing(size: Vec3, x: f32, lift: f32) -> SceneSnapshot {
        use tequila_core::ids::{InstanceId, MaterialId, MeshId};
        use tequila_render_core::scene::{Instance, ShadowCatcher};
        use tequila_core::math::{vec3, Transform};
        let cube = Mesh::new(
            vec![vec3(-0.5, 0.0, -0.5), vec3(0.5, 0.0, -0.5), vec3(0.5, 1.0, 0.5), vec3(-0.5, 1.0, 0.5)],
            vec![0, 1, 2, 0, 2, 3],
        );
        let floor = Mesh::new(vec![vec3(-50.0, 0.0, -50.0), vec3(50.0, 0.0, -50.0), vec3(50.0, 0.0, 50.0)], vec![0, 1, 2]);
        let place = Transform::from_matrix(Mat4::translation(vec3(x, lift, 0.0)) * Mat4::scale(size)).unwrap();
        SceneSnapshot::new(
            vec![Arc::new(cube), Arc::new(floor)],
            vec![
                Instance::new(InstanceId(0), MeshId(0), MaterialId(0)).with_transform(place),
                Instance::new(InstanceId(1), MeshId(1), MaterialId(0)).with_shadow_catcher(ShadowCatcher::default()),
            ],
            vec![tequila_render_core::material::Material::diffuse(Spectrum::splat(0.5))],
            Arc::new(tequila_render_core::environment::Environment::uniform(Spectrum::ONE)),
        )
    }

    /// One part with `lights` on it.
    fn lit_by(lights: Vec<tequila_render_core::light::Light>) -> SceneSnapshot {
        standing(Vec3::ONE, 0.0, 0.0).with_lights(Arc::new(tequila_render_core::light::LightSet::new(lights)))
    }

    fn bulb(at: Vec3, intensity: f32) -> tequila_render_core::light::Light {
        use tequila_render_core::light::{Light, LightKind, PointLight};
        Light::new(LightKind::Point(PointLight { position: at, intensity: Spectrum::splat(intensity), radius: 0.0 }))
    }

    /// Material Preview has the lights that light something, and each part
    /// those that light it: none turned off or at zero, none kept from the
    /// part, and none for a lamp's stand-in, which only glows.
    #[test]
    fn the_material_preview_has_the_lights_that_are_on() {
        use tequila_render_core::light::{Light, LightLinks, Visibility};
        let at = tequila_core::math::vec3(0.0, 3.0, 2.0);
        let on = bulb(at, 10.0);
        let matte_only = on.clone().with_visibility(Visibility { specular: false, ..Visibility::default() });
        let mut scene = lit_by(vec![
            Light { enabled: false, ..on.clone() },
            on.clone(),
            bulb(at, 0.0),
            on.clone().with_visibility(Visibility { diffuse: false, specular: false, ..Visibility::default() }),
            Light { links: LightLinks::AllBut(Arc::new([1])), ..matte_only },
        ]);
        let lights = PreviewLights::of(&scene);
        assert_eq!(lights.count(), 2);
        assert_eq!(lights.masks, [0b11, 0b01], "the floor is kept from the second");
        // What each shows in: matte and gloss, then matte alone.
        assert_eq!((lights.lights[15], lights.lights[LIGHT_FLOATS + 15]), (3.0, 1.0));
        assert_eq!(lights.lights[..3], [at.x, at.y, at.z]);

        scene.instances[0].light_proxy = true;
        assert_eq!(PreviewLights::of(&scene).masks, [0, 0b01]);
        assert_eq!(PreviewLights::of(&standing(Vec3::ONE, 0.0, 0.0)).count(), 0);
    }

    /// With more lights than the shader has room for, those that bring the
    /// product the most light stay, in the scene's own order.
    #[test]
    fn the_material_preview_keeps_the_lights_that_matter_most() {
        let far = tequila_core::math::vec3(0.0, 60.0, 0.0);
        let near = tequila_core::math::vec3(0.0, 2.0, 1.0);
        let mut lights = vec![bulb(far, 20.0); 2 * MAX_LIGHTS];
        for (i, light) in lights.iter_mut().enumerate().skip(MAX_LIGHTS + 4) {
            *light = bulb(near, 1.0 + i as f32);
        }
        let kept = PreviewLights::of(&lit_by(lights));
        assert_eq!(kept.count(), MAX_LIGHTS);
        let brightness: Vec<f32> = kept.lights.chunks(LIGHT_FLOATS).map(|light| light[12]).collect();
        let near_ones: Vec<f32> = (MAX_LIGHTS + 4..2 * MAX_LIGHTS).map(|i| 1.0 + i as f32).collect();
        assert!(brightness.ends_with(&near_ones), "{brightness:?}");
        assert_eq!(kept.masks, [u32::MAX >> (32 - MAX_LIGHTS); 2]);
    }

    /// A measured fitting's beam reaches the shader as it was measured, and
    /// one more than there is room for shines every way alike.
    #[test]
    fn a_measured_fitting_keeps_its_beam_in_the_material_preview() {
        use tequila_render_core::{ies::IesProfile, light::{IesLight, Light, LightKind}};
        let fitting = || {
            let measured = "IESNA:LM-63-2002\nTILT=NONE\n1 -1 1 3 1 1 2 0 0 0\n1 1 100\n0 45 90\n0\n100 50 0\n";
            let profile = Arc::new(IesProfile::parse(measured).unwrap());
            Light::new(LightKind::Ies(IesLight { position: Vec3::Y * 3.0, direction: Vec3::Y * -1.0, right: Vec3::X, intensity: Spectrum::ONE, profile }))
        };
        let shared = fitting();
        let mut lights = vec![shared.clone(), shared];
        lights.extend((0..MAX_WEBS).map(|_| fitting()));
        let lights = PreviewLights::of(&lit_by(lights));
        let kinds: Vec<f32> = lights.lights.chunks(LIGHT_FLOATS).map(|light| light[3]).collect();
        assert_eq!(kinds, [5.0, 5.0, 5.0, 5.0, 5.0, 2.0], "the two alike share a table, and the last has none");
        assert_eq!(lights.webs.len(), MAX_WEBS * WEB_ANGLES);
        let beam = &lights.webs[..WEB_ANGLES];
        assert!(beam[0] > 0.0 && beam.windows(2).all(|pair| pair[1] <= pair[0]) && beam[WEB_ANGLES - 1] == 0.0, "{beam:?}");
    }

    /// The shadow lies under the model, on the floor's surface, sized by the
    /// model and not by the floor.
    #[test]
    fn the_ground_shadow_lies_under_the_model() {
        let f = shadow_footprint(&standing(Vec3::splat(2.0), 3.0, 0.0)).expect("a model on a floor");
        assert!((f.centre.0 - 3.0).abs() < 1e-5 && f.centre.1.abs() < 1e-5, "under the model: {f:?}");
        assert!(f.plane.abs() < 1e-6, "on the floor's surface");
        assert!(f.half > 1.0 && f.half < 5.0, "the model's size, with room to blur, not the floor's: {}", f.half);
        assert!(f.strength > 0.0 && f.falloff > 0.0);
        assert!(f.contact_falloff < f.falloff && f.contact_strength > f.strength, "contact is tighter and darker");
        assert!(f.skew.0.abs() < 0.02 && f.skew.1.abs() < 0.02, "an even sky casts straight down: {:?}", f.skew);
    }

    /// No floor, no shadow; none on a floor kept only for its reflection
    /// (Catch shadows unticked); and none from a model too far above the
    /// floor to darken it.
    #[test]
    fn no_floor_or_a_high_model_casts_no_ground_shadow() {
        let mut scene = standing(Vec3::splat(1.0), 0.0, 0.0);
        assert!(shadow_footprint(&scene).is_some());
        scene.instances[1].shadow_catcher = Some(tequila_render_core::scene::ShadowCatcher { shadows: false, reflections: 0.5, ..Default::default() });
        assert!(shadow_footprint(&scene).is_none(), "a floor that catches no shadow");
        scene.instances.truncate(1);
        assert!(shadow_footprint(&scene).is_none(), "nothing to catch it");
        assert!(shadow_footprint(&standing(Vec3::splat(1.0), 0.0, 5.0)).is_none(), "five heights up");
    }

    /// A model's meshes are laid out side by side in runs the card's memory
    /// can follow: every one once, in order, and as it is laid out alone.
    #[test]
    fn meshes_laid_out_side_by_side_are_what_they_are_alone() {
        use tequila_core::math::vec3;
        let strip = |n: usize| {
            let positions = (0..n + 2).map(|i| vec3(i as f32, (i % 2) as f32, 0.1 * n as f32)).collect();
            let mut mesh = Mesh::new(positions, (0..n as u32).flat_map(|i| [i, i + 1, i + 2]).collect());
            if n % 3 != 0 {
                mesh.normals = vec![Vec3::Z; n + 2];
            }
            Arc::new(mesh)
        };
        let meshes: Vec<_> = (0..40).map(|i| strip(1 + i * 137)).collect();
        let meshes: Vec<_> = meshes.iter().collect();
        assert!(meshes.iter().map(|m| m.triangle_count()).sum::<usize>() > SIDE_BY_SIDE_TRIANGLES);
        let together = mesh_data_of(&meshes);
        assert_eq!(together.len(), meshes.len());
        for (mesh, data) in meshes.iter().zip(&together) {
            let alone = mesh_data(mesh);
            assert_eq!(data.vertices, alone.vertices);
            assert_eq!(data.indices, alone.indices);
            assert_eq!(data.edges, alone.edges);
            // The same lines, in no order: creases are found in a hash set.
            let lines = |data: &MeshData| {
                let mut lines: Vec<[u32; 6]> = data.lines.chunks_exact(6).map(|l| std::array::from_fn(|i| l[i].to_bits())).collect();
                lines.sort_unstable();
                lines
            };
            assert_eq!(lines(data), lines(&alone));
            assert_eq!(data.bounds, alone.bounds);
            assert_eq!(data.count(), mesh.triangle_count() * 3);
        }

        assert!(batches(&[]).is_empty());
        let million = strip(1_500_000);
        let small = strip(1);
        let model = [&small, &million, &million, &small, &million, &million, &million];
        let runs = batches(&model);
        assert_eq!(runs.iter().map(|run| run.len()).collect::<Vec<_>>(), [4, 2, 1]);
        assert!(runs.concat().iter().zip(&model).all(|(a, b)| Arc::ptr_eq(a, b)), "a mesh was left out or moved");
    }

    #[test]
    fn meshes_become_vertex_data() {
        let mut mesh = Mesh::new(vec![Vec3::ZERO, Vec3::X, Vec3::Y], vec![0, 1, 2]);
        let (data, indices) = vertex_data(&mesh);
        assert!(indices.is_none());
        assert_eq!(data.len(), 3 * VERTEX_FLOATS);
        assert_eq!(&data[3..6], &[0.0, 0.0, 1.0], "the face normal of a counter-clockwise triangle in XY");
        assert_eq!(&data[8..12], &[0.0; 4], "no tangents, so the shader falls back to derivatives");
        mesh.normals = vec![Vec3::Z; 3];
        let (data, indices) = vertex_data(&mesh);
        assert_eq!(indices.unwrap(), vec![0, 1, 2]);
        assert_eq!(data.len(), 3 * VERTEX_FLOATS);
        let mesh = mesh.with_tangents(vec![tequila_core::math::vec4(1.0, 0.0, 0.0, -1.0); 3]);
        let (data, _) = vertex_data(&mesh);
        assert_eq!(&data[VERTEX_FLOATS + 8..VERTEX_FLOATS + 12], &[1.0, 0.0, 0.0, -1.0], "the second vertex's tangent");
    }

    #[test]
    fn a_perspective_projection_puts_the_target_in_the_middle() {
        let camera = Camera::look_at(tequila_core::math::vec3(0.0, 0.0, 5.0), Vec3::ZERO, Vec3::Y);
        let (projection, orthographic) = projection(&camera, 16.0 / 9.0, 0.1, 100.0).unwrap();
        assert!(!orthographic);
        let view = camera.camera_to_world.inverse().unwrap();
        let clip = projection * view;
        let m = clip.m;
        let (x, y, w) = (m[0][3], m[1][3], m[3][3]);
        assert!((x / w).abs() < 1e-5 && (y / w).abs() < 1e-5, "the origin is at the centre of the frame");
        let z = m[2][3] / w;
        assert!((-1.0..=1.0).contains(&z), "and inside the depth range: {z}");
    }

    /// The Quest 3's materials: base colour from one texture, roughness and
    /// metalness from channels of a packed one — all reach the GPU.
    #[test]
    #[ignore]
    fn the_quest_materials_are_understood() {
        let path = std::env::var("TEQUILA_BENCH_SCENE").expect("set TEQUILA_BENCH_SCENE");
        let loaded = tequila_format::load(std::path::Path::new(&path)).unwrap();
        let project = crate::project::Project::with_document(loaded.document, Arc::new(tequila_scene::demo::studio_environment()));
        let scene = project.scene();
        let textured: Vec<SolidMaterial> = (0..scene.materials.len())
            .map(|i| SolidMaterial::of(&scene, i))
            .filter(|m| m.base_color_source != Source::Constant)
            .collect();
        assert!(!textured.is_empty());
        for material in textured {
            assert!(matches!(material.metalness_source, Source::Texture { channel: Some(2), .. }));
            assert!(matches!(material.roughness_source, Source::Texture { channel: Some(1), .. }));
            assert!(matches!(material.normal_source, Source::Texture { channel: None, .. }), "the normal map was not picked up");
        }
    }

    /// A normal map wired into Bump reaches the Solid view; a height through
    /// a Bump node does not, since drawing one means evaluating the graph
    /// either side of every pixel.
    #[test]
    fn normal_maps_reach_the_solid_view_and_heights_do_not() {
        use tequila_materials::graph::{MaterialGraph, Node, NodeKind as Kind, Socket, TextureId, Value};
        use tequila_materials::material_type::MaterialType;
        use tequila_texture::image::{ColorSpace, Image};
        use tequila_texture::projection::Mapping;
        use tequila_texture::texture::{MapRole, Texture};

        let scene_with = |role: MapRole, through_bump_node: bool| {
            let image = Image { width: 2, height: 2, channels: 3, data: [0.5, 0.5, 1.0].repeat(4), color_space: ColorSpace::Raw };
            let mut table = tequila_render_core::shade::TextureTable::new();
            table.insert(TextureId(0), Arc::new(Texture::from_linear(image, role, Mapping::default())));
            let mut graph = MaterialGraph::from_material(MaterialType::Plastic.defaults());
            let map = graph.add_node(Node::new(Kind::ImageTexture { texture: TextureId(0), fallback: Value::Float(0.0) }));
            let output = graph.output();
            if through_bump_node {
                let bump = graph.add_node(Node::new(Kind::Bump { depth: 0.001 }));
                graph.connect(map, bump, Socket::Input(0));
                graph.connect(bump, output, Socket::Param(Param::Bump));
            } else {
                graph.connect(map, output, Socket::Param(Param::Bump));
            }
            let program = graph.compile().unwrap();
            SceneSnapshot::new(
                Vec::new(),
                Vec::new(),
                vec![tequila_render_core::material::Material::default()],
                Arc::new(tequila_render_core::environment::Environment::uniform(tequila_core::spectrum::Spectrum::ONE)),
            )
            .with_programs(vec![Some(Arc::new(program))], Arc::new(table))
        };
        let normal = SolidMaterial::of(&scene_with(MapRole::Normal, false), 0);
        assert!(matches!(normal.normal_source, Source::Texture { channel: None, .. }));
        let height = SolidMaterial::of(&scene_with(MapRole::Height, true), 0);
        assert_eq!(height.normal_source, Source::Constant);
    }

    /// A screen's picture, wired into the emission colour, reaches the Solid
    /// view with its own mapping, its tint and its luminance, rather than as
    /// the flat colour under it; and is lit there no brighter than it is, so
    /// a bright screen can be read. A plain glow is the constant it was, and
    /// so are a picture at no luminance and one channel of a picture.
    #[test]
    fn a_picture_that_glows_reaches_the_solid_view() {
        use tequila_materials::graph::{MaterialGraph, Node, NodeKind as Kind, Socket, TextureId};
        use tequila_materials::material_type::MaterialType;
        use tequila_texture::image::{ColorSpace, Image};

        let under = Spectrum::from_linear_srgb(tequila_core::math::vec3(0.0, 0.02, 0.03));
        let tint = Spectrum::from_linear_srgb(tequila_core::math::vec3(0.8, 0.6, 0.4));
        let image = Image { width: 2, height: 2, channels: 3, data: [0.1, 0.5, 0.9].repeat(4), color_space: ColorSpace::Raw };
        let mapping = Mapping { scale: tequila_core::math::vec3(2.0, 3.0, 1.0), flip_v: true, wrap_u: Wrap::Clamp, ..Default::default() };
        let picture = Arc::new(Texture::from_linear(image, MapRole::Color, Mapping::default()));
        enum Wired {
            Nothing,
            Picture,
            Tinted,
            OneChannel,
        }
        let solid = |luminance: f32, wired: Wired| {
            let material = tequila_render_core::material::Material {
                emission_color: under,
                emission_luminance: luminance,
                ..MaterialType::Plastic.defaults()
            };
            let mut table = tequila_render_core::shade::TextureTable::new();
            table.insert(TextureId(0), picture.clone());
            let mut graph = MaterialGraph::from_material(material.clone());
            let output = graph.output();
            let map = graph.add_node(Node::new(Kind::ImageTexture { texture: TextureId(0), fallback: Value::Color(Spectrum::ONE) }));
            let placed = graph.add_node(Node::new(Kind::Mapping2d { mapping }));
            graph.connect(placed, map, Socket::Input(0));
            let driver = match wired {
                Wired::Nothing => None,
                Wired::Picture => Some(map),
                Wired::Tinted => {
                    let factor = graph.add_node(Node::new(Kind::Constant(Value::Color(tint))));
                    let tinted = graph.add_node(Node::new(Kind::Multiply));
                    graph.connect(map, tinted, Socket::Input(0));
                    graph.connect(factor, tinted, Socket::Input(1));
                    Some(tinted)
                }
                Wired::OneChannel => {
                    let green = graph.add_node(Node::new(Kind::Channel { channel: Channel::Green }));
                    graph.connect(map, green, Socket::Input(0));
                    Some(green)
                }
            };
            if let Some(driver) = driver {
                graph.connect(driver, output, Socket::Param(Param::EmissionColor));
            }
            let scene = SceneSnapshot::new(
                Vec::new(),
                Vec::new(),
                vec![material],
                Arc::new(tequila_render_core::environment::Environment::uniform(Spectrum::ONE)),
            )
            .with_programs(vec![Some(Arc::new(graph.compile().unwrap()))], Arc::new(table));
            SolidMaterial::of(&scene, 0)
        };
        let near = |a: [f32; 3], b: [f32; 3]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-6);

        for (wired, factor) in [(Wired::Picture, [1.0; 3]), (Wired::Tinted, rgb(tint))] {
            let screen = solid(12.0, wired);
            match &screen.emission_source {
                Source::Texture { texture, channel: None, uv, scale } => {
                    assert!(Arc::ptr_eq(texture, &picture), "another picture");
                    assert_eq!(Some(*uv), UvTransform::of(&mapping), "mapped as the material maps it");
                    assert!(near(*scale, factor), "tinted {scale:?}, not {factor:?}");
                }
                other => panic!("the screen's picture is drawn as {other:?}"),
            }
            assert_eq!(screen.emission_luminance, 12.0);
        }

        for (luminance, wired) in [(12.0, Wired::Nothing), (0.0, Wired::Picture), (12.0, Wired::OneChannel)] {
            let plain = solid(luminance, wired);
            assert_eq!(plain.emission_source, Source::Constant);
            assert!(near(rgb(plain.emission), rgb(under * luminance)), "the flat glow is {:?}", plain.emission);
        }

        // In Solid a bright screen is as bright as its picture, a dim one as
        // dim as it is, and a strength written as the tint is held to the
        // same with its hue kept. Material Preview has them all as they are.
        let screen = solid(12.0, Wired::Picture);
        let lit = |tint: [f32; 3], luminance: f32, mode: GpuMode| {
            let mut screen = screen.clone();
            let Source::Texture { scale, .. } = &mut screen.emission_source else { panic!("no picture") };
            *scale = tint;
            screen.emission_luminance = luminance;
            screen.glow(mode)
        };
        assert!(near(lit([1.0; 3], 12.0, GpuMode::Solid), [1.0; 3]));
        assert!(near(lit([0.8, 0.6, 0.4], 1.8, GpuMode::Solid), [0.8, 0.6, 0.4]));
        assert!(near(lit([1.0; 3], 0.25, GpuMode::Solid), [0.25; 3]));
        assert!(near(lit([4.0, 2.0, 1.0], 1.0, GpuMode::Solid), [1.0, 0.5, 0.25]));
        assert!(near(lit([0.5, 1.0, 0.25], 12.0, GpuMode::MaterialPreview), [6.0, 12.0, 3.0]));
    }

    /// The surface shader reads no more textures at once than OpenGL 3.3
    /// promises a fragment shader, and a Mac gives no more: with another it
    /// would not link there, and Solid would be traced.
    #[test]
    fn the_surface_shader_keeps_to_sixteen_textures() {
        let samplers = SURFACE_FRAGMENT.lines().filter(|l| l.starts_with("uniform sampler")).count();
        assert!((MAX_LABELS + 1..=16).contains(&samplers), "{samplers} textures");
    }

    /// A map times a constant - glTF's factor beside its map, as the
    /// importer wires it - is drawn from the map with the factor applied,
    /// not as a flat colour: a tinted base colour picture, and a roughness
    /// channel at half strength.
    #[test]
    fn a_map_times_its_factor_reaches_the_solid_view_with_the_factor() {
        use tequila_materials::graph::{MaterialGraph, Node, NodeKind as Kind, Socket, TextureId};
        use tequila_materials::material_type::MaterialType;
        use tequila_texture::image::{ColorSpace, Image};
        use tequila_texture::projection::Mapping;
        use tequila_texture::texture::{MapRole, Texture};

        let image = Image { width: 2, height: 2, channels: 3, data: [0.5, 0.5, 0.5].repeat(4), color_space: ColorSpace::Raw };
        let mut table = tequila_render_core::shade::TextureTable::new();
        table.insert(TextureId(0), Arc::new(Texture::from_linear(image, MapRole::Color, Mapping::default())));
        let tint = Spectrum::from_linear_srgb(tequila_core::math::vec3(0.8, 0.3, 0.1));

        let mut graph = MaterialGraph::from_material(MaterialType::Plastic.defaults());
        let output = graph.output();
        let picture = graph.add_node(Node::new(Kind::ImageTexture { texture: TextureId(0), fallback: Value::Color(Spectrum::ONE) }));
        let factor = graph.add_node(Node::new(Kind::Constant(Value::Color(tint))));
        let tinted = graph.add_node(Node::new(Kind::Multiply));
        graph.connect(picture, tinted, Socket::Input(0));
        graph.connect(factor, tinted, Socket::Input(1));
        graph.connect(tinted, output, Socket::Param(Param::BaseColor));
        let packed = graph.add_node(Node::new(Kind::ImageTexture { texture: TextureId(0), fallback: Value::Float(1.0) }));
        let green = graph.add_node(Node::new(Kind::Channel { channel: Channel::Green }));
        let half = graph.add_node(Node::new(Kind::Constant(Value::Float(0.5))));
        let scaled = graph.add_node(Node::new(Kind::Multiply));
        graph.connect(packed, green, Socket::Input(0));
        // The constant first, as a graph drawn by hand may wire it.
        graph.connect(half, scaled, Socket::Input(0));
        graph.connect(green, scaled, Socket::Input(1));
        graph.connect(scaled, output, Socket::Param(Param::SpecularRoughness));
        let program = graph.compile().unwrap();

        let scene = SceneSnapshot::new(
            Vec::new(),
            Vec::new(),
            vec![tequila_render_core::material::Material::default()],
            Arc::new(tequila_render_core::environment::Environment::uniform(Spectrum::ONE)),
        )
        .with_programs(vec![Some(Arc::new(program.clone()))], Arc::new(table));
        let material = SolidMaterial::of(&scene, 0);
        match &material.base_color_source {
            Source::Texture { channel: None, scale, .. } => {
                let want = rgb(tint);
                assert!(scale.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-6), "the tint is {scale:?}, not {want:?}");
            }
            other => panic!("the tinted base colour map is drawn as {other:?}"),
        }
        assert!(
            matches!(material.roughness_source, Source::Texture { channel: Some(1), scale: [s, _, _], .. } if (s - 0.5).abs() < 1e-6),
            "the half-strength roughness channel is drawn as {:?}",
            material.roughness_source
        );
        // And the generated material leaves both to the texture path, rather
        // than writing the images as their fallbacks.
        if let Some(generated) = crate::procedural_gpu::generate(&program) {
            assert!(!generated.base && !generated.rough, "the procedural path took a map over");
        }
    }
}

/// Whether a Mac's graphics card is what draws, asked of a real OpenGL with
/// no window. They are run by hand, on the Mac that is to draw it, after any
/// change to the surface shader:
/// `cargo test -p tequila-app mac_card_tests -- --ignored --nocapture`.
#[cfg(all(test, target_os = "macos"))]
mod mac_card_tests {
    use super::*;
    use std::ffi::c_void;

    #[link(name = "OpenGL", kind = "framework")]
    extern "C" {
        fn CGLChoosePixelFormat(attributes: *const i32, format: *mut *mut c_void, count: *mut i32) -> i32;
        fn CGLDestroyPixelFormat(format: *mut c_void) -> i32;
        fn CGLCreateContext(format: *mut c_void, share: *mut c_void, context: *mut *mut c_void) -> i32;
        fn CGLDestroyContext(context: *mut c_void) -> i32;
        fn CGLSetCurrentContext(context: *mut c_void) -> i32;
    }

    /// This thread's OpenGL, drawing into a picture of its own.
    struct Offscreen {
        gl: glow::Context,
        context: *mut c_void,
    }

    const SIDE: u32 = 64;

    impl Offscreen {
        /// On the graphics card, or on the renderer macOS falls back to.
        fn new(on_card: bool) -> Offscreen {
            Offscreen::sized(on_card, SIDE)
        }

        fn sized(on_card: bool, side: u32) -> Offscreen {
            const PROFILE: [i32; 2] = [99, 0x3200];
            const COLOUR_AND_DEPTH: [i32; 4] = [8, 24, 12, 24];
            const ACCELERATED: i32 = 73;
            const RENDERER: i32 = 70;
            const SOFTWARE: i32 = 0x0002_0400;
            let mut attributes = [PROFILE.as_slice(), &COLOUR_AND_DEPTH].concat();
            attributes.extend_from_slice(if on_card { &[ACCELERATED] } else { &[RENDERER, SOFTWARE] });
            attributes.push(0);
            unsafe {
                let (mut format, mut count, mut context) = (std::ptr::null_mut(), 0, std::ptr::null_mut());
                assert_eq!(CGLChoosePixelFormat(attributes.as_ptr(), &mut format, &mut count), 0);
                assert!(!format.is_null(), "this Mac has no such OpenGL");
                assert_eq!(CGLCreateContext(format, std::ptr::null_mut(), &mut context), 0);
                CGLDestroyPixelFormat(format);
                assert_eq!(CGLSetCurrentContext(context), 0);
                let library = libloading::Library::new("/System/Library/Frameworks/OpenGL.framework/OpenGL").unwrap();
                let gl = glow::Context::from_loader_function(|name| library.get::<*const c_void>(name.as_bytes()).map_or(std::ptr::null(), |f| *f));
                let side = side as i32;
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(gl.create_framebuffer().unwrap()));
                for (format, attachment) in [(glow::RGBA8, glow::COLOR_ATTACHMENT0), (glow::DEPTH_COMPONENT24, glow::DEPTH_ATTACHMENT)] {
                    let buffer = gl.create_renderbuffer().unwrap();
                    gl.bind_renderbuffer(glow::RENDERBUFFER, Some(buffer));
                    gl.renderbuffer_storage(glow::RENDERBUFFER, format, side, side);
                    gl.framebuffer_renderbuffer(glow::FRAMEBUFFER, attachment, glow::RENDERBUFFER, Some(buffer));
                }
                assert_eq!(gl.check_framebuffer_status(glow::FRAMEBUFFER), glow::FRAMEBUFFER_COMPLETE);
                gl.viewport(0, 0, side, side);
                Offscreen { gl, context }
            }
        }
    }

    impl Drop for Offscreen {
        fn drop(&mut self) {
            unsafe {
                CGLSetCurrentContext(std::ptr::null_mut());
                CGLDestroyContext(self.context);
            }
        }
    }

    /// The Solid view's surface shader runs on the graphics card, and the
    /// self-test says so.
    #[test]
    #[ignore = "needs a graphics card OpenGL can use, which a Mac that builds Tequila on GitHub may not have"]
    fn the_card_draws_the_solid_view() {
        let screen = Offscreen::new(true);
        assert_eq!(unsafe { surface_drawn_by_card(&screen.gl) }, Ok(Some(true)));
        let said = probe(&screen.gl);
        println!("{said}");
        assert!(said.starts_with("ok: ") && said.ends_with("drawn by the graphics card"), "{said}");
    }

    /// So does the shader each of the library's patterns gets. There are
    /// several hundred, and macOS builds one at a time for each program
    /// running: `TEQUILA_PATTERNS=2/8` draws the second eighth of them, to
    /// run the eighths side by side.
    #[test]
    #[ignore = "needs a graphics card OpenGL can use, and takes minutes in one go"]
    fn the_card_draws_every_library_pattern() {
        let share = std::env::var("TEQUILA_PATTERNS").unwrap_or("1/1".into());
        let (part, parts) = share.split_once('/').and_then(|(a, b)| Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()?))).expect("a share, as 2/8");
        assert!((1..=parts).contains(&part), "no share {share}");
        let (entries, _) = tequila_format::library::read_directory(&crate::library_tab::standard_library_path());
        // In the order of their code, which every share finds the same.
        let mut patterns = std::collections::BTreeMap::new();
        for entry in &entries {
            if let Some(generated) = crate::procedural_gpu::generate(&entry.graph.compile().expect("compiles")) {
                patterns.entry(generated.source()).or_insert(&entry.name);
            }
        }
        assert!(patterns.len() > 100, "only {} patterns to draw", patterns.len());
        let screen = Offscreen::new(true);
        let gl = &screen.gl;
        let (mut drawn, mut on_processor) = (0, Vec::new());
        for (source, name) in patterns.iter().skip(part - 1).step_by(parts) {
            unsafe {
                let program = compile(gl, SURFACE_VERTEX, &SURFACE_FRAGMENT.replace("//@MATERIAL@", source)).unwrap();
                if card_draws_with(gl, program) != Ok(Some(true)) {
                    on_processor.push(name);
                }
                gl.use_program(None);
                gl.delete_program(program);
            }
            drawn += 1;
        }
        println!("{drawn} of {} patterns, {} of them drawn on the processor", patterns.len(), on_processor.len());
        assert!(on_processor.is_empty(), "drawn on the processor: {on_processor:?}");
    }

    /// On the renderer macOS falls back to, the answer is the processor, and
    /// the self-test fails the viewport and says why.
    #[test]
    #[ignore = "starts OpenGL, which the tests of the renderers beside it may be doing too"]
    fn drawing_on_the_processor_is_noticed() {
        let screen = Offscreen::new(false);
        assert_eq!(unsafe { surface_drawn_by_card(&screen.gl) }, Ok(Some(false)));
        let said = probe(&screen.gl);
        println!("{said}");
        assert!(said.starts_with("failed: ") && said.contains(ON_PROCESSOR), "{said}");
    }

    /// A material whose pattern macOS draws on the processor is drawn with
    /// the plain shader, in the same frame and from then on. Made to happen
    /// with what crashed Apple's compiler (macOS 27, M3 Max): a brightness
    /// chosen from two by `u_mode`.
    #[test]
    #[ignore = "needs a Mac whose shader compiler crashes on the shader it is given"]
    fn a_pattern_drawn_on_the_processor_is_left_out() {
        let screen = Offscreen::new(true);
        let gl = &screen.gl;
        let (scale, used) = ("uniform vec3 u_emission_scale;", "emission = u_emission_scale * ");
        assert!(SURFACE_FRAGMENT.contains(scale) && SURFACE_FRAGMENT.contains(used), "the shader this one is made from has changed");
        let crashing = SURFACE_FRAGMENT
            .replace(scale, "uniform vec3 u_emission_scale; uniform vec3 u_emission_preview;")
            .replace(used, "emission = (u_mode == 2 ? u_emission_preview : u_emission_scale) * ");
        let crashing = unsafe { compile(gl, SURFACE_VERTEX, &crashing) }.expect("OpenGL finds nothing wrong with it");
        if unsafe { card_draws_with(gl, crashing) } != Ok(Some(false)) {
            println!("skipped: the card draws with that shader on this Mac");
            return;
        }

        // A ball on the floor, in the library's first material with a
        // pattern for its colour.
        let (entries, _) = tequila_format::library::read_directory(&crate::library_tab::standard_library_path());
        let patterned = entries
            .iter()
            .map(|entry| entry.graph.compile().expect("compiles"))
            .find(|program| crate::procedural_gpu::generate(program).is_some_and(|g| g.base))
            .expect("the library has patterns");
        let demo = tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.5);
        let programs = vec![Some(Arc::new(patterned)), None];
        let scene = Arc::new(
            SceneSnapshot::new(demo.meshes.clone(), demo.instances.clone(), demo.materials.clone(), demo.environment.clone())
                .with_programs(programs, Arc::new(tequila_render_core::shade::TextureTable::new())),
        );
        let mut gpu = Gpu::default();
        let whole = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::splat(SIDE as f32));
        let info = egui::PaintCallbackInfo { viewport: whole, clip_rect: whole, pixels_per_point: 1.0, screen_size_px: [SIDE; 2] };
        let picture = |gpu: &mut Gpu| {
            gpu.frame = Some(Frame {
                scene: scene.clone(),
                camera: Camera::look_at(tequila_core::math::vec3(0.0, 2.0, 5.0), Vec3::Y, Vec3::Y),
                selected: Vec::new(),
                pixels_per_point: 1.0,
                mode: GpuMode::Solid,
                exposure: 1.0,
                model_edges: false,
                checker: None,
                capture: false,
            });
            unsafe {
                gpu.draw(gl, &info).unwrap();
                read_back(gl, &info)
            }
        };
        let with_pattern = picture(&mut gpu);
        assert!(gpu.variants.len() == 1 && gpu.variants.values().all(|p| p.is_some()), "the pattern has a shader of its own");
        assert!(gpu.on_card.borrow().values().all(|on_card| *on_card), "{:?}", gpu.on_card);

        gpu.variants.values_mut().for_each(|p| *p = Some(crashing));
        gpu.material_programs = None;
        let fell_back = picture(&mut gpu);
        assert_eq!(gpu.on_card.borrow().get(&(crashing, Pass::Parts)), Some(&false));
        assert!(gpu.variants.values().all(|p| p.is_none()), "the pattern is left out");
        let after = picture(&mut gpu);
        assert!(fell_back == after, "the frame it fell back in is the plain shader's already");
        assert!(after != with_pattern, "the pattern is no longer drawn");
    }

    /// A frame asked for again is its picture put up, the same to the pixel
    /// as it was drawn; one that differs in anything is drawn.
    #[test]
    #[ignore = "needs a graphics card OpenGL can use, which a Mac that builds Tequila on GitHub may not have"]
    fn a_frame_asked_for_again_is_put_up_and_not_drawn() {
        let screen = Offscreen::new(true);
        let gl = &screen.gl;
        let demo = tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.5);
        let scene = Arc::new(SceneSnapshot::new(demo.meshes.clone(), demo.instances.clone(), demo.materials.clone(), demo.environment.clone()));
        let whole = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::splat(SIDE as f32));
        // The view off the corner of the window, as the panels have it.
        let view = egui::Rect::from_min_max(egui::pos2(9.0, 4.0), egui::pos2(60.0, 51.0));
        let info = egui::PaintCallbackInfo { viewport: view, clip_rect: view, pixels_per_point: 1.0, screen_size_px: [SIDE; 2] };
        let mut gpu = Gpu::default();
        let show = |gpu: &mut Gpu, scene: &Arc<SceneSnapshot>, mode: GpuMode, from: f32| {
            gpu.frame = Some(Frame {
                scene: scene.clone(),
                camera: Camera::look_at(tequila_core::math::vec3(from, 2.0, 5.0), Vec3::Y, Vec3::Y),
                selected: Vec::new(),
                pixels_per_point: 1.0,
                mode,
                exposure: 1.0,
                model_edges: true,
                checker: None,
                capture: false,
            });
            unsafe {
                // As egui leaves it for a callback, over a cleared window.
                gl.viewport(0, 0, SIDE as i32, SIDE as i32);
                gl.clear_color(1.0, 0.0, 1.0, 1.0);
                gl.clear(glow::COLOR_BUFFER_BIT | glow::DEPTH_BUFFER_BIT);
                let place = info.viewport_in_pixels();
                gl.viewport(place.left_px, place.from_bottom_px, place.width_px, place.height_px);
                gpu.show(gl, &info).unwrap();
                restore(gl);
                read_back(gl, &egui::PaintCallbackInfo { viewport: whole, clip_rect: whole, pixels_per_point: 1.0, screen_size_px: [SIDE; 2] })
            }
        };
        for mode in [GpuMode::Solid, GpuMode::MaterialPreview] {
            let drawn = show(&mut gpu, &scene, mode, 0.0);
            assert!(!gpu.kept.as_ref().is_some_and(|k| k.current), "a frame drawn once is not kept");
            assert!(drawn == show(&mut gpu, &scene, mode, 0.0), "the same frame drawn twice differs");
            assert!(gpu.kept.as_ref().is_some_and(|k| k.current) && !gpu.keep_failed, "the second is kept");
            assert!(drawn == show(&mut gpu, &scene, mode, 0.0), "the kept picture is not the one drawn");

            // Green in its place, to tell which of the two is on screen.
            let [width, height] = [view.width() as i32, view.height() as i32];
            let green = [0u8, 255, 0, 255].repeat((width * height) as usize);
            unsafe {
                gl.bind_texture(glow::TEXTURE_2D, Some(gpu.kept.as_ref().unwrap().texture));
                gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, width, height, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(&green));
                gl.bind_texture(glow::TEXTURE_2D, None);
            }
            let put_up = show(&mut gpu, &scene, mode, 0.0);
            let is_green = |x: usize, y: usize| put_up[(x, y)] == egui::Color32::from_rgb(0, 255, 0);
            assert!(is_green(9, 4) && is_green(59, 50) && !is_green(8, 4) && !is_green(60, 50), "put up in its place, and nowhere else");

            let turned = show(&mut gpu, &scene, mode, 1.0);
            assert!(turned != put_up && turned != drawn, "a turned view is drawn");
            let again = show(&mut gpu, &scene, mode, 0.0);
            assert!(again == drawn, "the picture kept is not put up for another view since");
            show(&mut gpu, &scene, mode, 0.0);
            let other = Arc::new((*scene).clone());
            show(&mut gpu, &other, mode, 0.0);
            assert!(!gpu.kept.as_ref().unwrap().current, "an edited scene is drawn");
        }
    }

    fn preview_frame(scene: &Arc<SceneSnapshot>, camera: Camera) -> Frame {
        Frame {
            scene: scene.clone(),
            camera,
            selected: Vec::new(),
            pixels_per_point: 1.0,
            mode: GpuMode::MaterialPreview,
            exposure: 1.0,
            model_edges: false,
            checker: None,
            capture: false,
        }
    }

    /// `scene` in Material Preview from `camera`, drawn whatever was drawn
    /// before it, `side` pixels square.
    fn material_preview(gl: &glow::Context, gpu: &mut Gpu, scene: &Arc<SceneSnapshot>, camera: Camera, side: u32) -> egui::ColorImage {
        let whole = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::splat(side as f32));
        let info = egui::PaintCallbackInfo { viewport: whole, clip_rect: whole, pixels_per_point: 1.0, screen_size_px: [side; 2] };
        gpu.frame = Some(preview_frame(scene, camera));
        unsafe {
            gpu.draw(gl, &info).unwrap();
            let picture = read_back(gl, &info);
            restore(gl);
            picture
        }
    }

    /// Balls in a row, a radius of one and three apart, one of each of
    /// `materials`, in the dark but for `lights`.
    fn balls(materials: &[tequila_render_core::material::Material], lights: Vec<tequila_render_core::light::Light>) -> SceneSnapshot {
        use tequila_core::ids::{InstanceId, MaterialId, MeshId};
        use tequila_core::math::{vec3, Transform};
        use tequila_render_core::scene::Instance;
        let middle = 1.5 * (materials.len() - 1) as f32;
        let parts = (0..materials.len())
            .map(|i| Instance::new(InstanceId(i as u32), MeshId(0), MaterialId(i as u32)).with_transform(Transform::translation(vec3(3.0 * i as f32 - middle, 0.0, 0.0))))
            .collect();
        let dark = Arc::new(tequila_render_core::environment::Environment::uniform(Spectrum::ZERO));
        SceneSnapshot::new(vec![Arc::new(tequila_scene::demo::uv_sphere(1.0, 128, 64))], parts, materials.to_vec(), dark)
            .with_lights(Arc::new(tequila_render_core::light::LightSet::new(lights)))
    }

    /// A panel two across at `at`, facing the origin.
    fn panel(at: Vec3, radiance: f32) -> tequila_render_core::light::AreaLight {
        let out = tequila_core::math::Onb::from_normal((-at).normalize());
        let (u, v) = (out.to_world(Vec3::X), out.to_world(Vec3::Y));
        tequila_render_core::light::AreaLight {
            position: at,
            half_u: u,
            half_v: v,
            radiance: Spectrum::splat(radiance),
            disc: false,
            two_sided: false,
            spread: std::f32::consts::PI,
            falloff: 0.0,
            fade: 0.0,
        }
    }

    /// One of each kind of light, up on the left of the origin and towards
    /// the camera, without its shadow: Material Preview has none.
    fn lamps() -> Vec<(&'static str, tequila_render_core::light::Light)> {
        use tequila_core::math::vec3;
        use tequila_render_core::light::*;
        let at = vec3(-4.0, 3.5, 4.0);
        let towards = (-at).normalize();
        // A fitting measured every five degrees, its beam narrow and round.
        let steps = (0..19).map(|i| 5.0 * i as f32);
        let list = |values: Vec<f32>| values.iter().map(f32::to_string).collect::<Vec<_>>().join(" ");
        let beam = steps.clone().map(|angle| angle.to_radians().cos().max(0.0).powi(8)).collect();
        let measured = format!("IESNA:LM-63-2002\nTILT=NONE\n1 -1 1 19 1 1 2 0 0 0\n1 1 100\n{}\n0\n{}\n", list(steps.collect()), list(beam));
        let profile = Arc::new(tequila_render_core::ies::IesProfile::parse(&measured).unwrap());
        let area = |change: &dyn Fn(&mut AreaLight)| {
            let mut made = panel(at, 10.0);
            change(&mut made);
            LightKind::Area(made)
        };
        let intensity = Spectrum::splat(100.0);
        let kinds = vec![
            ("a panel", area(&|_| {})),
            ("a round panel", area(&|panel| panel.disc = true)),
            ("a softbox", area(&|panel| (panel.falloff, panel.fade) = (0.6, 0.4))),
            ("a panel behind a grid", area(&|panel| panel.spread = 50f32.to_radians())),
            ("a wide panel close by", area(&|panel| (panel.half_u, panel.half_v, panel.radiance) = (panel.half_u * 4.0, panel.half_v * 3.0, Spectrum::splat(1.0)))),
            ("a point", LightKind::Point(PointLight { position: at, intensity, radius: 0.0 })),
            ("a bulb", LightKind::Point(PointLight { position: at, intensity, radius: 0.8 })),
            ("a spot", LightKind::Spot(SpotLight { position: at, direction: towards, intensity, inner_angle: 0.2, outer_angle: 0.6, falloff: 1.0 })),
            (
                "a measured fitting",
                LightKind::Ies(IesLight { position: at, direction: towards, right: tequila_core::math::Onb::from_normal(towards).to_world(Vec3::X), intensity, profile }),
            ),
            ("a sun", LightKind::Distant(DistantLight { direction: towards, irradiance: Spectrum::splat(2.5), half_angle: 0.005 })),
        ];
        let unshadowed = Visibility { shadow: false, ..Visibility::default() };
        kinds.into_iter().map(|(name, kind)| (name, Light::new(kind).with_visibility(unshadowed))).collect()
    }

    /// The mean level of a picture's pixels where `keep` has them, of 255.
    fn level(picture: &egui::ColorImage, keep: impl Fn(usize, usize) -> bool) -> f32 {
        let [wide, tall] = picture.size;
        let kept: Vec<f32> = (0..tall).flat_map(|y| (0..wide).map(move |x| (x, y))).filter(|&(x, y)| keep(x, y)).map(|(x, y)| picture[(x, y)].g() as f32).collect();
        kept.iter().sum::<f32>() / kept.len() as f32
    }

    /// A ball in the dark with one light: lit, more on the light's side, and
    /// dark again with the light off or kept from it.
    #[test]
    #[ignore = "needs a graphics card OpenGL can use, which a Mac that builds Tequila on GitHub may not have"]
    fn a_light_alone_lights_the_material_preview() {
        use tequila_core::math::vec3;
        use tequila_render_core::{light::LightLinks, material::Material};
        let screen = Offscreen::new(true);
        let mut gpu = Gpu::default();
        let camera = Camera::look_at(vec3(0.0, 0.0, 6.5), Vec3::ZERO, Vec3::Y);
        let side = SIDE as usize;
        let on_the_ball = |x: usize, y: usize| (x as f32 - 31.5).hypot(y as f32 - 31.5) < 11.0;
        for material in [Material::diffuse(Spectrum::splat(0.7)), Material::plastic(Spectrum::splat(0.7), 0.4)] {
            for (name, light) in lamps() {
                let mut draw = |light: &tequila_render_core::light::Light| {
                    let scene = Arc::new(balls(std::slice::from_ref(&material), vec![light.clone()]));
                    material_preview(&screen.gl, &mut gpu, &scene, camera, SIDE)
                };
                let picture = draw(&light);
                let left = level(&picture, |x, y| x < side / 2 && on_the_ball(x, y));
                let right = level(&picture, |x, y| x >= side / 2 && on_the_ball(x, y));
                assert!(left > 60.0 && left > 1.5 * right, "{name}: {left} on its side, {right} on the other");

                let off = draw(&tequila_render_core::light::Light { enabled: false, ..light.clone() });
                let kept_from_it = draw(&tequila_render_core::light::Light { links: LightLinks::AllBut(Arc::new([0])), ..light.clone() });
                assert!(level(&off, on_the_ball) < 1.0, "{name} turned off lights still");
                assert!(off == kept_from_it, "{name} lights a part it is kept from");
            }
        }
    }

    /// As bright as the render, whichever the light, on what is matte, what
    /// is glossy and what is metal. The render has its shadows left out, as
    /// the preview has.
    #[test]
    #[ignore = "needs a graphics card OpenGL can use, which a Mac that builds Tequila on GitHub may not have"]
    fn lights_are_as_bright_in_material_preview_as_in_the_render() {
        use tequila_core::math::vec3;
        use tequila_render_core::material::Material;
        let screen = Offscreen::new(true);
        let mut gpu = Gpu::default();
        let camera = Camera::look_at(vec3(0.0, 0.0, 6.5), Vec3::ZERO, Vec3::Y);
        let device = tequila_render_cpu::Device::shared().unwrap();
        // The shader's own tone curve, over the render.
        let display = |light: f32| {
            let toe = if light < 0.08 { light - 6.25 * light * light } else { 0.04 };
            let level = light - toe;
            encode_srgb8(if level < 0.76 { level } else { 1.0 - 0.24 * 0.24 / (level - 0.52) }) as f32
        };
        let metal = Material { base_metalness: 1.0, ..Material::plastic(Spectrum::splat(0.9), 0.4) };
        for (what, material) in [("matte", Material::diffuse(Spectrum::splat(0.7))), ("glossy", Material::plastic(Spectrum::splat(0.4), 0.3)), ("metal", metal)] {
            for (name, light) in lamps() {
                let scene = balls(std::slice::from_ref(&material), vec![light]);
                let preview = level(&material_preview(&screen.gl, &mut gpu, &Arc::new(scene.clone()), camera, SIDE), |_, _| true);
                let intersector = tequila_render_cpu::EmbreeIntersector::build(&device, scene).unwrap();
                let mut film = tequila_render_core::framebuffer::Framebuffer::new(SIDE as usize, SIDE as usize);
                let context = tequila_render_cpu::RenderContext { camera, config: tequila_render_core::settings::IntegratorConfig::product(), reject_fireflies: false, ..Default::default() };
                tequila_render_cpu::render_pass(&intersector, &mut film, &context, &tequila_render_core::scheduler::ProgressiveSchedule::default(), 64);
                let pixels = (0..film.height).flat_map(|y| (0..film.width).map(move |x| (x, y)));
                let render = pixels.map(|(x, y)| display(film.pixel(x, y).mean().luminance())).sum::<f32>() / (SIDE * SIDE) as f32;
                println!("{name} on {what}: {:.2}", preview / render);
                assert!((0.7..1.2).contains(&(preview / render)), "{name} on {what}: {preview} for the render's {render}");
            }
        }
    }

    /// The largest parts' depth goes down before any is shaded, and the
    /// picture is the one without that, to the pixel.
    #[test]
    #[ignore = "needs a graphics card OpenGL can use, which a Mac that builds Tequila on GitHub may not have"]
    fn depth_drawn_first_leaves_the_picture_as_it_was() {
        use tequila_core::math::{vec3, Transform};
        use tequila_render_core::material::Material;
        let screen = Offscreen::new(true);
        let [mut gpu, mut without] = [Gpu::default(), Gpu::default()];
        // Glass among them, one behind another, touching and overlapping.
        let glass = Material { transmission_weight: 1.0, ..Material::plastic(Spectrum::splat(0.9), 0.05) };
        let materials = [Material::diffuse(Spectrum::splat(0.7)), glass, Material::plastic(Spectrum::splat(0.3), 0.2), Material::diffuse(Spectrum::splat(0.2))];
        for (name, light) in lamps() {
            let mut scene = balls(&materials, vec![light]);
            for (part, place) in scene.instances.iter_mut().zip([vec3(0.0, 0.0, -2.0), vec3(0.4, 0.3, 1.0), vec3(0.9, 0.2, -1.2), vec3(-0.9, 0.0, -2.3)]) {
                part.transform = Transform::translation(place);
            }
            let scene = Arc::new(scene);
            for from in [vec3(0.0, 0.5, 6.0), vec3(5.0, 1.0, 2.0), vec3(-2.0, 40.0, 60.0)] {
                let camera = Camera::look_at(from, Vec3::ZERO, Vec3::Y);
                let first = material_preview(&screen.gl, &mut gpu, &scene, camera, SIDE);
                if without.programs.is_none() {
                    material_preview(&screen.gl, &mut without, &scene, camera, SIDE);
                    // Every part out of the view while its depth is drawn.
                    let nowhere = "void main() { gl_Position = vec4(2.0, 2.0, 2.0, 1.0); }";
                    without.programs.as_mut().unwrap().depth = unsafe { compile(&screen.gl, nowhere, DEPTH_FRAGMENT).unwrap() };
                }
                assert!(level(&first, |_, _| true) > 0.0, "nothing is drawn by {name}");
                assert!(first == material_preview(&screen.gl, &mut without, &scene, camera, SIDE), "{name} from {from:?}: another picture");
            }
        }
    }

    /// A light moved, dimmed, turned off or kept from a part shows at once:
    /// the picture kept is not put up again, and what is drawn is what a
    /// view opened afresh draws.
    #[test]
    #[ignore = "needs a graphics card OpenGL can use, which a Mac that builds Tequila on GitHub may not have"]
    fn a_light_edited_shows_in_the_picture_kept() {
        use tequila_core::math::vec3;
        use tequila_render_core::light::{AreaLight, Light, LightKind, LightLinks};
        let screen = Offscreen::new(true);
        let gl = &screen.gl;
        let camera = Camera::look_at(vec3(0.0, 0.0, 6.5), Vec3::ZERO, Vec3::Y);
        let material = tequila_render_core::material::Material::plastic(Spectrum::splat(0.4), 0.3);
        let scene = |light: &Light| Arc::new(balls(std::slice::from_ref(&material), vec![light.clone()]));
        let whole = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::splat(SIDE as f32));
        let info = egui::PaintCallbackInfo { viewport: whole, clip_rect: whole, pixels_per_point: 1.0, screen_size_px: [SIDE; 2] };
        let show = |gpu: &mut Gpu, scene: &Arc<SceneSnapshot>| {
            gpu.frame = Some(preview_frame(scene, camera));
            unsafe {
                gl.viewport(0, 0, SIDE as i32, SIDE as i32);
                gpu.show(gl, &info).unwrap();
                restore(gl);
                read_back(gl, &info)
            }
        };

        let lit = Light::new(LightKind::Area(panel(vec3(-4.0, 3.5, 4.0), 6.0)));
        let with = |change: &dyn Fn(&mut AreaLight)| {
            let mut panel = panel(vec3(-4.0, 3.5, 4.0), 6.0);
            change(&mut panel);
            Light::new(LightKind::Area(panel))
        };
        let edits = [
            ("moved", with(&|panel| panel.position.x = 4.0)),
            ("dimmed", with(&|panel| panel.radiance = panel.radiance * 0.3)),
            ("turned off", Light { enabled: false, ..lit.clone() }),
            ("kept from the part", Light { links: LightLinks::AllBut(Arc::new([0])), ..lit.clone() }),
        ];
        let mut gpu = Gpu::default();
        for (what, edited) in edits {
            let first = scene(&lit);
            let before = show(&mut gpu, &first);
            assert!(before == show(&mut gpu, &first) && gpu.kept.as_ref().is_some_and(|kept| kept.current), "nothing is kept to go stale");
            let second = scene(&edited);
            let after = show(&mut gpu, &second);
            assert!(after != before, "a light {what} shows as it was");
            assert!(after == show(&mut Gpu::default(), &second), "a light {what} is not drawn as a view opened on it draws it");
        }
    }
}
