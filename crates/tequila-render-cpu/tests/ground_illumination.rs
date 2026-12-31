//! The ground lighting the product (docs/01 §11's Ground illumination).
//!
//! The floor of a studio is the backdrop's picture, with the product's shadow
//! on it, and lights nothing. With ground illumination on it is a white sweep
//! to the matte surfaces that stand on it. How much light that is can be
//! worked out by hand under one lamp; and a reflection still shows the
//! backdrop, not the sweep, which over a dark floor was a white sheet in
//! every satin metal and behind all frosted glass.

use std::sync::Arc;
use tequila_core::ids::{InstanceId, MaterialId, MeshId};
use tequila_core::math::{vec3, Vec3};
use tequila_core::spectrum::Spectrum;
use tequila_materials::openpbr::Material;
use tequila_render_core::environment::Environment;
use tequila_render_core::framebuffer::Framebuffer;
use tequila_render_core::light::{DistantLight, Light, LightKind, LightSet};
use tequila_render_core::scene::{Instance, Mesh, SceneSnapshot, ShadowCatcher};
use tequila_render_core::scheduler::ProgressiveSchedule;
use tequila_render_core::settings::IntegratorConfig;
use tequila_render_cpu::{render_pass, Device, EmbreeIntersector, RenderContext};

const SUN: f32 = 10.0;

/// Behind the card, 45 degrees up.
fn sun() -> DistantLight {
    DistantLight { direction: vec3(0.0, -1.0, 1.0).normalize(), irradiance: Spectrum::splat(SUN), half_angle: 0.0 }
}

fn matte(level: f32) -> Material {
    Material { specular_weight: 0.0, ..Material::plastic(Spectrum::splat(level), 1.0) }
}

/// A small upright card a metre over the ground, its back to a sun 45 degrees
/// up, under a black sky: all the light on its face is off the ground.
fn card(material: Material, ground_illumination: bool) -> f32 {
    let corner = |x: f32, y: f32| vec3(x * 0.05, 1.0 + y * 0.05, 0.0);
    let card = Mesh::new(vec![corner(-1.0, -1.0), corner(1.0, -1.0), corner(1.0, 1.0), corner(-1.0, 1.0)], vec![0, 1, 2, 0, 2, 3]).with_normals(vec![Vec3::Z; 4]);
    seen(card, material, ground_illumination)
}

/// As [`card`], 2 cm thick.
fn pane(material: Material, ground_illumination: bool) -> f32 {
    let at = |i: u32| vec3(if i & 1 == 0 { -0.05 } else { 0.05 }, 1.0 + if i & 2 == 0 { -0.05 } else { 0.05 }, if i & 4 == 0 { -0.02 } else { 0.0 });
    let faces: [[u32; 4]; 6] = [[4, 5, 7, 6], [1, 0, 2, 3], [5, 1, 3, 7], [0, 4, 6, 2], [6, 7, 3, 2], [0, 1, 5, 4]];
    let positions: Vec<Vec3> = faces.iter().flatten().map(|&i| at(i)).collect();
    let indices = (0..6u32).flat_map(|f| [0, 1, 2, 0, 2, 3].map(|i| 4 * f + i)).collect();
    seen(Mesh::new(positions, indices), material, ground_illumination)
}

/// How bright the camera, level with it, sees `part` of `material`.
fn seen(part: Mesh, material: Material, ground_illumination: bool) -> f32 {
    let scene = SceneSnapshot::new(
        vec![Arc::new(part), Arc::new(tequila_scene::demo::ground_plane(300.0))],
        vec![
            Instance::new(InstanceId(0), MeshId(0), MaterialId(0)),
            Instance::new(InstanceId(1), MeshId(1), MaterialId(1)).with_shadow_catcher(ShadowCatcher::default()),
        ],
        vec![material, matte(0.8)],
        Arc::new(Environment::uniform(Spectrum::ZERO)),
    )
    .with_lights(Arc::new(LightSet::new(vec![Light::new(LightKind::Distant(sun()))])));
    let device = Device::shared().expect("an Embree device");
    let intersector = EmbreeIntersector::build(&device, scene).expect("builds");
    let mut framebuffer = Framebuffer::new(8, 8);
    let mut camera = tequila_render_core::camera::Camera::look_at(vec3(0.0, 1.0, 3.0), vec3(0.0, 1.0, 0.0), Vec3::Y);
    camera.set_vertical_fov(1f32.to_radians(), 1.0);
    let config = IntegratorConfig { ground_illumination, adaptive_sampling_threshold: 0.0, ..IntegratorConfig::product() };
    render_pass(&intersector, &mut framebuffer, &RenderContext { camera, config, ..RenderContext::default() }, &ProgressiveSchedule::default(), 2048);
    let colour = framebuffer.to_denoiser_buffers().color;
    colour.iter().sum::<f32>() / colour.len() as f32
}

/// The ground gives back 0.8 of the sun's light alike all ways, and an
/// upright face looks at the ground with half of all it sees.
#[test]
fn the_ground_lights_a_wall_as_worked_out_by_hand() {
    let ground = 0.8 * SUN * std::f32::consts::FRAC_1_SQRT_2 / std::f32::consts::PI;
    let wall = card(matte(0.5), true);
    assert!((wall / (0.5 * 0.5 * ground) - 1.0).abs() < 0.02, "the wall is {wall}, due {}", 0.25 * ground);
    assert!(card(matte(0.5), false) < 1e-6, "without it the ground lights nothing");
}

/// Black studio, black backdrop: a metal facing the floor shows black,
/// however rough, whether or not the ground lights the matte parts.
#[test]
fn a_reflection_does_not_show_the_ground_as_a_white_sheet() {
    for roughness in [0.0, 0.1, 0.3, 0.6] {
        let metal = Material { base_metalness: 1.0, base_color: Spectrum::splat(0.9), specular_roughness: roughness, ..Default::default() };
        let shown = card(metal, true);
        assert!(shown < 1e-3, "at roughness {roughness} the metal shows {shown}");
    }
}

/// Nor does frosted glass, a pane of it 2 cm thick: the sun behind it shines
/// through as it did, and the ground adds nothing.
#[test]
fn frosted_glass_does_not_show_the_ground_as_a_white_sheet() {
    for roughness in [0.1, 0.3, 0.6] {
        let glass = || Material { transmission_weight: 1.0, specular_roughness: roughness, ..tequila_materials::material_type::MaterialType::GlassSolid.defaults() };
        let (with, without) = (pane(glass(), true), pane(glass(), false));
        println!("roughness {roughness}: {with} and {without}");
        assert!((with - without).abs() < 1e-3 + 0.02 * without, "at roughness {roughness} the glass shows {with}, and {without} over a ground that lights nothing");
    }
}

/// Milk is matte, for all that light goes in and comes out through a clear
/// surface: the ground lights it.
#[test]
fn the_ground_lights_a_pane_of_milk() {
    let milk = || Material {
        transmission_weight: 1.0,
        transmission_depth: 0.002,
        transmission_color: Spectrum::splat(0.98),
        transmission_scatter: Spectrum::splat(0.95),
        specular_roughness: 0.0,
        ..tequila_materials::material_type::MaterialType::GlassSolid.defaults()
    };
    let (with, without) = (pane(milk(), true), pane(milk(), false));
    assert!(with > without + 0.05, "the milk is {with} over a ground that lights it, {without} over one that does not");
}
