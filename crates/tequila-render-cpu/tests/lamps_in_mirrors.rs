//! A lamp seen in a mirror-smooth surface is the lamp: its shape, its
//! brightness along that way, on every path. On a path the camera saw along
//! it used to show only by its stand-in, a square at the lamp's place glowing
//! evenly - a disc lamp a square in every mirror, a softbox behind a grid as
//! bright from the side as head on - and a lamp the camera does not see had
//! no stand-in, and no mirror showed it.

use tequila_core::ids::{InstanceId, MaterialId, MeshId};
use tequila_core::math::{vec3, Vec3};
use tequila_core::spectrum::Spectrum;
use tequila_materials::fresnel::ComplexIor;
use tequila_materials::material_type::MaterialType;
use tequila_materials::openpbr::Material;
use tequila_render_core::environment::Environment;
use tequila_render_core::framebuffer::Framebuffer;
use tequila_render_core::light::{AreaLight, Light, LightKind, LightSet};
use tequila_render_core::scene::{Instance, Mesh, SceneSnapshot};
use tequila_render_core::scheduler::ProgressiveSchedule;
use tequila_render_core::settings::IntegratorConfig;
use tequila_render_cpu::{render_pass, Device, EmbreeIntersector, RenderContext};
use std::sync::Arc;

const SIZE: usize = 48;

/// A metal that mirrors all of the light at every angle.
fn mirror() -> Material {
    let mut mirror = Material::metal(tequila_materials::fresnel::metals::ALUMINIUM, 0.0);
    mirror.metal_ior = ComplexIor { n: Spectrum::splat(1.0), k: Spectrum::splat(1e6) };
    mirror
}

fn glow(radiance: f32) -> Material {
    Material { emission_color: Spectrum::ONE, emission_luminance: radiance, ..MaterialType::Emissive.defaults() }
}

/// The sum of the picture's luminance.
fn total(framebuffer: &Framebuffer) -> f32 {
    let mut sum = 0.0;
    for y in 0..SIZE {
        for x in 0..SIZE {
            sum += framebuffer.pixel(x, y).mean().luminance();
        }
    }
    sum
}

fn render(scene: SceneSnapshot, samples: u32) -> Framebuffer {
    let device = Device::shared().expect("an Embree device");
    let intersector = EmbreeIntersector::build(&device, scene).expect("builds");
    let mut framebuffer = Framebuffer::new(SIZE, SIZE);
    let context = RenderContext {
        camera: tequila_render_core::camera::Camera::look_at(vec3(0.0, 1.0, 2.0), Vec3::ZERO, Vec3::Y),
        config: IntegratorConfig::product(),
        reject_fireflies: false,
        ..RenderContext::default()
    };
    for _ in 0..samples {
        render_pass(&intersector, &mut framebuffer, &context, &ProgressiveSchedule::default(), 1);
    }
    framebuffer
}

fn floor() -> Mesh {
    Mesh::new(vec![vec3(-6.0, 0.0, -6.0), vec3(6.0, 0.0, -6.0), vec3(6.0, 0.0, 6.0), vec3(-6.0, 0.0, 6.0)], vec![0, 2, 1, 0, 3, 2])
        .with_normals(vec![Vec3::Y; 4])
}

/// A disc lamp the camera sees, mirrored in the floor, with its stand-in a
/// square as the scene gives it one: the mirror shows the disc, as bright in
/// all as a glowing disc in its place. The stand-in, which the mirror showed
/// before, glowed over the whole square: 4/pi of the disc's light.
#[test]
fn a_mirror_shows_a_disc_lamp_as_the_disc_it_is() {
    let mirrored = vec3(0.0, 1.0, -2.0).normalize();
    let at = mirrored * 2.5;
    let across = Vec3::X;
    let up = (-mirrored).cross(across).normalize();
    let (half_u, half_v) = if (across * 0.4).cross(up * 0.4).dot(-mirrored) > 0.0 { (across * 0.4, up * 0.4) } else { (up * 0.4, across * 0.4) };
    let lamp = AreaLight { position: at, half_u, half_v, radiance: Spectrum::splat(10.0), disc: true, two_sided: false, spread: std::f32::consts::PI, falloff: 0.0, fade: 0.0 };
    let lamp_scene = {
        let square = Mesh::new(vec![at - half_u - half_v, at + half_u - half_v, at + half_u + half_v, at - half_u + half_v], vec![0, 1, 2, 0, 2, 3])
            .with_normals(vec![-mirrored; 4]);
        SceneSnapshot::new(
            vec![Arc::new(floor()), Arc::new(square)],
            vec![Instance::new(InstanceId(0), MeshId(0), MaterialId(0)), Instance::new(InstanceId(1), MeshId(1), MaterialId(1)).as_light_proxy()],
            vec![mirror(), glow(10.0)],
            Arc::new(Environment::uniform(Spectrum::ZERO)),
        )
        .with_lights(Arc::new(LightSet::new(vec![Light::new(LightKind::Area(lamp))])))
    };
    let disc_scene = {
        // A fan of 256 triangles, its corners on the lamp's rim.
        let segments = 256u32;
        let mut positions = vec![at];
        for i in 0..segments {
            let angle = i as f32 * std::f32::consts::TAU / segments as f32;
            positions.push(at + half_u * angle.cos() + half_v * angle.sin());
        }
        let indices = (0..segments).flat_map(|i| [0, 1 + i, 1 + (i + 1) % segments]).collect();
        let disc = Mesh::new(positions, indices).with_normals(vec![-mirrored; segments as usize + 1]);
        SceneSnapshot::new(
            vec![Arc::new(floor()), Arc::new(disc)],
            vec![Instance::new(InstanceId(0), MeshId(0), MaterialId(0)), Instance::new(InstanceId(1), MeshId(1), MaterialId(1))],
            vec![mirror(), glow(10.0)],
            Arc::new(Environment::uniform(Spectrum::ZERO)),
        )
    };
    let (lamp, disc) = (total(&render(lamp_scene, 16)), total(&render(disc_scene, 16)));
    println!("the disc lamp in the mirror {lamp:.2} in all, a glowing disc {disc:.2}");
    assert!(disc > 100.0, "the mirror shows little of the glowing disc: {disc:.2}");
    assert!((lamp / disc - 1.0).abs() < 0.03, "the mirror shows the disc lamp at {lamp:.2} in all, a glowing disc at {disc:.2}");
}

/// A softbox hidden from the camera shows through glass that bends light, as
/// one the camera sees does and as Cycles shows both: hiding it keeps its
/// panel out of the frame, not out of the bottle. Through a window, which
/// bends nothing, it is hidden still. Only the faces' own reflections of it
/// showed, so a solid glass between the camera and a softbox was dark.
#[test]
fn glass_that_bends_light_shows_a_lamp_hidden_from_the_camera() {
    let seen = |thin: bool, hidden: bool| {
        // A pane across the whole view, solid with a second face or a window.
        let along = vec3(0.0, -1.0, -2.0).normalize();
        let (across, up) = (Vec3::X, Vec3::X.cross(along).normalize());
        let face = |at: Vec3, towards: f32| {
            let corners = vec![at - across * 2.0 - up * 2.0, at + across * 2.0 - up * 2.0, at + across * 2.0 + up * 2.0, at - across * 2.0 + up * 2.0];
            let one = (corners[1] - corners[0]).cross(corners[2] - corners[0]);
            (corners, one.dot(along) * towards > 0.0)
        };
        let middle = vec3(0.0, 1.0, 2.0) + along;
        let (mut positions, mut indices) = (Vec::new(), Vec::new());
        for (at, towards) in if thin { vec![(middle, -1.0)] } else { vec![(middle, -1.0), (middle + along * 0.2, 1.0)] } {
            let (corners, right) = face(at, towards);
            let first = positions.len() as u32;
            positions.extend(corners);
            indices.extend(if right { [0, 1, 2, 0, 2, 3] } else { [0, 2, 1, 0, 3, 2] }.map(|i: u32| first + i));
        }
        let glass = Material { geometry_thin_walled: thin, transmission_dispersion_abbe: 0.0, specular_roughness: 0.0, ..MaterialType::Dielectric.defaults() };
        // The lamp behind it, facing the camera.
        let at = vec3(0.0, 1.0, 2.0) + along * 3.0;
        let (half_u, half_v) = if across.cross(up).dot(-along) > 0.0 { (across * 0.3, up * 0.3) } else { (up * 0.3, across * 0.3) };
        let mut lamp = Light::new(LightKind::Area(AreaLight { position: at, half_u, half_v, radiance: Spectrum::splat(10.0), disc: false, two_sided: false, spread: std::f32::consts::PI, falloff: 0.0, fade: 0.0 }));
        lamp.visibility.camera = !hidden;
        let scene = SceneSnapshot::new(
            vec![Arc::new(Mesh::new(positions, indices))],
            vec![Instance::new(InstanceId(0), MeshId(0), MaterialId(0))],
            vec![glass],
            Arc::new(Environment::uniform(Spectrum::ZERO)),
        )
        .with_lights(Arc::new(LightSet::new(vec![lamp])));
        total(&render(scene, 64))
    };
    let (shown, hidden) = (seen(false, false), seen(false, true));
    println!("through solid glass a lamp the camera sees {shown:.2} in all, a hidden one {hidden:.2}; through a window {:.2} and {:.2}", seen(true, false), seen(true, true));
    assert!(shown > 10.0, "solid glass shows little of a lamp behind it: {shown:.2}");
    assert!((hidden / shown - 1.0).abs() < 0.01, "solid glass shows a hidden lamp at {hidden:.2}, one the camera sees at {shown:.2}");
    assert!(seen(true, false) > 10.0 && seen(true, true) < shown * 0.01, "a window shows a hidden lamp: {:.2}", seen(true, true));
}

/// A lamp linked to some parts alone shows in no other part's reflections,
/// plain glass the camera looks at among them: its reflection there is a path
/// of its own, which asked no lamp for its links, so a lamp for the label in
/// a bottle stood as a white card in the bottle's face.
#[test]
fn glass_does_not_reflect_a_lamp_linked_to_another_part() {
    let seen = |thin: bool, lights: Option<u32>| {
        // A pane on the floor of the view, solid with a second face or thin.
        let face = |y: f32, up: bool| {
            let corners = [vec3(-3.0, y, -3.0), vec3(3.0, y, -3.0), vec3(3.0, y, 3.0), vec3(-3.0, y, 3.0)];
            (corners, if up { [0u32, 2, 1, 0, 3, 2] } else { [0, 1, 2, 0, 2, 3] })
        };
        let (mut positions, mut indices) = (Vec::new(), Vec::new());
        for (y, up) in if thin { vec![(0.0, true)] } else { vec![(0.0, true), (-0.2, false)] } {
            let first = positions.len() as u32;
            let (corners, order) = face(y, up);
            positions.extend(corners);
            indices.extend(order.map(|i| first + i));
        }
        let glass = Material { geometry_thin_walled: thin, transmission_dispersion_abbe: 0.0, specular_roughness: 0.0, ..MaterialType::Dielectric.defaults() };
        let mirrored = vec3(0.0, 1.0, -2.0).normalize();
        let (across, up) = (Vec3::X, (-mirrored).cross(Vec3::X).normalize());
        let (half_u, half_v) = if across.cross(up).dot(-mirrored) > 0.0 { (across * 0.4, up * 0.4) } else { (up * 0.4, across * 0.4) };
        let mut lamp = Light::new(LightKind::Area(AreaLight { position: mirrored * 2.5, half_u, half_v, radiance: Spectrum::splat(10.0), disc: false, two_sided: false, spread: std::f32::consts::PI, falloff: 0.0, fade: 0.0 }));
        lamp.visibility.camera = false;
        if let Some(part) = lights {
            lamp.links = tequila_render_core::light::LightLinks::Only(vec![part].into());
        }
        let scene = SceneSnapshot::new(
            vec![Arc::new(Mesh::new(positions, indices))],
            vec![Instance::new(InstanceId(0), MeshId(0), MaterialId(0))],
            vec![glass],
            Arc::new(Environment::uniform(Spectrum::ZERO)),
        )
        .with_lights(Arc::new(LightSet::new(vec![lamp])));
        total(&render(scene, 64))
    };
    for thin in [false, true] {
        let (all, glass, other) = (seen(thin, None), seen(thin, Some(0)), seen(thin, Some(1)));
        println!("thin {thin}: the glass reflects a lamp for all at {all:.2}, one for the glass at {glass:.2}, one for another part at {other:.2}");
        assert!(all > 5.0, "the glass reflects little of the lamp: {all:.2}");
        assert!((glass / all - 1.0).abs() < 0.01, "the glass reflects a lamp linked to it at {glass:.2}, one for all at {all:.2}");
        assert!(other < all * 0.001, "the glass reflects a lamp linked to another part: {other:.2} of {all:.2}");
    }
}
