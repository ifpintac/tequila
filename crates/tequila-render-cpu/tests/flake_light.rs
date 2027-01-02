//! Metallic paint's flakes keep most of the light they are given however they
//! lean: under a sky alike all round, leaning flakes are nearly as bright as
//! flat ones. A flake that leaned so far that it mirrored the camera's ray
//! into the paint ended the path there, black, and the more the flakes leaned
//! the darker the paint came out. What a flake turned to mirror along the
//! surface still scatters below it is lost, as in Cycles.

use tequila_core::ids::{InstanceId, MaterialId, MeshId};
use tequila_core::math::{vec3, Vec3};
use tequila_core::spectrum::Spectrum;
use tequila_materials::openpbr::Material;
use tequila_render_core::environment::Environment;
use tequila_render_core::framebuffer::Framebuffer;
use tequila_render_core::scene::{Instance, SceneSnapshot};
use tequila_render_core::scheduler::ProgressiveSchedule;
use tequila_render_core::settings::IntegratorConfig;
use tequila_render_cpu::{render_pass, Device, EmbreeIntersector, RenderContext};
use std::sync::Arc;

const SIZE: usize = 48;

/// How bright a ball of `material` is over the middle of the picture, under
/// a sky of one.
fn ball(material: Material) -> f32 {
    let scene = SceneSnapshot::new(
        vec![Arc::new(tequila_scene::demo::uv_sphere(1.0, 96, 48))],
        vec![Instance::new(InstanceId(0), MeshId(0), MaterialId(0))],
        vec![material],
        Arc::new(Environment::uniform(Spectrum::ONE)),
    );
    let device = Device::shared().expect("an Embree device");
    let intersector = EmbreeIntersector::build(&device, scene).expect("builds");
    let mut framebuffer = Framebuffer::new(SIZE, SIZE);
    let context = RenderContext {
        camera: tequila_render_core::camera::Camera::look_at(vec3(0.0, 0.0, 4.0), Vec3::ZERO, Vec3::Y),
        config: IntegratorConfig::product(),
        reject_fireflies: false,
        ..RenderContext::default()
    };
    render_pass(&intersector, &mut framebuffer, &context, &ProgressiveSchedule::default(), 256);
    let (mut sum, mut count) = (0.0, 0);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let away = ((x as f32 + 0.5 - SIZE as f32 / 2.0).powi(2) + (y as f32 + 0.5 - SIZE as f32 / 2.0).powi(2)).sqrt();
            if away < SIZE as f32 * 0.25 {
                sum += framebuffer.pixel(x, y).mean().luminance();
                count += 1;
            }
        }
    }
    sum / count as f32
}

#[test]
fn leaning_flakes_are_nearly_as_bright_as_flat_ones() {
    let flaked = |spread: f32| ball(Material { flake_weight: 1.0, flake_color: Spectrum::ONE, flake_size: 0.05, flake_spread: spread, flake_roughness: 0.1, ..Material::diffuse(Spectrum::ONE) });
    // White flakes are bare aluminium, which reflects nine tenths.
    let flat = flaked(0.0);
    println!("flat flakes {flat:.4}");
    assert!((flat - 0.913).abs() < 0.01, "flat flakes are {flat:.4}");
    for (spread, kept) in [(0.3, 0.99), (0.6, 0.95), (1.0, 0.8)] {
        let leaning = flaked(spread);
        println!("flakes leaning {spread}: {:.4} of flat ones", leaning / flat);
        assert!(leaning / flat > kept && leaning / flat < 1.005, "flakes leaning {spread} are {leaning:.4}, flat ones {flat:.4}");
    }
}
