//! Something cloudy inside something clear - the white heart of an ice cube,
//! milk in a glass - is lit by the lamps, as it is by a glowing panel of the
//! same size, place and radiance, whatever clear parts stand round it and
//! however the light through glass is found.

use std::sync::Arc;
use tequila_core::ids::{InstanceId, MaterialId, MeshId};
use tequila_core::math::{vec3, Vec3};
use tequila_core::spectrum::Spectrum;
use tequila_materials::material_type::MaterialType;
use tequila_materials::openpbr::Material;
use tequila_render_core::environment::Environment;
use tequila_render_core::framebuffer::Framebuffer;
use tequila_render_core::light::{AreaLight, Light, LightKind, LightLinks, LightSet};
use tequila_render_core::scene::{Instance, Mesh, SceneSnapshot};
use tequila_render_core::scheduler::ProgressiveSchedule;
use tequila_render_core::settings::{CausticsMethod, IntegratorConfig};
use tequila_render_cpu::{render_pass, Device, EmbreeIntersector, RenderContext};

const SIZE: usize = 24;
/// Half the lamp's side, and how high over the middle it hangs, in front.
const HALF: f32 = 0.05;
const AT: Vec3 = Vec3 { x: 0.0, y: 0.07, z: 0.05 };
const RADIANCE: f32 = 10.0;

fn cloud() -> Material {
    Material {
        specular_ior: 1.31,
        transmission_color: Spectrum::ONE,
        transmission_depth: 0.01,
        transmission_scatter: Spectrum::splat(3.0),
        medium_priority: 5.0,
        ..MaterialType::ScatteringMedium.defaults()
    }
}

fn clear(ior: f32, priority: f32) -> Material {
    Material { specular_ior: ior, medium_priority: priority, transmission_color: Spectrum::ONE, transmission_depth: 0.0, ..MaterialType::GlassSolid.defaults() }
}

#[derive(Clone, Debug)]
enum Lighting {
    Lamp(LightLinks),
    Panel,
}

/// The luminance of the middle of a cloudy ball with `round` it, inside out:
/// the clear balls it stands in.
fn middle(round: &[(f32, Material)], lighting: &Lighting, config: &IntegratorConfig, samples: u32) -> f32 {
    let mut meshes = vec![Arc::new(tequila_scene::demo::uv_sphere(0.012, 48, 24))];
    let mut materials = vec![cloud()];
    for (radius, material) in round {
        meshes.push(Arc::new(tequila_scene::demo::uv_sphere(*radius, 48, 24)));
        materials.push(material.clone());
    }
    if let Lighting::Panel = lighting {
        let corners = [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)].map(|(x, z)| AT + vec3(x * HALF, 0.0, z * HALF)).to_vec();
        meshes.push(Arc::new(Mesh::new(corners, vec![0, 1, 2, 0, 2, 3]).with_normals(vec![-Vec3::Y; 4])));
        materials.push(Material { emission_color: Spectrum::ONE, emission_luminance: RADIANCE, ..MaterialType::Emissive.defaults() });
    }
    let instances = (0..meshes.len() as u32).map(|i| Instance::new(InstanceId(i), MeshId(i), MaterialId(i))).collect();
    let mut scene = SceneSnapshot::new(meshes, instances, materials, Arc::new(Environment::uniform(Spectrum::ZERO)));
    if let Lighting::Lamp(links) = lighting {
        let lamp = AreaLight {
            position: AT,
            half_u: vec3(HALF, 0.0, 0.0),
            half_v: vec3(0.0, 0.0, HALF),
            radiance: Spectrum::splat(RADIANCE),
            disc: false,
            two_sided: false,
            spread: std::f32::consts::PI,
            falloff: 0.0,
            fade: 0.0,
        };
        let mut light = Light::new(LightKind::Area(lamp));
        light.links = links.clone();
        scene = scene.with_lights(Arc::new(LightSet::new(vec![light])));
    }
    let device = Device::shared().expect("an Embree device");
    let intersector = EmbreeIntersector::build(&device, scene).expect("builds");
    let mut framebuffer = Framebuffer::new(SIZE, SIZE);
    let context = RenderContext {
        camera: tequila_render_core::camera::Camera::look_at(vec3(0.0, 0.0, 0.1), Vec3::ZERO, Vec3::Y),
        config: IntegratorConfig { max_bounces: 64, max_transmission_bounces: 64, ..config.clone() },
        reject_fireflies: false,
        ..RenderContext::default()
    };
    render_pass(&intersector, &mut framebuffer, &context, &ProgressiveSchedule::default(), samples);
    let mut total = 0.0;
    for y in SIZE / 2 - 3..SIZE / 2 + 3 {
        for x in SIZE / 2 - 3..SIZE / 2 + 3 {
            total += framebuffer.pixel(x, y).mean().luminance();
        }
    }
    total / 36.0
}

/// The clear parts round the core: none, ice whose index is the core's own,
/// glass, and the ice in the glass.
fn rounds() -> [(&'static str, Vec<(f32, Material)>); 4] {
    let ice = || (0.015, clear(1.31, 3.0));
    let glass = || (0.02, clear(1.52, 1.0));
    [("alone", vec![]), ("in ice", vec![ice()]), ("in glass", vec![glass()]), ("in ice in glass", vec![ice(), glass()])]
}

fn as_by_a_panel(name: &str, config: &IntegratorConfig) {
    for (what, round) in rounds() {
        let panel = middle(&round, &Lighting::Panel, config, 256);
        let lamp = middle(&round, &Lighting::Lamp(LightLinks::All), config, 256);
        // A lamp for the core alone lights it through what it does not light.
        let linked = middle(&round, &Lighting::Lamp(LightLinks::Only(Arc::from([0u32]))), config, 256);
        println!("{name}, {what}: {panel:.3} by a panel, {lamp:.3} by a lamp, {linked:.3} by one linked to the core");
        for (which, got) in [("a lamp", lamp), ("a lamp linked to the core", linked)] {
            assert!((got / panel - 1.0).abs() < 0.05, "{name}, {what}: {got:.3} by {which}, {panel:.3} by a panel in its place");
        }
    }
}

#[test]
fn a_cloudy_core_is_lit_by_a_lamp_as_by_a_panel() {
    as_by_a_panel("plain", &IntegratorConfig::product());
}

#[test]
fn a_cloudy_core_is_lit_by_a_lamp_where_smooth_glass_stays_smooth() {
    as_by_a_panel("smooth", &IntegratorConfig { regularization_roughness: 0.0, ..IntegratorConfig::product() });
}

#[test]
fn a_cloudy_core_is_lit_by_a_lamp_beside_photons() {
    as_by_a_panel("photons", &IntegratorConfig { caustics: true, ..IntegratorConfig::product() });
}

#[test]
fn a_cloudy_core_is_lit_by_a_lamp_beside_manifold_caustics() {
    as_by_a_panel("manifold", &IntegratorConfig { caustics: true, caustics_method: CausticsMethod::Manifold, ..IntegratorConfig::product() });
}

/// A lamp kept to the clear parts shines off them, and not on the core.
#[test]
fn a_lamp_linked_to_the_glass_leaves_the_core_dark() {
    for (what, round) in rounds().into_iter().skip(1) {
        let clear_parts: Vec<u32> = (1..=round.len() as u32).collect();
        let lit = middle(&round, &Lighting::Lamp(LightLinks::Only(Arc::from(clear_parts))), &IntegratorConfig::product(), 256);
        println!("{what}: {lit:.3} by a lamp linked to the clear parts");
        assert!(lit < 0.1, "{what}: a lamp linked to the clear parts lit the core, {lit:.3}");
    }
}
