//! A label on clear glass is ink, not glass. Where its ink lies the glass
//! lets no light by, so the camera sees the ink and the floor under it lies
//! in the ink's shadow, as if the label were printed on a solid part; and
//! where it has none the glass is as clear as with no label at all.
//!
//! Clear glass has shortcuts - a shadow ray passes it, the camera's path is
//! split at it into what it reflects and what shows through, a bounce hands
//! it the last light sample's say - and all of them went by the material
//! alone: a label's shadow was missing, and the camera's path carried on
//! through solid ink. And a label kept to one face of the glass went by the
//! normal turned to whoever looked, so from inside it was not there.

use std::sync::Arc;
use tequila_core::ids::{InstanceId, MaterialId, MeshId};
use tequila_core::math::{vec2, vec3, Vec3};
use tequila_core::spectrum::Spectrum;
use tequila_materials::decal::{Decal, DecalSide};
use tequila_materials::graph::{MaterialGraph, TextureId};
use tequila_materials::material_type::MaterialType;
use tequila_materials::openpbr::Material;
use tequila_render_core::camera::Camera;
use tequila_render_core::environment::Environment;
use tequila_render_core::framebuffer::Framebuffer;
use tequila_render_core::light::{AreaLight, Light, LightKind, LightSet};
use tequila_render_core::scene::{Instance, Mesh, SceneSnapshot};
use tequila_render_core::scheduler::ProgressiveSchedule;
use tequila_render_core::shade::TextureTable;
use tequila_render_cpu::{render_pass, Device, EmbreeIntersector, RenderContext};
use tequila_texture::image::{ColorSpace, Image};
use tequila_texture::projection::{Axis, Mapping, Projection};
use tequila_texture::texture::{MapRole, Texture};

const WIDE: usize = 64;
const HIGH: usize = 32;

/// What the slab over the floor is made of.
#[derive(Clone, Copy, PartialEq)]
enum Slab {
    /// Clear glass, `inked` of its width printed, from its left edge.
    Glass { inked: f32 },
    /// The same, printed on its top alone, its mesh wound inside out or not.
    Top { inked: f32, inside_out: bool },
    /// The same parameters, but none of the light passing: an opaque part,
    /// printed all over.
    Solid,
}

/// Blue ink from the picture's left edge to `inked` of the way across it,
/// nothing past that.
fn artwork(inked: f32) -> Arc<Texture> {
    let size = 64;
    let mut data = Vec::with_capacity(size * size * 4);
    for _ in 0..size {
        for x in 0..size {
            data.extend_from_slice(&[0.1, 0.2, 0.6, if (x as f32) < inked * size as f32 { 1.0 } else { 0.0 }]);
        }
    }
    Arc::new(Texture::from_linear(Image { width: size, height: size, channels: 4, data, color_space: ColorSpace::Raw }, MapRole::Color, Mapping::default()))
}

/// A box from `min` to `max`, its faces flat.
fn block(min: Vec3, max: Vec3) -> Mesh {
    let mut positions = Vec::new();
    let mut indices = Vec::new();
    let mut face = |corner: Vec3, u: Vec3, v: Vec3| {
        let at = positions.len() as u32;
        positions.extend_from_slice(&[corner, corner + u, corner + u + v, corner + v]);
        indices.extend_from_slice(&[at, at + 1, at + 2, at, at + 2, at + 3]);
    };
    let size = max - min;
    let (x, y, z) = (Vec3::X * size.x, Vec3::Y * size.y, Vec3::Z * size.z);
    face(min, x, z);
    face(min + y, z, x);
    face(min, y, x);
    face(min + z, x, y);
    face(min, z, y);
    face(min + x, y, z);
    Mesh::new(positions, indices)
}

/// A slab a metre and a half wide, 25 cm over a white floor, a softbox above
/// it: from the front, the slab's top across the upper part of the picture
/// and the floor under it below.
fn render(slab: Slab) -> Framebuffer {
    let half = 0.75;
    let clear = Material { transmission_color: Spectrum::ONE, transmission_depth: 0.0, ..MaterialType::GlassSolid.defaults() };
    let material = match slab {
        Slab::Glass { .. } | Slab::Top { .. } => clear,
        Slab::Solid => Material { transmission_weight: 0.0, ..clear },
    };
    let mut graph = MaterialGraph::from_material(material.clone());
    let mut textures = TextureTable::new();
    let (inked, side, inside_out) = match slab {
        Slab::Glass { inked } => (inked, DecalSide::Both, false),
        Slab::Top { inked, inside_out } => (inked, DecalSide::Positive, inside_out),
        Slab::Solid => (1.0, DecalSide::Both, false),
    };
    let mut piece = block(vec3(-half, 0.25, -0.6), vec3(half, 0.28, 0.6));
    if inside_out {
        piece.indices.chunks_exact_mut(3).for_each(|t| t.swap(1, 2));
    }
    if inked > 0.0 {
        // Printed straight down through the slab, on every face of it, and
        // a little past its sides, where the picture's own edge is soft.
        textures.insert(TextureId(1), artwork(inked));
        let mapping = Mapping { projection: Projection::Planar, axis: Axis::Y, scale: vec3(0.4 / half, 0.4 / half, 1.0), offset: vec2(0.5, 0.5), ..Mapping::default() };
        graph.decals.push(Decal { mapping, side, ..Decal::new("Print", TextureId(1)) });
    }
    let floor = Mesh::new(vec![vec3(-6.0, 0.0, -6.0), vec3(6.0, 0.0, -6.0), vec3(6.0, 0.0, 6.0), vec3(-6.0, 0.0, 6.0)], vec![0, 2, 1, 0, 3, 2]);
    let white = Material { base_color: Spectrum::splat(0.8), ..MaterialType::Diffuse.defaults() };
    let lamp = AreaLight {
        position: vec3(0.0, 2.5, 0.0),
        half_u: Vec3::X * 0.2,
        half_v: Vec3::Z * 0.2,
        radiance: Spectrum::splat(30.0),
        disc: false,
        two_sided: false,
        spread: std::f32::consts::PI,
        falloff: 0.0,
        fade: 0.0,
    };
    let scene = SceneSnapshot::new(
        vec![Arc::new(floor), Arc::new(piece)],
        vec![Instance::new(InstanceId(0), MeshId(0), MaterialId(0)), Instance::new(InstanceId(1), MeshId(1), MaterialId(1))],
        vec![white, material],
        Arc::new(Environment::uniform(Spectrum::splat(0.05))),
    )
    .with_programs(vec![None, Some(Arc::new(graph.compile().expect("compiles")))], Arc::new(textures))
    .with_lights(Arc::new(LightSet::new(vec![Light::new(LightKind::Area(lamp))])));
    let device = Device::shared().expect("an Embree device");
    let intersector = EmbreeIntersector::build(&device, scene).expect("builds");
    let mut framebuffer = Framebuffer::new(WIDE, HIGH);
    let context = RenderContext { camera: Camera::look_at(vec3(0.0, 0.75, 2.6), vec3(0.0, 0.15, 0.2), Vec3::Y), ..RenderContext::default() };
    render_pass(&intersector, &mut framebuffer, &context, &ProgressiveSchedule::default(), 256);
    framebuffer
}

/// The mean luminance of the picture's columns `x` in its rows `y`.
fn mean(image: &Framebuffer, x: std::ops::Range<usize>, y: std::ops::Range<usize>) -> f32 {
    let count = (x.len() * y.len()) as f32;
    y.flat_map(|y| x.clone().map(move |x| (x, y))).map(|(x, y)| image.pixel(x, y).mean().luminance()).sum::<f32>() / count
}

/// Printed all over, a slab of glass is the solid slab printed all over: the
/// same picture but for rounding in the last place, its shadow with it, as
/// every path meets the same surface.
#[test]
fn glass_printed_all_over_is_a_solid_part() {
    let (glass, solid) = (render(Slab::Glass { inked: 1.0 }), render(Slab::Solid));
    let apart: Vec<_> = (0..HIGH)
        .flat_map(|y| (0..WIDE).map(move |x| (x, y)))
        .filter(|&(x, y)| {
            let (a, b) = (glass.pixel(x, y).mean(), solid.pixel(x, y).mean());
            [a.r - b.r, a.g - b.g, a.b - b.b].iter().any(|d| d.abs() > 1e-6 * (a + b).max_component())
        })
        .map(|(x, y)| ((x, y), glass.pixel(x, y).mean(), solid.pixel(x, y).mean()))
        .collect();
    assert!(apart.is_empty(), "{} of {} pixels of the printed glass are not the printed solid part's: {:?}", apart.len(), WIDE * HIGH, &apart[..apart.len().min(4)]);
}

/// Printed on its left half, the slab shades the floor under that half as a
/// solid part does, and lets the light by under the other as clear glass.
#[test]
fn a_label_on_glass_casts_its_shadow_and_no_more() {
    let clear = render(Slab::Glass { inked: 0.0 });
    let solid = render(Slab::Solid);
    let halved = render(Slab::Glass { inked: 0.5 });
    // The floor in the slab's shadow, seen under its front edge.
    let (left, right, under) = (16..28, 36..48, 20..23);
    let at = |image: &Framebuffer, x: &std::ops::Range<usize>| mean(image, x.clone(), under.clone());
    println!(
        "left: clear {:.4}, half printed {:.4}, solid {:.4}; right: clear {:.4}, half printed {:.4}, solid {:.4}",
        at(&clear, &left),
        at(&halved, &left),
        at(&solid, &left),
        at(&clear, &right),
        at(&halved, &right),
        at(&solid, &right)
    );
    assert!(at(&clear, &left) > 3.0 * at(&solid, &left), "clear glass lets the light by, so there is a shadow to miss");
    assert!(
        at(&halved, &left) < at(&solid, &left) + 0.1 * at(&clear, &left),
        "under the ink the floor reads {:.4}; under a solid part {:.4}, under clear glass {:.4}",
        at(&halved, &left),
        at(&solid, &left),
        at(&clear, &left)
    );
    assert!(
        at(&halved, &right) > 0.9 * at(&clear, &right),
        "under the half with no ink the floor reads {:.4}, under clear glass {:.4}",
        at(&halved, &right),
        at(&clear, &right)
    );
}

/// Printed on its top alone, and lit from above: the light the floor looks
/// for meets the ink from inside the glass, and is stopped by it as from
/// outside, whichever way the slab's mesh is wound.
#[test]
fn a_label_on_one_face_is_there_from_inside_too() {
    let both = render(Slab::Glass { inked: 0.5 });
    let (left, right, under) = (16..28, 36..48, 20..23);
    for inside_out in [false, true] {
        let top = render(Slab::Top { inked: 0.5, inside_out });
        let shaded = mean(&top, left.clone(), under.clone());
        let lit = mean(&top, right.clone(), under.clone());
        println!("wound inside out {inside_out}: under the ink {shaded:.4}, printed on every face {:.4}; under bare glass {lit:.4}", mean(&both, left.clone(), under.clone()));
        assert!(shaded < 0.25 * lit, "wound inside out {inside_out}: the ink on the slab's top lets light by, {shaded:.4} under it and {lit:.4} beside");
    }
}
