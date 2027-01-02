//! A lamp the camera sees is the lamp, and seeing it changes no light.
//!
//! What the camera sees of a lamp is a stand-in, a mesh at the lamp's place
//! that glows as the lamp does (`Instance::as_light_proxy`). It was a square
//! for a disc, a black card from behind for a panel that sends nothing that
//! way, as bright from outside a gridded softbox's beam as from inside it,
//! and nothing at all for a round bulb; and the floor that shows the
//! product's light took it for a part that glows and was lit by the softbox
//! a second time.

use tequila_core::ids::{InstanceId, MaterialId, MeshId};
use tequila_core::math::{vec2, vec3, Mat4, Transform, Vec3};
use tequila_core::spectrum::Spectrum;
use tequila_materials::openpbr::Material;
use tequila_render_core::camera::Camera;
use tequila_render_core::environment::{Background, Environment};
use tequila_render_core::framebuffer::Framebuffer;
use tequila_render_core::light::{AreaLight, Light, LightKind, LightSet, PointLight, Visibility};
use tequila_render_core::scene::{Instance, Mesh, SceneSnapshot, ShadowCatcher};
use tequila_render_core::scheduler::ProgressiveSchedule;
use tequila_render_core::settings::IntegratorConfig;
use tequila_render_cpu::{render_pass, Device, EmbreeIntersector, RenderContext};
use tequila_scene::command::{Command, CommandBus};
use tequila_scene::document::SceneDocument;
use tequila_scene::lighting::{Intensity, LightSettings, LightShape};
use std::sync::Arc;

const SIZE: usize = 48;

fn render(scene: SceneSnapshot, camera: Camera, samples: u32) -> Framebuffer {
    let device = Device::shared().expect("an Embree device");
    let intersector = EmbreeIntersector::build(&device, scene).expect("builds");
    let mut framebuffer = Framebuffer::new(SIZE, SIZE);
    let context = RenderContext { camera, config: IntegratorConfig::product(), reject_fireflies: false, ..RenderContext::default() };
    render_pass(&intersector, &mut framebuffer, &context, &ProgressiveSchedule::default(), samples);
    framebuffer
}

/// The picture's luminance, pixel by pixel.
fn picture(framebuffer: &Framebuffer) -> Vec<f32> {
    (0..SIZE * SIZE).map(|i| framebuffer.pixel(i % SIZE, i / SIZE).mean().luminance()).collect()
}

/// The camera's picture of a lamp alone under a grey sky is what its rays
/// meet of the lamp itself (`Light::met_along`): its shape, its two sides,
/// its beam, its face. The lamp stands at the origin, a panel shining along
/// +Z, with the stand-in the scene gives it.
#[test]
fn the_camera_sees_a_lamp_as_the_lamp_it_is() {
    let panel = |disc: bool, two_sided: bool| LightShape::Area { width: 1.0, height: 0.7, disc, two_sided };
    let ahead = vec3(0.3, 0.2, 2.5);
    let behind = vec3(0.3, 0.2, -2.5);
    let aside = vec3(2.2, 0.3, 1.2);
    let plain = LightSettings::default();
    let cases: Vec<(&str, LightSettings, Vec3, bool)> = vec![
        ("a softbox from the front", LightSettings { shape: panel(false, false), ..plain.clone() }, ahead, true),
        ("a softbox from behind", LightSettings { shape: panel(false, false), ..plain.clone() }, behind, false),
        ("a panel lit both ways from behind", LightSettings { shape: panel(false, true), ..plain.clone() }, behind, true),
        ("a disc", LightSettings { shape: panel(true, false), ..plain.clone() }, ahead, true),
        ("a disc from the side", LightSettings { shape: panel(true, false), ..plain.clone() }, aside, true),
        ("a softbox fading to its edges", LightSettings { shape: panel(false, false), edge_falloff: 0.6, ..plain.clone() }, ahead, true),
        ("a softbox behind a grid from inside its beam", LightSettings { shape: panel(false, false), spread_degrees: 60.0, ..plain.clone() }, ahead, true),
        ("a softbox behind a grid from outside its beam", LightSettings { shape: panel(false, false), spread_degrees: 60.0, ..plain.clone() }, aside, false),
        ("a round bulb", LightSettings { shape: LightShape::Point { radius: 0.4 }, ..plain.clone() }, ahead, true),
        ("a small round bulb", LightSettings { shape: LightShape::Point { radius: 0.1 }, ..plain.clone() }, aside, true),
    ];
    let sky = 0.25;
    for (what, mut settings, eye, seen) in cases {
        settings.intensity = Intensity::Candela(4.0);
        settings.visibility = Visibility::default();
        let mut document = SceneDocument::default();
        CommandBus::new().apply(&mut document, Command::AddLight { parent: None, name: "Lamp".into(), settings: Box::new(settings) }).expect("a lamp");
        // A lamp's node shines along its own way; the picture is taken of
        // the lamp the snapshot makes of it, whichever that is.
        let id = document.tree.iter().find(|n| n.kind.light().is_some()).expect("the lamp").id;
        CommandBus::new().apply(&mut document, Command::set_transform(id, Transform::from_matrix(Mat4::IDENTITY).expect("a place"))).expect("placed");
        let (scene, _) = tequila_scene::snapshot::snapshot(&document, Arc::new(Environment::uniform(Spectrum::splat(sky))), &mut tequila_scene::snapshot::MeshCache::new());
        let lamp = scene.lights.lights()[0].clone();
        let eye = match &lamp.kind {
            // Turned to whichever way the panel shines.
            LightKind::Area(area) => vec3(eye.x, eye.y, eye.z * area.half_u.cross(area.half_v).z.signum()),
            _ => eye,
        };
        let camera = Camera::look_at(eye, Vec3::ZERO, Vec3::Y);
        let got = picture(&render(scene, camera, 64));

        let fine = 8;
        let mut expected = vec![0.0f32; SIZE * SIZE];
        let mut met = 0usize;
        for (i, pixel) in expected.iter_mut().enumerate() {
            for k in 0..fine * fine {
                let at = |cell: usize, part: usize| (cell as f32 + (part as f32 + 0.5) / fine as f32) / SIZE as f32;
                let ray = camera.pick_ray(vec2(at(i % SIZE, k % fine), at(i / SIZE, k / fine)), 1.0);
                *pixel += match lamp.met_along(ray.origin, ray.direction).filter(|(radiance, _)| radiance.luminance() > 0.0) {
                    Some((radiance, _)) => {
                        met += 1;
                        radiance.luminance()
                    }
                    None => sky,
                } / (fine * fine) as f32;
            }
        }
        assert_eq!(met > 0, seen, "{what}: the case is not what it says");
        let total = |picture: &[f32]| picture.iter().sum::<f32>();
        let apart = got.iter().zip(&expected).map(|(a, b)| (a - b).abs()).sum::<f32>() / total(&expected);
        println!("{what}: {:.2} in all against {:.2}, {:.2}% apart pixel by pixel", total(&got), total(&expected), 100.0 * apart);
        assert!((total(&got) / total(&expected) - 1.0).abs() < 0.01, "{what}: {:.2} in all, and the lamp is {:.2}", total(&got), total(&expected));
        assert!(apart < 0.03, "{what}: {:.1}% of its light is in the wrong place", 100.0 * apart);
    }
}

fn floor(half: f32) -> Mesh {
    Mesh::new(vec![vec3(-half, 0.0, -half), vec3(half, 0.0, -half), vec3(half, 0.0, half), vec3(-half, 0.0, half)], vec![0, 2, 1, 0, 3, 2])
        .with_normals(vec![Vec3::Y; 4])
}

/// The floor under a black ball and a softbox the camera could see is as
/// bright as under one it could not: the floor has the softbox's light from
/// the softbox, not once more from its stand-in, looked at for the light a
/// product sends down.
#[test]
fn a_softbox_the_camera_sees_lights_the_floor_once() {
    let under = |stand_in: bool| {
        let (at, half_u, half_v) = (vec3(0.0, 2.5, 0.0), vec3(1.0, 0.0, 0.0), vec3(0.0, 0.0, 1.0));
        let lamp = AreaLight { position: at, half_u, half_v, radiance: Spectrum::splat(3.0), disc: false, two_sided: false, spread: std::f32::consts::PI, falloff: 0.0, fade: 0.0 };
        assert!(half_u.cross(half_v).y < 0.0, "the softbox shines up");
        let panel = Mesh::new(vec![at - half_u - half_v, at + half_u - half_v, at + half_u + half_v, at - half_u + half_v], vec![0, 1, 2, 0, 2, 3])
            .with_normals(vec![-Vec3::Y; 4]);
        let glow = Material { emission_color: Spectrum::ONE, emission_luminance: 3.0, ..Material::diffuse(Spectrum::ZERO) };
        let mut instances = vec![
            Instance::new(InstanceId(0), MeshId(0), MaterialId(0)).with_shadow_catcher(ShadowCatcher { product_light: true, ..ShadowCatcher::default() }),
            Instance::new(InstanceId(1), MeshId(1), MaterialId(0)).with_transform(Transform::translation(vec3(0.0, 0.5, 0.0))),
        ];
        if stand_in {
            instances.push(Instance::new(InstanceId(2), MeshId(2), MaterialId(1)).as_light_proxy().standing_in_for(0));
        }
        let mut scene = SceneSnapshot::new(
            vec![Arc::new(floor(8.0)), Arc::new(tequila_scene::demo::uv_sphere(0.4, 48, 24)), Arc::new(panel)],
            instances,
            vec![Material::diffuse(Spectrum::ZERO), glow],
            Arc::new(Environment::uniform(Spectrum::splat(0.2))),
        )
        .with_lights(Arc::new(LightSet::new(vec![Light::new(LightKind::Area(lamp))])));
        scene.background = Background::Color(Spectrum::ONE);
        // Down at the floor beside the ball, the softbox out of the picture.
        let camera = Camera::look_at(vec3(0.0, 2.0, 3.5), vec3(0.0, 0.0, 0.3), Vec3::Y);
        picture(&render(scene, camera, 128))
    };
    let (without, with) = (under(false), under(true));
    let mean = |picture: &[f32]| picture.iter().sum::<f32>() / picture.len() as f32;
    println!("the floor {:.4} without the stand-in, {:.4} with it", mean(&without), mean(&with));
    assert!((mean(&with) / mean(&without) - 1.0).abs() < 0.005, "the floor is {:.4} without the stand-in and {:.4} with it", mean(&without), mean(&with));
}

/// A matte floor and a glossy one are as bright under a round bulb as under
/// the point it stands round, whether the camera could see the bulb or not:
/// light drawn from it and light a bounce finds it by are weighed as one.
#[test]
fn a_round_bulb_lights_a_floor_as_a_point_does() {
    for (what, material) in [("matte", Material::diffuse(Spectrum::splat(0.7))), ("satin", Material::plastic(Spectrum::splat(0.4), 0.5))] {
        let under = |radius: f32, camera_sees: bool| {
            let mut lamp = Light::new(LightKind::Point(PointLight { position: vec3(0.0, 2.0, 0.0), intensity: Spectrum::splat(5.0), radius }));
            lamp.visibility.camera = camera_sees;
            let scene = SceneSnapshot::new(
                vec![Arc::new(floor(8.0))],
                vec![Instance::new(InstanceId(0), MeshId(0), MaterialId(0))],
                vec![material.clone()],
                Arc::new(Environment::uniform(Spectrum::ZERO)),
            )
            .with_lights(Arc::new(LightSet::new(vec![lamp])));
            let camera = Camera::look_at(vec3(0.0, 1.5, 3.0), vec3(0.0, 0.0, 0.8), Vec3::Y);
            picture(&render(scene, camera, 256)).iter().sum::<f32>()
        };
        let point = under(0.0, false);
        let (seen, unseen) = (under(0.3, true), under(0.3, false));
        println!("{what}: a point {point:.2}, a bulb {seen:.2}, one the camera does not see {unseen:.2}");
        assert!((seen / unseen - 1.0).abs() < 0.01, "{what}: {seen:.2} under a bulb the camera sees, {unseen:.2} under one it does not");
        assert!((seen / point - 1.0).abs() < 0.015, "{what}: {seen:.2} under a bulb, {point:.2} under a point as strong");
    }
}
