//! The light glass and metal throw on the floor, as a picture of the floor
//! (`integrator::floor_light`), against a small ray tracer of this file's own
//! that knows spheres, Snell and Fresnel and nothing of Tequila: how much
//! light there is on the floor, that none of it is counted twice, and where
//! it goes.

use tequila_core::ids::{InstanceId, MaterialId, MeshId};
use tequila_core::math::{vec2, vec3, Transform, Vec2, Vec3};
use tequila_core::spectrum::Spectrum;
use tequila_materials::material_type::MaterialType;
use tequila_materials::openpbr::Material;
use tequila_render_core::environment::Environment;
use tequila_render_core::integrator::floor_light::{self, Detail, FloorLight};
use tequila_render_core::light::{AreaLight, Light, LightKind, LightSet};
use tequila_render_core::scene::{Instance, SceneSnapshot, ShadowCatcher};
use tequila_render_core::settings::{CausticsMethod, IntegratorConfig};
use std::sync::Arc;

/// Enough to measure by, in a second or so.
const DETAIL: Detail = Detail { dots: 512 * 512, landed: 6_000_000, sent: 16 << 20 };

const FLOOR: f32 = -0.75;

#[derive(Clone, Copy)]
struct Ball {
    centre: Vec3,
    radius: f32,
    glass: bool,
}

const GLASS_INDEX: f32 = 1.5;

fn glass() -> Material {
    let mut glass = MaterialType::GlassSolid.defaults();
    glass.specular_roughness = 0.0;
    glass.specular_ior = GLASS_INDEX;
    glass.transmission_color = Spectrum::ONE;
    glass
}

/// Balls over a floor that catches shadows.
fn scene(balls: &[Ball], glass: Material, environment: Environment, lights: Vec<Light>) -> SceneSnapshot {
    let floor = tequila_render_core::scene::Mesh::new(
        vec![vec3(-6.0, FLOOR, -6.0), vec3(6.0, FLOOR, -6.0), vec3(6.0, FLOOR, 6.0), vec3(-6.0, FLOOR, 6.0)],
        vec![0, 2, 1, 0, 3, 2],
    )
    .with_normals(vec![Vec3::Y; 4]);
    let mut metal = MaterialType::Metal.defaults();
    metal.specular_roughness = 0.0;
    let mut meshes = vec![Arc::new(floor)];
    let mut ground = Instance::new(InstanceId(0), MeshId(0), MaterialId(0)).with_transform(Transform::IDENTITY);
    ground.shadow_catcher = Some(ShadowCatcher::default());
    let mut instances = vec![ground];
    for (i, ball) in balls.iter().enumerate() {
        let id = i as u32 + 1;
        meshes.push(Arc::new(tequila_scene::demo::uv_sphere(ball.radius, 256, 128)));
        let at = Transform::from_matrix(tequila_core::math::Mat4::translation(ball.centre)).unwrap();
        instances.push(Instance::new(InstanceId(id), MeshId(id), MaterialId(if ball.glass { 1 } else { 2 })).with_transform(at));
    }
    SceneSnapshot::new(meshes, instances, vec![MaterialType::Diffuse.defaults(), glass, metal], Arc::new(environment)).with_lights(Arc::new(LightSet::new(lights)))
}

fn config() -> IntegratorConfig {
    IntegratorConfig { caustics: true, caustics_method: CausticsMethod::Photons, ..IntegratorConfig::product() }
}

fn light_on(scene: &SceneSnapshot) -> Option<FloorLight> {
    tequila_render_cpu::floor_light(scene, &config(), false, DETAIL, None, &|| false).expect("traces")
}

/// The mean over a square of the floor.
fn around(light: &FloorLight, x: f32, z: f32, half: f32, of: fn(Spectrum) -> f32) -> f32 {
    let side = 24;
    let mut sum = 0.0;
    for i in 0..side * side {
        let (a, b) = ((i % side) as f32 + 0.5, (i / side) as f32 + 0.5);
        sum += of(light.at(x + (a / side as f32 * 2.0 - 1.0) * half, z + (b / side as f32 * 2.0 - 1.0) * half));
    }
    sum / (side * side) as f32
}

/// A few numbers after one another, spread well enough.
struct Chance(u64);

impl Chance {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }
}

fn nearest(balls: &[Ball], from: Vec3, along: Vec3) -> Option<(f32, usize)> {
    let hits = balls.iter().enumerate().filter_map(|(i, ball)| {
        let to = ball.centre - from;
        let middle = to.dot(along);
        let half = ball.radius * ball.radius - (to.dot(to) - middle * middle);
        if half <= 0.0 {
            return None;
        }
        [middle - half.sqrt(), middle + half.sqrt()].into_iter().find(|&t| t > 1e-4).map(|t| (t, i))
    });
    hits.min_by(|a, b| a.0.total_cmp(&b.0))
}

/// How much of a mirror glass is, light coming from `from` into `into`.
fn fresnel(cos: f32, from: f32, into: f32) -> Option<(f32, f32)> {
    let sine = (from / into).powi(2) * (1.0 - cos * cos);
    if sine >= 1.0 {
        return None;
    }
    let onward = (1.0 - sine).sqrt();
    let across = (from * cos - into * onward) / (from * cos + into * onward);
    let along = (into * cos - from * onward) / (into * cos + from * onward);
    Some((0.5 * (across * across + along * along), onward))
}

/// Follow a ray to where it leaves: the way it goes then, its weight, and
/// whether anything turned it. `None` for one that comes back to the floor.
fn follow(balls: &[Ball], mirror: f32, mut at: Vec3, mut along: Vec3, chance: &mut Chance) -> Result<(Vec3, f32, bool), (Vec3, f32, bool)> {
    let (mut weight, mut turned) = (1.0, false);
    for _ in 0..64 {
        let hit = nearest(balls, at, along);
        if along.y < 0.0 {
            let floor = (FLOOR - at.y) / along.y;
            if hit.is_none_or(|(t, _)| t > floor) {
                return Err((at + along * floor, weight, turned));
            }
        }
        let Some((t, which)) = hit else { return Ok((along, weight, turned)) };
        turned = true;
        at = at + along * t;
        let ball = balls[which];
        let outward = (at - ball.centre).normalize();
        let inside = outward.dot(along) > 0.0;
        let normal = if inside { -outward } else { outward };
        let cos = -normal.dot(along);
        let thrown_back = along + normal * (2.0 * cos);
        if !ball.glass {
            weight *= mirror;
            along = thrown_back;
            continue;
        }
        let (from, into) = if inside { (GLASS_INDEX, 1.0) } else { (1.0, GLASS_INDEX) };
        along = match fresnel(cos, from, into) {
            Some((share, onward)) if chance.next() >= share => (along * (from / into) + normal * (from / into * cos - onward)).normalize(),
            _ => thrown_back,
        };
    }
    Ok((along, 0.0, true))
}

/// The light an even sky of one brings to a place on the floor by way of the
/// balls, as a share of what an open floor gets; and the light it brings
/// straight there.
fn from_an_even_sky(balls: &[Ball], mirror: f32, x: f32, z: f32, half: f32, rays: u32) -> (f32, f32) {
    let mut chance = Chance(0x9E37_79B9_7F4A_7C15);
    let (mut by_the_balls, mut straight) = (0.0f64, 0.0f64);
    for _ in 0..rays {
        let at = vec3(x + (chance.next() * 2.0 - 1.0) * half, FLOOR, z + (chance.next() * 2.0 - 1.0) * half);
        let (out, turn) = (chance.next().sqrt(), chance.next() * std::f32::consts::TAU);
        let along = vec3(out * turn.cos(), (1.0 - out * out).max(0.0).sqrt(), out * turn.sin());
        if let Ok((_, weight, turned)) = follow(balls, mirror, at, along, &mut chance) {
            *(if turned { &mut by_the_balls } else { &mut straight }) += f64::from(weight);
        }
    }
    ((by_the_balls / f64::from(rays)) as f32, (straight / f64::from(rays)) as f32)
}

/// Under an even sky the light through a glass ball is all the light the ball
/// keeps from the floor, but for what the floor itself sends there; and so
/// for two balls so near that the light sent at the one meets the other. Left
/// out, the floor is dark under them; counted twice, brighter than in the
/// open.
#[test]
fn an_even_sky_comes_through_glass_whole() {
    let one = [Ball { centre: Vec3::ZERO, radius: 0.6, glass: true }];
    let two = [Ball { centre: vec3(-0.45, -0.2, 0.0), radius: 0.5, glass: true }, Ball { centre: vec3(0.5, -0.3, 0.2), radius: 0.4, glass: true }];
    let near_and_far = [Ball { centre: vec3(-1.6, 0.0, 0.0), radius: 0.5, glass: true }, Ball { centre: vec3(1.6, -0.3, 0.3), radius: 0.3, glass: true }];
    for (name, balls) in [("one ball", &one[..]), ("two that touch", &two[..]), ("two apart", &near_and_far[..])] {
        let light = light_on(&scene(balls, glass(), Environment::uniform(Spectrum::ONE), Vec::new())).expect("there is light");
        for (x, z) in [(0.0, 0.0), (0.35, 0.0), (0.0, 0.7), (-1.5, 0.1), (1.6, 0.3), (0.9, -0.9)] {
            let (through, straight) = from_an_even_sky(balls, 1.0, x, z, 0.08, 200_000);
            let found = around(&light, x, z, 0.08, |c| c.g);
            assert!((found - through).abs() < 0.02, "{name} at {x}, {z}: {found} of the open light by way of the glass, and it is {through}");
            assert!(found + straight < 1.02, "{name} at {x}, {z}: {found} by the glass and {straight} straight are more than there is");
        }
    }
}

/// What a metal ball throws beside it, under an even sky: all it keeps from
/// the floor and does not throw back there, in the metal's own colour.
#[test]
fn a_metal_ball_throws_its_colour_beside_it() {
    use tequila_materials::bsdf::Bsdf;
    let balls = [Ball { centre: vec3(0.0, -0.1, 0.0), radius: 0.6, glass: false }];
    let mut scene = scene(&balls, glass(), Environment::uniform(Spectrum::ONE), Vec::new());
    scene.materials[2].base_color = Spectrum { r: 0.9, g: 0.6, b: 0.2 };
    // The least and the most of a colour the metal throws, whichever way the
    // light comes.
    let metal = scene.materials[2].bsdf(0.0);
    let thrown: Vec<Spectrum> = (1..=40)
        .map(|i| {
            let cos = i as f32 / 40.0;
            let from = vec3((1.0 - cos * cos).sqrt(), 0.0, cos);
            let draw = |i: u32| metal.sample(from, tequila_core::math::vec2((i as f32 + 0.5) / 64.0, ((i * 37) % 64) as f32 / 64.0), (i as f32 + 0.5) / 64.0);
            (0..64).filter_map(draw).fold(Spectrum::ZERO, |sum, s| sum + s.throughput_weight()) * (1.0 / 64.0)
        })
        .collect();
    let range = |of: fn(&Spectrum) -> f32| thrown.iter().map(of).fold((f32::INFINITY, 0.0f32), |(low, high), v| (low.min(v), high.max(v)));
    let light = light_on(&scene).expect("there is light");
    for (x, z) in [(0.65, 0.0), (0.0, 0.9), (-0.4, 0.3)] {
        let (all, _) = from_an_even_sky(&balls, 1.0, x, z, 0.08, 400_000);
        let (red, blue) = (around(&light, x, z, 0.08, |c| c.r) / all, around(&light, x, z, 0.08, |c| c.b) / all);
        for (name, found, (low, high)) in [("red", red, range(|c| c.r)), ("blue", blue, range(|c| c.b))] {
            assert!(found > low * 0.97 && found < high * 1.03, "{name} at {x}, {z}: {found} of the light that met the ball, and the metal throws {low} to {high}");
        }
        assert!(red > blue * 1.3, "at {x}, {z}: {red} of the red and {blue} of the blue");
    }
}

/// A lamp a little across, far off, facing `at`.
fn lamp(from: Vec3, at: Vec3) -> Light {
    let towards = (at - from).normalize();
    let side = towards.cross(vec3(0.0, 0.0, 1.0)).normalize();
    let across = side.cross(towards).normalize();
    let half = 0.15;
    Light::new(LightKind::Area(AreaLight {
        position: from,
        half_u: side * half,
        half_v: across * half,
        radiance: Spectrum::splat(400.0),
        disc: false,
        two_sided: true,
        spread: std::f32::consts::PI,
        falloff: 0.0,
        fade: 0.0,
    }))
}

/// A lamp's light through a glass ball lands where Snell's law sends it, as
/// bright: ring by ring round the brightest place, by rays shot from the lamp
/// here.
#[test]
fn a_lamps_light_through_a_ball_lands_where_it_should() {
    let balls = [Ball { centre: Vec3::ZERO, radius: 0.6, glass: true }];
    let from = vec3(3.0, 5.0, 0.0);
    let light = light_on(&scene(&balls, glass(), Environment::uniform(Spectrum::ZERO), vec![lamp(from, Vec3::ZERO)])).expect("there is light");
    // The light through the ball's middle goes straight on.
    let focus = from * (FLOOR / from.y);
    let rings = [0.05f32, 0.1, 0.2, 0.35, 0.6];
    let mut expected = vec![0.0f64; rings.len()];
    let towards = (Vec3::ZERO - from).normalize();
    let side = towards.cross(vec3(0.0, 0.0, 1.0)).normalize();
    let across = side.cross(towards).normalize();
    let mut chance = Chance(0x1234_5678_9ABC_DEF1);
    let rays = 3_000_000;
    // Rays from the lamp to a disc across the ball, each with the light that
    // goes along it, over the light onto a floor without the ball.
    let reach = 0.62f32;
    for _ in 0..rays {
        let start = from + side * ((chance.next() * 2.0 - 1.0) * 0.15) + across * ((chance.next() * 2.0 - 1.0) * 0.15);
        let (out, turn) = (chance.next().sqrt() * reach, chance.next() * std::f32::consts::TAU);
        let aim = side * (out * turn.cos()) + across * (out * turn.sin());
        let way = aim - start;
        let along = way.normalize();
        let cos = along.dot(towards);
        // Radiance times the lamp's area (here one over it), times the solid
        // angle the disc's piece has from there.
        let flux = cos * cos / way.dot(way) * std::f32::consts::PI * reach * reach;
        if let Err((at, weight, true)) = follow(&balls, 1.0, start, along, &mut chance) {
            let off = at - focus;
            let off = (off.x * off.x + off.z * off.z).sqrt();
            for (ring, sum) in rings.iter().zip(&mut expected) {
                if off < *ring {
                    *sum += f64::from(flux * weight) / f64::from(rays);
                }
            }
        }
    }
    // The open floor's light there, by the same measure.
    let open = |at: Vec3| {
        let way = at - from;
        let along = way.normalize();
        along.dot(towards) * -along.y / way.dot(way)
    };
    let side = 1200;
    let mut found = vec![0.0f64; rings.len()];
    let half = 0.65f32;
    let dot = 2.0 * half / side as f32;
    for i in 0..side * side {
        let (x, z) = (((i % side) as f32 + 0.5) * dot - half, ((i / side) as f32 + 0.5) * dot - half);
        let off = (x * x + z * z).sqrt();
        if off >= half {
            continue;
        }
        let at = focus + vec3(x, 0.0, z);
        let there = f64::from(light.at(at.x, at.z).g * open(vec3(at.x, FLOOR, at.z)) * dot * dot);
        for (ring, sum) in rings.iter().zip(&mut found) {
            if off < *ring {
                *sum += there;
            }
        }
    }
    for ((ring, found), expected) in rings.iter().zip(&found).zip(&expected) {
        assert!((found / expected - 1.0).abs() < 0.04, "within {ring}: {found:.5} of light, and it is {expected:.5}");
    }
    let brightest = around(&light, focus.x, focus.z, 0.02, |c| c.g);
    assert!(brightest > 3.0, "the ball focuses the lamp to {brightest} times the open light");
}

/// The same picture however many threads trace it.
#[test]
fn the_light_is_the_same_on_any_number_of_threads() {
    let balls = [Ball { centre: Vec3::ZERO, radius: 0.6, glass: true }];
    let scene = scene(&balls, glass(), Environment::uniform(Spectrum::ONE), vec![lamp(vec3(3.0, 5.0, 0.0), Vec3::ZERO)]);
    let few = Detail { dots: 128 * 128, landed: 400_000, sent: 2 << 20 };
    let on = |threads: usize| {
        let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap();
        pool.install(|| tequila_render_cpu::floor_light(&scene, &config(), false, few, None, &|| false).unwrap().expect("there is light"))
    };
    let (one, many) = (on(1), on(7));
    assert!(one == many, "one thread and seven trace different light");
}

/// Glass with no colour and nothing solid to it, a pane, turns nothing aside:
/// what goes straight through is the shadow rays', and only its reflection is
/// thrown. A scene with nothing that throws light has no picture, and a floor
/// that shows no shadows none either.
#[test]
fn only_what_is_turned_aside_is_thrown() {
    use floor_light::Throws;
    let balls = [Ball { centre: Vec3::ZERO, radius: 0.6, glass: true }];
    let sky = || Environment::uniform(Spectrum::ONE);
    let mut pane = MaterialType::Glass.defaults();
    pane.specular_roughness = 0.0;
    let thin = scene(&balls, pane, sky(), Vec::new());
    assert_eq!(floor_light::throws(&thin, MaterialId(1), false), Throws::Reflected);
    let light = light_on(&thin).expect("its reflection");
    let under = around(&light, 0.0, 0.0, 0.1, |c| c.g);
    assert!(under < 0.5, "under a thin shell {under} of the light is said to be turned aside");
    let paint = scene(&balls, MaterialType::Diffuse.defaults(), sky(), Vec::new());
    assert_eq!(floor_light::throws(&paint, MaterialId(1), true), Throws::Nothing);
    assert!(light_on(&paint).is_none(), "paint throws nothing");
    let mut shadowless = scene(&balls, glass(), sky(), Vec::new());
    shadowless.instances[0].shadow_catcher = Some(ShadowCatcher { shadows: false, ..ShadowCatcher::default() });
    assert!(light_on(&shadowless).is_none(), "a floor without shadows shows no light among them");
}

/// Every renderer and the light's own picture ask how bright the open floor
/// is, from many threads at once, and the first of them on a new sky. Each
/// waited for the others, and a render stood still for good.
#[test]
fn the_skys_light_can_be_asked_for_from_every_thread_at_once() {
    use rayon::prelude::*;
    let (done, wait) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for _ in 0..200 {
            let sky = Environment::uniform(Spectrum::ONE);
            let all: Vec<Spectrum> = (0..256).into_par_iter().map(|_| sky.light_onto_a_floor()).collect();
            assert!(all.iter().all(|l| (l.g / std::f32::consts::PI - 1.0).abs() < 1e-3), "{:?}", all[0]);
        }
        let _ = done.send(());
    });
    wait.recv_timeout(std::time::Duration::from_secs(60)).expect("the threads wait for one another");
}

/// Glass standing on the floor has its underside where the floor is: a ray
/// from inside it has to meet the underside first, always, or the glass shows
/// the floor in stripes.
#[test]
fn a_documents_floor_is_a_hair_below_what_stands_on_it() {
    let mut document = tequila_scene::document::SceneDocument::default();
    document.environment.ground.enabled = true;
    document.environment.ground.size = 4.0;
    let mut cache = tequila_scene::snapshot::MeshCache::default();
    let (scene, _) = tequila_scene::snapshot::snapshot(&document, Arc::new(Environment::uniform(Spectrum::ONE)), &mut cache);
    let ground = scene.ground().expect("a floor");
    let mesh = &scene.meshes[scene.instances[ground].mesh.index()];
    let gap = SceneSnapshot::floor_gap(mesh);
    let height = scene.ground_height().expect("its height");
    assert!(gap > 0.0 && (height + gap).abs() < gap * 1e-3, "the floor is at {height}, and is to be {gap} below nought");
    assert!(SceneSnapshot::floor_to_lower(mesh) < gap * 1e-3, "and is not lowered again");
    let at_nought = tequila_scene::demo::ground_plane(2.0);
    let whole = SceneSnapshot::floor_gap(&at_nought);
    assert_eq!(SceneSnapshot::floor_to_lower(&at_nought), whole, "one modelled at nought is lowered whole");
}

/// Where a ray straight down onto the slope of a wedge whose sides are
/// `outline`, `across` its width, comes to the floor, and how much of it by
/// each way through: what a side throws back goes on inside.
fn through_the_wedge(outline: [Vec2; 4], index: f32, across: f32) -> Vec<(f32, f32)> {
    // Out of each side, the way it faces.
    let faces = |side: usize| {
        let along = outline[(side + 1) % 4] - outline[side];
        vec2(along.y, -along.x) * (1.0 / along.length())
    };
    let bent = |d: Vec2, n: Vec2, from: f32, into: f32| {
        let cos = -d.dot(n);
        let ratio = from / into;
        let k = 1.0 - ratio * ratio * (1.0 - cos * cos);
        (k > 0.0).then(|| d * ratio + n * (ratio * cos - k.sqrt()))
    };
    let back = |cos: f32, from: f32, into: f32| fresnel(cos, from, into).map_or(1.0, |(back, _)| back);
    let mut at = outline[3] + (outline[2] - outline[3]) * across;
    let slope = faces(2);
    let down = vec2(0.0, -1.0);
    let mut weight = 1.0 - back(-down.dot(slope), 1.0, index);
    let mut d = bent(down, slope, 1.0, index).expect("into glass there is always a way");
    let mut out = Vec::new();
    for _ in 0..40 {
        // The side it meets next is the nearest of those it is going out by.
        let (t, side) = (0..4)
            .filter(|&side| d.dot(faces(side)) > 1e-6)
            .map(|side| ((outline[side] - at).dot(faces(side)) / d.dot(faces(side)), side))
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .expect("a way out");
        at = at + d * t;
        let n = -faces(side);
        let thrown = back(-d.dot(n), index, 1.0);
        if let Some(gone) = bent(d, n, index, 1.0).filter(|gone| gone.y < -1e-3) {
            out.push((at.x + gone.x * (at.y - FLOOR) / -gone.y, weight * (1.0 - thrown)));
        }
        weight *= thrown;
        d = d - n * (2.0 * d.dot(n));
        if weight < 1e-5 {
            break;
        }
    }
    out
}

/// Sunlight straight down through a wedge of glass that disperses lands
/// beside the wedge, each colour as far along as Snell's law sends it, and is
/// white altogether.
#[test]
fn a_wedge_parts_sunlight_into_its_colours() {
    const ABBE: f32 = 12.0;
    let slope = 30.0f32.to_radians();
    let (half, low) = (0.3f32, 0.4f32);
    // The wedge: flat below, and above it rises along x.
    let rise = 2.0 * half * slope.tan();
    let corner = |x: f32, top: bool, z: f32| vec3(x, if top { low + 0.02 + (x + half) / (2.0 * half) * rise } else { low }, z);
    let quads = [
        [corner(-half, true, -half), corner(-half, true, half), corner(half, true, half), corner(half, true, -half)],
        [corner(-half, false, -half), corner(half, false, -half), corner(half, false, half), corner(-half, false, half)],
        [corner(-half, false, half), corner(half, false, half), corner(half, true, half), corner(-half, true, half)],
        [corner(half, false, -half), corner(-half, false, -half), corner(-half, true, -half), corner(half, true, -half)],
        [corner(half, false, half), corner(half, false, -half), corner(half, true, -half), corner(half, true, half)],
        [corner(-half, false, -half), corner(-half, false, half), corner(-half, true, half), corner(-half, true, -half)],
    ];
    let (mut positions, mut normals, mut indices) = (Vec::new(), Vec::new(), Vec::new());
    for quad in quads {
        let first = positions.len() as u32;
        let normal = (quad[1] - quad[0]).cross(quad[2] - quad[0]).normalize();
        positions.extend(quad);
        normals.extend([normal; 4]);
        indices.extend([0, 1, 2, 0, 2, 3].map(|i| first + i));
    }
    let glass = Material { transmission_dispersion_abbe: ABBE, ..glass() };
    let ball = [Ball { centre: Vec3::ZERO, radius: 0.1, glass: true }];
    let mut scene = scene(&ball, glass, Environment::uniform(Spectrum::ZERO), vec![lamp(vec3(0.0, 60.0, 0.0), Vec3::ZERO)]);
    scene.meshes[1] = Arc::new(tequila_render_core::scene::Mesh::new(positions, indices).with_normals(normals));
    let light = light_on(&scene).expect("there is light");

    // How much of each colour lands, and where.
    let (mut all, mut along) = ([0.0f64; 3], [0.0f64; 3]);
    let step = 0.005;
    for i in 0..1600 {
        for j in 0..160 {
            let (x, z) = ((i as f32 + 0.5) * step - 4.0, (j as f32 + 0.5) * step - 0.4);
            let found = light.at(x, z).to_array();
            for c in 0..3 {
                all[c] += f64::from(found[c]);
                along[c] += f64::from(found[c] * x);
            }
        }
    }
    // And where Snell's and Fresnel's laws have each, by every way there is
    // through the wedge.
    let outline = [vec2(-half, low), vec2(half, low), vec2(half, low + 0.02 + rise), vec2(-half, low + 0.02)];
    let (mut due, mut share) = ([0.0f64; 3], [0.0f64; 3]);
    for i in 0..400 {
        let (wavelength, colour) = tequila_render_core::spectral::alone_within((i as f32 + 0.5) / 400.0);
        let index = tequila_materials::dispersion::ior_at(GLASS_INDEX, ABBE, wavelength);
        for place in 0..100 {
            let across = (place as f32 + 0.5) / 100.0;
            for (lands, weight) in through_the_wedge(outline, index, across) {
                for (c, colour) in colour.to_array().into_iter().enumerate() {
                    due[c] += f64::from(colour * weight * lands);
                    share[c] += f64::from(colour * weight);
                }
            }
        }
    }
    let found = [0, 1, 2].map(|c| along[c] / all[c]);
    let due = [0, 1, 2].map(|c| due[c] / share[c]);
    println!("red, green and blue land at {found:.4?}, and Snell's law has them at {due:.4?}; of light {:.3?}", all.map(|a| a / all[1]));
    assert!(due[2] - due[0] > 0.02, "the glass hardly parts them: {due:?}");
    for c in 0..3 {
        assert!((found[c] - due[c]).abs() < 0.05 * (due[2] - due[0]), "colour {c} lands at {:.4}, and Snell's law has it at {:.4}", found[c], due[c]);
        assert!((all[c] / all[1] - 1.0).abs() < 0.02, "the light is tinted: {all:?}");
    }
}
