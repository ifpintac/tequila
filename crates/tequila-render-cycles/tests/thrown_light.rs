//! The light glass and metal throw on the floor, in Cycles' picture
//! (`translate::lay_floor_light`).
//!
//! Under an even sky the light a ball keeps from the floor beside it is known
//! in full. The floor is to show what is behind it by that and by the light
//! it is told of, each where it belongs, and to find none of the told light
//! for itself: glass and metal, which Cycles' own rays pass or bounce off,
//! are to be as black to the floor as soot, and only to the floor.
//!
//! Skipped where Cycles is not installed.

mod device;

use std::sync::Arc;
use tequila_core::ids::{InstanceId, MaterialId, MeshId};
use tequila_core::math::{vec2, vec3, Transform, Vec3};
use tequila_core::spectrum::Spectrum;
use tequila_materials::material_type::MaterialType;
use tequila_materials::openpbr::Material;
use tequila_render_core::camera::Camera;
use tequila_render_core::environment::{Background, Environment};
use tequila_render_core::integrator::floor_light::{FloorLight, Patch};
use tequila_render_core::scene::{Instance, Mesh, SceneSnapshot, ShadowCatcher};
use tequila_render_core::settings::IntegratorConfig;
use tequila_render_cycles::{translate, Session};

const SIZE: usize = 64;
const RADIUS: f32 = 0.2;
const HEIGHT: f32 = 0.22;
const BEHIND: Spectrum = Spectrum { r: 0.5, g: 0.4, b: 0.2 };

fn camera() -> Camera {
    let mut camera = Camera::look_at(vec3(0.5, 2.6, 2.0), vec3(0.05, 0.0, 0.05), Vec3::Y);
    camera.set_vertical_fov(20f32.to_radians(), 1.0);
    camera
}

/// Where the floor is seen in a pixel, or `None` where the ball is in the way
/// or its edge is near.
fn floor_in(x: usize, y: usize) -> Option<Vec3> {
    let ray = camera().pick_ray(vec2((x as f32 + 0.5) / SIZE as f32, (y as f32 + 0.5) / SIZE as f32), 1.0);
    let away = vec3(0.0, HEIGHT, 0.0) - ray.origin;
    let past = (away - ray.direction * away.dot(ray.direction)).length();
    (ray.direction.y < 0.0 && past > RADIUS * 1.1).then(|| ray.origin + ray.direction * (-ray.origin.y / ray.direction.y))
}

/// The share of an even sky's light a black ball leaves the floor.
fn kept(at: Vec3) -> f32 {
    let far = at.x * at.x + at.z * at.z + HEIGHT * HEIGHT;
    1.0 - RADIUS * RADIUS * HEIGHT / (far * far.sqrt())
}

/// Light like nothing that is the same turned or mirrored, and none outside
/// its corners.
const LOW: (f32, f32) = (-0.5, -0.35);
const HIGH: (f32, f32) = (0.42, 0.6);

fn told_at(x: f32, z: f32) -> [f32; 3] {
    let (u, v) = ((x - LOW.0) / (HIGH.0 - LOW.0), (z - LOW.1) / (HIGH.1 - LOW.1));
    if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
        return [0.0; 3];
    }
    let edge = (16.0 * u * (1.0 - u) * v * (1.0 - v)).min(1.0);
    [edge * 2.0 * u, edge * 1.5 * v, edge * (1.0 - u) * v]
}

fn told() -> FloorLight {
    let (width, height) = (184, 190);
    let mut light = Vec::new();
    for row in 0..height {
        for column in 0..width {
            let (u, v) = ((column as f32 + 0.5) / width as f32, (row as f32 + 0.5) / height as f32);
            light.extend(told_at(LOW.0 + u * (HIGH.0 - LOW.0), LOW.1 + v * (HIGH.1 - LOW.1)));
        }
    }
    FloorLight { patches: vec![Patch { low: vec2(LOW.0, LOW.1), high: vec2(HIGH.0, HIGH.1), width, height, light }] }
}

fn scene(ball: Material) -> SceneSnapshot {
    let floor = tequila_scene::demo::ground_plane(20.0);
    let ball_at = Transform::translation(vec3(0.0, HEIGHT, 0.0));
    let meshes: Vec<Arc<Mesh>> = vec![Arc::new(tequila_scene::demo::uv_sphere(RADIUS, 96, 48)), Arc::new(floor)];
    let instances = vec![
        Instance::new(InstanceId(0), MeshId(0), MaterialId(0)).with_transform(ball_at),
        Instance::new(InstanceId(1), MeshId(1), MaterialId(1)).with_transform(Transform::translation(vec3(4.0, 0.0, 3.0))).with_shadow_catcher(ShadowCatcher { product_light: true, ..Default::default() }),
    ];
    let mut scene = SceneSnapshot::new(meshes, instances, vec![ball, Material::plastic(Spectrum::ONE, 1.0)], Arc::new(Environment::uniform(Spectrum::ONE)));
    scene.background = Background::Color(BEHIND);
    scene
}

fn render(scene: &SceneSnapshot, light: Option<&FloorLight>) -> Vec<Spectrum> {
    let lighting = IntegratorConfig { caustics: true, ..IntegratorConfig::product() };
    let view = translate::View {
        camera: camera(),
        width: SIZE,
        height: SIZE,
        transparent: false,
        ground_illumination: false,
        light_materials: true,
        light_groups: false,
        shadow_glass: lighting.shadow_glass(),
        manifold_caustics: false,
        bounces: translate::BounceLimits::of(&lighting),
    };
    let mut session = Session::new(&device::device(), 0, None).expect("a Cycles session");
    let mut images = Default::default();
    let translation = translate::build_with(&mut session, scene, &view, &mut images).expect("the scene translates");
    if let Some(light) = light {
        translate::lay_floor_light(&mut session, scene, &view, &mut images, light).expect("the light is laid");
    }
    translate::configure(&mut session, &translate::Quality::with_lighting(false, false, None, &lighting)).expect("the settings take");
    let picture = session.render(SIZE, SIZE, 512, |_, _| {}).expect("Cycles renders");
    let under = translate::background(scene, &view.camera, SIZE, SIZE);
    picture.chunks_exact(4).zip(under).map(|(p, under)| if translation.background_under { translate::lay_under(p, under) } else { Spectrum { r: p[0], g: p[1], b: p[2] } }).collect()
}

fn installed() -> bool {
    tequila_render_cycles::available().inspect_err(|why| eprintln!("skipped: {why}")).is_ok()
}

/// Over the open floor, by blocks of four pixels a side: the mean and the
/// most that `picture` is off what is behind it times `want`.
fn off(picture: &[Spectrum], want: impl Fn(Vec3) -> [f32; 3]) -> (f32, f32) {
    let (mut sum, mut most, mut count) = (0.0f32, 0.0f32, 0);
    for block in 0..(SIZE / 4) * (SIZE / 4) {
        let (left, top) = (block % (SIZE / 4) * 4, block / (SIZE / 4) * 4);
        let places: Option<Vec<(usize, Vec3)>> = (0..16).map(|i| (left + i % 4, top + i / 4)).map(|(x, y)| Some((y * SIZE + x, floor_in(x, y)?))).collect();
        let Some(places) = places else { continue };
        for channel in 0..3 {
            let of = |s: &Spectrum| [s.r, s.g, s.b][channel] / [BEHIND.r, BEHIND.g, BEHIND.b][channel];
            let (is, wanted) = places.iter().fold((0.0, 0.0), |(a, b), (i, at)| (a + of(&picture[*i]) / 16.0, b + want(*at)[channel] / 16.0));
            sum += (is - wanted).abs();
            most = most.max((is - wanted).abs());
            count += 1;
        }
    }
    assert!(count > 300, "only {count} places to compare");
    (sum / count as f32, most)
}

fn soot() -> Material {
    Material { specular_weight: 0.0, ..Material::plastic(Spectrum::ZERO, 1.0) }
}

/// Everything that throws light: each is soot to the floor's own rays, and
/// what the floor is told of is there once, where it was told, as bright.
#[test]
fn the_floor_shows_the_light_it_is_told_of_and_no_more() {
    if !installed() {
        return;
    }
    let glass = |roughness: f32| Material { specular_roughness: roughness, transmission_color: Spectrum::ONE, ..MaterialType::GlassSolid.defaults() };
    let gold = |roughness: f32| Material::metal(tequila_materials::fresnel::metals::GOLD, roughness);
    let light = told();
    for (what, ball) in [("soot", soot()), ("clear glass", glass(0.0)), ("amber glass", glass(0.04)), ("frosted glass", glass(0.4)), ("polished gold", gold(0.05)), ("satin gold", gold(0.4))] {
        let scene = scene(ball);
        let (alone, alone_most) = off(&render(&scene, None), |at| [kept(at); 3]);
        let (mean, most) = off(&render(&scene, Some(&light)), |at| told_at(at.x, at.z).map(|told| kept(at) + told));
        println!("{what}: the shadow {alone:.4} off, {alone_most:.4} at most; with the light {mean:.4}, {most:.4} at most");
        assert!(alone < 0.01 && alone_most < 0.04, "{what}: the floor finds light it is to be told of, {alone:.4} off, {alone_most:.4} at most");
        assert!(mean < 0.012 && most < 0.05, "{what}: the light on the floor is {mean:.4} off, {most:.4} at most");
    }
}

/// Only the floor is told: what stands beside the glass is lit through it as
/// ever, and the ball looks as it did.
#[test]
fn nothing_but_the_floor_finds_the_glass_black() {
    if !installed() {
        return;
    }
    let glass = Material { specular_roughness: 0.0, transmission_color: Spectrum::ONE, ..MaterialType::GlassSolid.defaults() };
    let with_a_card = |floor: bool| {
        let mut scene = scene(glass.clone());
        // A white card just over the floor, under the ball's edge.
        let card = Mesh::new(vec![vec3(-0.15, 0.015, -0.3), vec3(0.45, 0.015, -0.3), vec3(0.45, 0.015, 0.45), vec3(-0.15, 0.015, 0.45)], vec![0, 2, 1, 0, 3, 2]).with_normals(vec![Vec3::Y; 4]);
        scene.meshes.push(Arc::new(card));
        scene.materials.push(Material { specular_weight: 0.0, ..Material::plastic(Spectrum::splat(0.8), 1.0) });
        scene.instances.push(Instance::new(InstanceId(2), MeshId(2), MaterialId(2)).with_transform(Transform::IDENTITY));
        if !floor {
            scene.instances.remove(1);
            scene.instances[1].id = InstanceId(1);
        }
        render(&scene, None)
    };
    let (with, without) = (with_a_card(true), with_a_card(false));
    let (mut sum, mut most, mut count) = (0.0f32, 0.0f32, 0);
    for block in 0..(SIZE / 4) * (SIZE / 4) {
        let (left, top) = (block % (SIZE / 4) * 4, block / (SIZE / 4) * 4);
        let on_card = |i: usize| floor_in(left + i % 4, top + i / 4).is_some_and(|at| at.x > -0.1 && at.x < 0.4 && at.z > -0.25 && at.z < 0.4);
        if (0..16).all(on_card) {
            let mean = |p: &[Spectrum]| (0..16).map(|i| p[(top + i / 4) * SIZE + left + i % 4].g / 16.0).sum::<f32>();
            sum += (mean(&with) - mean(&without)).abs();
            most = most.max((mean(&with) - mean(&without)).abs());
            count += 1;
        }
    }
    println!("the card: {:.4} off, {most:.4} at most, over {count} places", sum / count as f32);
    assert!(count > 10, "only {count} places on the card");
    assert!(sum / (count as f32) < 0.01 && most < 0.05, "a floor under it changes the card's light by {:.4}, {most:.4} at most", sum / count as f32);
}

/// Through a clear pane in front of the lens the light is where it is
/// without, less what the pane keeps back.
#[test]
fn a_pane_shows_the_light_on_the_floor() {
    if !installed() {
        return;
    }
    let light = told();
    let thrown = |pane: bool| {
        let mut scene = scene(soot());
        if pane {
            let ray = camera().pick_ray(vec2(0.5, 0.5), 1.0);
            let (middle, up) = (ray.origin + ray.direction * 0.1, Vec3::X.cross(ray.direction).normalize());
            let corner = |x: f32, y: f32| middle + Vec3::X * (x * 0.04) + up * (y * 0.04);
            let mesh = Mesh::new(vec![corner(-1.0, -1.0), corner(1.0, -1.0), corner(1.0, 1.0), corner(-1.0, 1.0)], vec![0, 1, 2, 0, 2, 3]).with_normals(vec![-ray.direction; 4]);
            scene.meshes.push(Arc::new(mesh));
            scene.materials.push(Material { specular_roughness: 0.0, geometry_thin_walled: true, transmission_color: Spectrum::ONE, ..MaterialType::GlassSolid.defaults() });
            scene.instances.push(Instance::new(InstanceId(2), MeshId(2), MaterialId(2)));
        }
        let (with, without) = (render(&scene, Some(&light)), render(&scene, None));
        with.iter().zip(&without).map(|(a, b)| a.r - b.r).collect::<Vec<f32>>()
    };
    let (air, pane) = (thrown(false), thrown(true));
    let sum = |of: &[f32]| of.iter().sum::<f32>();
    let passed = sum(&pane) / sum(&air);
    let off = air.iter().zip(&pane).map(|(a, p)| (p - a * passed).abs()).sum::<f32>() / sum(&air);
    println!("the pane passes {passed:.3} of the light, {off:.4} of it elsewhere");
    assert!((0.88..0.98).contains(&passed), "the pane passes {passed:.3} of the light on the floor");
    assert!(off < 0.03, "{off:.4} of the light is elsewhere through the pane");
}
