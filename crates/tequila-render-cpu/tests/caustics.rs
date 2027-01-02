//! Caustics (`docs/01` §6.5): light a glass focuses onto the floor, traced
//! from the lights as photons and read by the camera path.
//!
//! Three claims, each one way the pass can be wrong: it must add the light
//! the path tracer leaves out and not count what it already counts (the
//! uniform-sky comparison against a long plain render), it must bring the
//! light of a lamp through glass at all (which the path tracer never does —
//! a lamp is never hit by a bounced ray), and it must not depend on how many
//! threads traced it.

use tequila_core::ids::{InstanceId, MaterialId, MeshId};
use tequila_core::math::{vec3, Transform, Vec3};
use tequila_core::spectrum::Spectrum;
use tequila_materials::material_type::MaterialType;
use tequila_render_core::environment::Environment;
use tequila_render_core::framebuffer::Framebuffer;
use tequila_render_core::light::{AreaLight, Light, LightKind, LightSet};
use tequila_render_core::scene::{Instance, SceneSnapshot};
use tequila_render_core::scheduler::ProgressiveSchedule;
use tequila_render_core::settings::IntegratorConfig;
use tequila_render_cpu::{render_pass, Device, EmbreeIntersector, RenderContext};
use std::sync::Arc;

const SIZE: usize = 40;

/// A solid glass ball over a white floor, under `environment`, with
/// `lights`. Solid: the Glass type is a thin pane, which passes light
/// straight through and focuses nothing.
fn scene(environment: Environment, lights: Vec<Light>) -> SceneSnapshot {
    scene_with(MaterialType::GlassSolid.defaults(), environment, lights)
}

fn scene_with(glass: tequila_materials::openpbr::Material, environment: Environment, lights: Vec<Light>) -> SceneSnapshot {
    let sphere = tequila_scene::demo::uv_sphere(0.6, 64, 32);
    let floor = tequila_render_core::scene::Mesh::new(
        vec![vec3(-4.0, -0.75, -4.0), vec3(4.0, -0.75, -4.0), vec3(4.0, -0.75, 4.0), vec3(-4.0, -0.75, 4.0)],
        vec![0, 2, 1, 0, 3, 2],
    )
    .with_normals(vec![Vec3::Y; 4]);
    let mut diffuse = MaterialType::Diffuse.defaults();
    diffuse.base_color = Spectrum::splat(0.8);
    SceneSnapshot::new(
        vec![Arc::new(sphere), Arc::new(floor)],
        vec![
            Instance::new(InstanceId(0), MeshId(0), MaterialId(0)).with_transform(Transform::IDENTITY),
            Instance::new(InstanceId(1), MeshId(1), MaterialId(1)).with_transform(Transform::IDENTITY),
        ],
        vec![glass, diffuse],
        Arc::new(environment),
    )
    .with_lights(Arc::new(LightSet::new(lights)))
}

/// A small square lamp above and to one side of the ball, facing it, so the
/// caustic falls on open floor beside the ball rather than under it, where
/// the camera could see it only through the glass.
fn lamp() -> Light {
    let towards = vec3(-1.0, -1.0, 0.0).normalize();
    let side = vec3(0.0, 0.0, 1.0);
    let across = side.cross(towards).normalize();
    Light::new(LightKind::Area(AreaLight {
        position: vec3(3.0, 3.0, 0.0),
        // Wound so the lamp faces the ball.
        half_u: across * 0.1,
        half_v: side * 0.1,
        radiance: Spectrum::splat(400.0),
        disc: false,
        two_sided: false,
        spread: std::f32::consts::PI,
        falloff: 0.0,
        fade: 0.0,
    }))
}

fn render(scene: SceneSnapshot, caustics: bool, passes: u32) -> Framebuffer {
    render_from(scene, caustics, passes, tequila_render_core::camera::Camera::look_at(vec3(0.0, 2.6, 2.4), vec3(0.0, -0.75, 0.0), Vec3::Y))
}

fn render_from(scene: SceneSnapshot, caustics: bool, passes: u32, camera: tequila_render_core::camera::Camera) -> Framebuffer {
    let device = Device::shared().expect("an Embree device");
    let intersector = EmbreeIntersector::build(&device, scene).expect("builds");
    let mut framebuffer = Framebuffer::new(SIZE, SIZE);
    let context = RenderContext {
        camera,
        config: IntegratorConfig { caustics, ..IntegratorConfig::product() },
        reject_fireflies: false,
        ..RenderContext::default()
    };
    // One sample a pass, as the viewport renders: every pass a fresh set of
    // photons and a smaller radius.
    for _ in 0..passes {
        render_pass(&intersector, &mut framebuffer, &context, &ProgressiveSchedule::default(), 1);
    }
    framebuffer
}

fn luminance(framebuffer: &Framebuffer, x: usize, y: usize) -> f32 {
    let c = framebuffer.pixel(x, y).mean();
    0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b
}

/// The mean over 8 × 8 blocks of the image.
fn blocks(framebuffer: &Framebuffer) -> Vec<f32> {
    let mut out = Vec::new();
    for by in (0..SIZE).step_by(8) {
        for bx in (0..SIZE).step_by(8) {
            let mut sum = 0.0;
            for y in by..by + 8 {
                for x in bx..bx + 8 {
                    sum += luminance(framebuffer, x, y);
                }
            }
            out.push(sum / 64.0);
        }
    }
    out
}

/// Under a uniform sky every path is one the path tracer can find, so a
/// long plain render is the answer. With caustics on, the light through the
/// ball onto the floor comes from photons instead, and the path tracer stops
/// counting it: the two must agree. Counted twice, the floor round the ball
/// comes out too bright; left out, too dark.
#[test]
fn caustics_neither_add_nor_lose_light_under_a_uniform_sky() {
    let sky = || Environment::uniform(Spectrum::splat(1.0));
    let reference = blocks(&render(scene(sky(), Vec::new()), false, 2048));
    let with = blocks(&render(scene(sky(), Vec::new()), true, 256));
    let mean = |v: &[f32]| v.iter().sum::<f32>() / v.len() as f32;
    let (a, b) = (mean(&reference), mean(&with));
    assert!((a - b).abs() / a < 0.03, "the whole image: {a} without, {b} with caustics");
    for (i, (r, w)) in reference.iter().zip(&with).enumerate() {
        assert!((r - w).abs() / r.max(1e-3) < 0.12, "block {i}: {r} without, {w} with caustics");
    }
}

/// The same for glass that is not quite smooth, as a CAD or OBJ export's
/// usually is: its light is traced as photons too, and the ball's own
/// surface stops sampling the lights past where they are read, so nothing
/// is counted twice there either.
#[test]
fn caustics_through_slightly_rough_glass_neither_add_nor_lose_light() {
    let sky = || Environment::uniform(Spectrum::splat(1.0));
    let rough = || tequila_materials::openpbr::Material { specular_roughness: 0.2, ..MaterialType::GlassSolid.defaults() };
    let reference = blocks(&render(scene_with(rough(), sky(), Vec::new()), false, 2048));
    let with = blocks(&render(scene_with(rough(), sky(), Vec::new()), true, 256));
    let mean = |v: &[f32]| v.iter().sum::<f32>() / v.len() as f32;
    let (a, b) = (mean(&reference), mean(&with));
    assert!((a - b).abs() / a < 0.03, "the whole image: {a} without, {b} with caustics");
    for (i, (r, w)) in reference.iter().zip(&with).enumerate() {
        assert!((r - w).abs() / r.max(1e-3) < 0.12, "block {i}: {r} without, {w} with caustics");
    }
}

/// A lamp through slightly rough glass, where the lamp's light through the
/// ball is most of what the floor beside it receives. The path tracer alone
/// finds that light here — the ball is rough enough for its surface to
/// sample the lamp — so a long plain render is the answer again, and a
/// caustic counted by the photons and by the ball's own light sampling as
/// well shows up as a patch of floor too bright.
#[test]
fn a_lamp_through_rough_glass_is_counted_once() {
    let dark = || Environment::uniform(Spectrum::splat(0.02));
    let rough = || tequila_materials::openpbr::Material { specular_roughness: 0.25, ..MaterialType::GlassSolid.defaults() };
    let camera = || tequila_render_core::camera::Camera::look_at(vec3(-2.6, 2.0, 2.2), vec3(-0.9, -0.75, 0.0), Vec3::Y);
    let reference = blocks(&render_from(scene_with(rough(), dark(), vec![lamp()]), false, 2048, camera()));
    let with = blocks(&render_from(scene_with(rough(), dark(), vec![lamp()]), true, 512, camera()));
    let brightest = reference.iter().cloned().fold(0.0f32, f32::max);
    for (i, (r, w)) in reference.iter().zip(&with).enumerate() {
        // Where there is light enough to compare.
        if *r > brightest * 0.2 {
            assert!((r - w).abs() / r < 0.15, "block {i}: {r} without, {w} with caustics");
        }
    }
}

/// A lamp's light through the ball lands as a focused spot on the open floor
/// beside it: a patch several pixels wide, brighter than the floor the lamp
/// lights directly, and even — not the few blazing pixels the path tracer
/// finds by chance, which is all there is with caustics off.
#[test]
fn a_lamp_through_glass_makes_a_bright_spot() {
    let dark = || Environment::uniform(Spectrum::splat(0.02));
    // Looking at the floor on the far side of the ball from the lamp.
    let camera = tequila_render_core::camera::Camera::look_at(vec3(-2.6, 2.0, 2.2), vec3(-0.9, -0.75, 0.0), Vec3::Y);
    let on = render_from(scene(dark(), vec![lamp()]), true, 64, camera);
    // The lamp has no geometry to be seen, so the brightest pixel is the
    // caustic's.
    let (mut best, mut at) = (0.0f32, (0, 0));
    for y in 1..SIZE - 1 {
        for x in 1..SIZE - 1 {
            let l = luminance(&on, x, y);
            if l > best {
                (best, at) = (l, (x, y));
            }
        }
    }
    let mut around = 0.0;
    for y in at.1 - 1..=at.1 + 1 {
        for x in at.0 - 1..=at.0 + 1 {
            around += luminance(&on, x, y) / 9.0;
        }
    }
    // Floor the lamp lights directly, in front of the ball.
    let open = luminance(&on, SIZE - 4, 4);
    assert!(open > 0.0, "the open floor is lit");
    assert!(around > open * 3.0, "no caustic: {around} around the brightest pixel against open floor {open}");
    assert!(around > best * 0.25, "the brightest pixel ({best}) stands alone: a firefly, not a spot ({around})");
}

/// The same photons however many threads trace them, so a render is the same
/// on any machine (`docs/01` §4.6).
#[test]
fn caustics_are_the_same_on_any_number_of_threads() {
    let picture = |threads: usize| {
        let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap();
        pool.install(|| render(scene(Environment::uniform(Spectrum::splat(0.02)), vec![lamp()]), true, 3))
    };
    let (one, four) = (picture(1), picture(4));
    for y in 0..SIZE {
        for x in 0..SIZE {
            assert_eq!(one.pixel(x, y).mean(), four.pixel(x, y).mean(), "pixel {x},{y}");
        }
    }
}


/// A shadow-catching floor with its shadows off leaves the picture alone
/// - it is there for its reflection, if for anything - and that is true of
/// the light a glass focuses onto it too, as Cycles has it, where such a
/// floor is not seen at all. With shadows on, the caustic is on the floor.
#[test]
fn a_floor_without_shadows_shows_no_caustic() {
    let dark = || Environment::uniform(Spectrum::splat(0.02));
    let camera = tequila_render_core::camera::Camera::look_at(vec3(-2.6, 2.0, 2.2), vec3(-0.9, -0.75, 0.0), Vec3::Y);
    let on_catcher = |shadows: bool| {
        let mut scene = scene(dark(), vec![lamp()]);
        scene.instances[1].shadow_catcher = Some(tequila_render_core::scene::ShadowCatcher { shadows, ..Default::default() });
        scene
    };
    let brightest = |framebuffer: &Framebuffer| {
        (1..SIZE - 1).flat_map(|y| (1..SIZE - 1).map(move |x| (x, y))).map(|(x, y)| luminance(framebuffer, x, y)).fold(0.0f32, f32::max)
    };
    // The floor's own picture without photons, to measure against.
    let plain = brightest(&render_from(on_catcher(false), false, 32, camera));
    let without = brightest(&render_from(on_catcher(false), true, 32, camera));
    let with = brightest(&render_from(on_catcher(true), true, 32, camera));
    assert!(without < plain * 1.5 + 0.05, "a floor without shadows caught a caustic: {without} against {plain} without photons");
    assert!(with > without * 3.0, "a floor with shadows lost its caustic: {with} against {without}");
}

/// A lamp's caustic on the floor is in the Caustics pass, and the
/// first-bounce components still add up to the picture. With a lamp alone the
/// path tracer finds no caustic through glass, so what caustics add to Beauty
/// is the photons'; read before the floor's own event, it was in Beauty and
/// in no component.
#[test]
fn a_caustic_is_in_the_caustics_pass() {
    use tequila_render_core::aov::{AovSet, LightPathPass};
    use tequila_render_core::framebuffer::AovBuffers;
    use tequila_render_cpu::render_pass_with_aovs;

    let mut set = AovSet::standard();
    set.light_paths.push(LightPathPass::new("Glossy", "C<RG>.*L").unwrap());
    set.cryptomatte = false;
    let index = |name: &str| set.light_paths.iter().position(|pass| pass.name == name).unwrap();
    let totals = |caustics: bool| {
        let device = Device::shared().expect("an Embree device");
        let intersector = EmbreeIntersector::build(&device, scene(Environment::uniform(Spectrum::ZERO), vec![lamp()])).expect("builds");
        let mut framebuffer = Framebuffer::new(SIZE, SIZE);
        let mut aovs = AovBuffers::new(SIZE, SIZE, &set);
        let context = RenderContext {
            camera: tequila_render_core::camera::Camera::look_at(vec3(0.0, 2.6, 2.4), vec3(0.0, -0.75, 0.0), Vec3::Y),
            config: IntegratorConfig { caustics, ..IntegratorConfig::product() },
            reject_fireflies: false,
            ..RenderContext::default()
        };
        for _ in 0..64 {
            render_pass_with_aovs(&intersector, &mut framebuffer, Some((&mut aovs, &set)), &context, &ProgressiveSchedule::default(), 1);
        }
        let samples = framebuffer.min_samples();
        let total = |name: &str| -> f64 {
            let pass = index(name);
            (0..SIZE).flat_map(|y| (0..SIZE).map(move |x| (x, y))).map(|(x, y)| aovs.passes.mean(pass, x, y, samples).luminance() as f64).sum()
        };
        let parts = ["Diffuse", "Reflection", "Refraction", "Glossy"].map(|name| total(name)).iter().sum::<f64>();
        (total("Beauty"), total("Caustics"), parts)
    };
    let (plain, _, _) = totals(false);
    let (beauty, caustic, parts) = totals(true);
    assert!(beauty > plain * 1.02, "caustics added nothing: {plain} without, {beauty} with");
    assert!(caustic > 0.5 * (beauty - plain), "the Caustics pass holds {caustic} of the {} the photons brought", beauty - plain);
    assert!((parts - beauty).abs() < 1e-3 * beauty, "the components add up to {parts}, the picture to {beauty}");
}

/// Two glass balls side by side over the floor, for a beam onto one of them.
fn two_balls(lights: Vec<Light>) -> SceneSnapshot {
    let mut scene = scene(Environment::uniform(Spectrum::ZERO), lights);
    for (index, x) in [(0, -1.4), (2, 1.4)] {
        let ball = Instance::new(InstanceId(index), MeshId(0), MaterialId(0)).with_transform(Transform::translation(vec3(x, 0.0, 0.0)));
        if index == 0 {
            scene.instances[0] = ball;
        } else {
            scene.instances.push(ball);
        }
    }
    scene
}

/// The light a floor gets through the glass, summed over the picture from
/// above: what caustics add to it.
fn through_the_glass(lights: Vec<Light>) -> f32 {
    let camera = tequila_render_core::camera::Camera::look_at(vec3(0.0, 7.0, 0.6), vec3(0.0, -0.75, 0.0), Vec3::Y);
    let sum = |caustics: bool| {
        let picture = render_from(two_balls(lights.clone()), caustics, 64, camera);
        (0..SIZE).flat_map(|y| (0..SIZE).map(move |x| (x, y))).map(|(x, y)| luminance(&picture, x, y)).sum::<f32>()
    };
    sum(true) - sum(false)
}

/// A spotlight onto one ball of two, past the middle of all the glass there
/// is, throws that ball's caustic. What a lamp sends to that middle alone was
/// what its photons were given by: a beam that missed it was sent none, and
/// a rainbow through a prism at one side of the picture was not there. As
/// bright as a beam wide enough to take in the middle too, which was right.
#[test]
fn a_beam_past_the_middle_of_the_glass_throws_its_caustic() {
    let beam = |outer: f32| {
        let position = vec3(-1.4, 6.0, 0.0);
        Light::new(LightKind::Spot(tequila_render_core::light::SpotLight {
            position,
            direction: -Vec3::Y,
            intensity: Spectrum::splat(200.0),
            inner_angle: outer,
            outer_angle: outer,
            falloff: 1.0,
        }))
    };
    // Onto the whole of the one ball and none of the other, which a beam to
    // the middle of the two and past it takes in.
    let (narrow, wide) = (through_the_glass(vec![beam(0.101)]), through_the_glass(vec![beam(0.235)]));
    assert!(wide > 1.0, "the wide beam throws no caustic: {wide}");
    assert!((narrow / wide - 1.0).abs() < 0.05, "the narrow beam's caustic is {narrow} against the wide one's {wide}");
}

/// A lamp that shows in reflections and lights nothing diffusely throws no
/// light on a matte floor through glass either, as it throws none straight on
/// it (`docs/01` §5.4).
#[test]
fn a_lamp_kept_to_reflections_throws_no_caustic() {
    let planned = |diffuse: bool| {
        let mut lamp = lamp();
        lamp.visibility.diffuse = diffuse;
        let device = Device::shared().expect("an Embree device");
        let intersector = EmbreeIntersector::build(&device, scene(Environment::uniform(Spectrum::ZERO), vec![lamp])).expect("builds");
        tequila_render_core::integrator::caustics::plan(&intersector).is_some()
    };
    assert!(planned(true), "the lamp throws no caustic at all");
    assert!(!planned(false), "a lamp kept to reflections sends photons");
}

/// Photons strewn evenly over a floor read as even light however thick they
/// lie: a reading is narrower where there are many, for a sharp edge, and
/// must be neither brighter nor darker for it.
#[test]
fn a_reading_narrowed_to_the_photons_it_needs_is_as_bright() {
    use tequila_render_core::integrator::caustics::{CausticMap, Photon};
    let device = Device::shared().expect("an Embree device");
    let intersector = EmbreeIntersector::build(&device, scene(Environment::uniform(Spectrum::ZERO), Vec::new())).expect("builds");
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut random = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 40) as f32 / (1u64 << 24) as f32
    };
    let radius = 0.1;
    // How many a reading as wide as the pass's radius would find.
    for found in [2.0f32, 8.0, 16.0, 24.0, 40.0, 100.0, 400.0, 2000.0] {
        let per_area = found / (std::f32::consts::PI * radius * radius);
        let side = (300_000.0 / per_area).sqrt().clamp(2.0, 40.0);
        let count = (per_area * side * side) as usize;
        let power = Spectrum::splat(1.0 / per_area);
        let photons = (0..count).map(|_| Photon { position: vec3(random() * side, 0.0, random() * side), normal: Vec3::Y, from: Vec3::Y, power }).collect();
        let map = CausticMap::build(&intersector, photons, radius);
        const READINGS: usize = 20_000;
        let mean = (0..READINGS)
            .map(|_| {
                let at = vec3(radius + random() * (side - 2.0 * radius), 0.0, radius + random() * (side - 2.0 * radius));
                map.estimate(at, Vec3::Y, |_| Spectrum::ONE).g as f64
            })
            .sum::<f64>()
            / READINGS as f64;
        println!("{found} photons within the radius: read at {mean:.4} of the light there");
        assert!((mean - 1.0).abs() < 0.03, "{found} photons within the radius read as {mean:.4} of the light there");
    }
}
