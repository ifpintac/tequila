//! What a mirror shows of a shadow-catching floor, in Cycles.
//!
//! A mirror used to look straight past the floor, at the environment below
//! the horizon: a chrome ball stood in its own shadow and showed a floor with
//! none on it (`translate::floor`). It is to show what is past the floor
//! times the share of the open floor's light that reaches the place, which
//! under an even sky and beside a black ball is known in full: the sky less
//! the ball's part of it, weighed by the cosine.
//!
//! Skipped where Cycles is not installed.

mod device;

use std::sync::Arc;
use tequila_core::ids::{InstanceId, MaterialId, MeshId};
use tequila_core::math::{vec2, vec3, Transform, Vec3};
use tequila_core::spectrum::Spectrum;
use tequila_materials::openpbr::Material;
use tequila_render_core::camera::Camera;
use tequila_render_core::environment::Environment;
use tequila_render_core::light::{AreaLight, DistantLight, Light, LightKind, LightSet, PointLight, SpotLight};
use tequila_render_core::integrator::floor_light::{FloorLight, Patch};
use tequila_render_core::scene::{Instance, Mesh, SceneSnapshot, ShadowCatcher};
use tequila_render_core::settings::IntegratorConfig;
use tequila_render_cycles::{translate, Session};

const SIZE: usize = 48;
/// The black ball, just clear of the floor.
const RADIUS: f32 = 0.2;
const HEIGHT: f32 = 0.22;
/// The middle of the card the camera looks at, which mirrors the floor, and
/// which way it faces.
const CARD: Vec3 = Vec3 { x: 0.0, y: 5.0, z: 0.0 };
const FACING: Vec3 = Vec3 { x: 0.0, y: -0.6, z: 0.8 };

/// A flat card, so small that it takes a quarter of a percent of the floor's
/// light.
fn card() -> Mesh {
    let up = vec3(0.0, FACING.z, -FACING.y);
    let corner = |x: f32, y: f32| CARD + Vec3::X * (x * 0.22) + up * (y * 0.22);
    Mesh::new(vec![corner(-1.0, -1.0), corner(1.0, -1.0), corner(1.0, 1.0), corner(-1.0, 1.0)], vec![0, 1, 2, 0, 2, 3]).with_normals(vec![FACING; 4])
}

/// The card, `thick` metres of it behind the face the camera sees.
fn pane(thick: f32) -> Mesh {
    let up = vec3(0.0, FACING.z, -FACING.y);
    let at = |i: u32| {
        let side = |bit: u32, half: f32| if i & bit == 0 { -half } else { half };
        CARD + Vec3::X * side(1, 0.22) + up * side(2, 0.22) - FACING * if i & 4 == 0 { thick } else { 0.0 }
    };
    let faces: [[u32; 4]; 6] = [[4, 5, 7, 6], [1, 0, 2, 3], [5, 1, 3, 7], [0, 4, 6, 2], [6, 7, 3, 2], [0, 1, 5, 4]];
    let positions: Vec<Vec3> = faces.iter().flatten().map(|&i| at(i)).collect();
    Mesh::new(positions, (0..6u32).flat_map(|f| [0, 1, 2, 0, 2, 3].map(|i| 4 * f + i)).collect())
}

/// Where the ball stands: in the middle of what the card mirrors.
fn ball_at() -> Vec3 {
    let seen = floor_at(vec2(0.5, 0.5)).expect("the card mirrors the floor");
    vec3(seen.x, HEIGHT, seen.z)
}

fn camera() -> Camera {
    let mut camera = Camera::look_at(vec3(0.0, 4.2, 3.0), CARD, Vec3::Y);
    camera.set_vertical_fov(7f32.to_radians(), 1.0);
    camera
}

/// The mirrored ray through `film`, from the card on.
fn mirrored(film: tequila_core::math::Vec2) -> (Vec3, Vec3) {
    let ray = camera().pick_ray(film, 1.0);
    let t = (CARD - ray.origin).dot(FACING) / ray.direction.dot(FACING);
    let along = ray.direction - FACING * (2.0 * ray.direction.dot(FACING));
    (ray.origin + ray.direction * t, along)
}

fn floor_at(film: tequila_core::math::Vec2) -> Option<Vec3> {
    let (from, along) = mirrored(film);
    (along.y < 0.0).then(|| from + along * (-from.y / along.y))
}

/// The share of an even sky's light the floor keeps under the ball, for the
/// picture's pixel, or `None` where the ball itself is in the way or its edge
/// is near.
fn kept(x: usize, y: usize) -> Option<f32> {
    let film = vec2((x as f32 + 0.5) / SIZE as f32, (y as f32 + 0.5) / SIZE as f32);
    let (from, along) = mirrored(film);
    let away = ball_at() - from;
    let past = (away - along * away.dot(along)).length();
    let place = floor_at(film)?;
    if past < RADIUS * 1.1 {
        return None;
    }
    let across = vec3(place.x, HEIGHT, place.z) - ball_at();
    let far = across.dot(across) + HEIGHT * HEIGHT;
    Some(1.0 - RADIUS * RADIUS * HEIGHT / (far * far.sqrt()))
}

/// What lies under the card and the ball.
enum Floor {
    None,
    Catcher(ShadowCatcher),
    /// A real one, that returns all the light it gets.
    White,
}

struct Test {
    card: Material,
    /// How thick the card is, in metres.
    thick: f32,
    ball: bool,
    floor: Floor,
    environment: Environment,
    lamps: Vec<Light>,
    lighting: IntegratorConfig,
    /// Whether the floor is told of the light thrown on it ([`told`]).
    told: bool,
    /// Half the floor's width.
    reach: f32,
}

impl Test {
    /// A mirror over a floor, under an even white sky.
    fn mirror(ball: bool, floor: Floor) -> Test {
        let card = Material { base_metalness: 1.0, base_color: Spectrum::ONE, specular_color: Spectrum::ONE, specular_roughness: 0.0, ..Default::default() };
        Test { card, thick: 0.0, ball, floor, environment: Environment::uniform(Spectrum::ONE), lamps: Vec::new(), lighting: IntegratorConfig::product(), told: false, reach: 20.0 }
    }

    fn scene(self) -> SceneSnapshot {
        let matte = |colour| Material { specular_weight: 0.0, ..Material::plastic(colour, 1.0) };
        let (mut meshes, mut instances) = (Vec::new(), Vec::new());
        let mut add = |mesh: Mesh, place: Transform, material: u32, floor: Option<ShadowCatcher>| {
            let i = meshes.len() as u32;
            meshes.push(Arc::new(mesh));
            let instance = Instance::new(InstanceId(i), MeshId(i), MaterialId(material)).with_transform(place);
            instances.push(match floor {
                Some(floor) => instance.with_shadow_catcher(floor),
                None => instance,
            });
        };
        let card = if self.thick > 0.0 { pane(self.thick) } else { card() };
        add(card, Transform::IDENTITY, 0, None);
        if self.ball {
            add(tequila_scene::demo::uv_sphere(RADIUS, 96, 48), Transform::translation(ball_at()), 1, None);
        }
        // Not centred on what is seen, so a picture laid on it the wrong way
        // round is of another place.
        let reach = self.reach;
        let ground = || (tequila_scene::demo::ground_plane(reach), Transform::translation(vec3(4.0, 0.0, 3.0)));
        match self.floor {
            Floor::None => {}
            Floor::Catcher(catcher) => add(ground().0, ground().1, 1, Some(catcher)),
            Floor::White => add(ground().0, ground().1, 2, None),
        }
        SceneSnapshot::new(meshes, instances, vec![self.card, matte(Spectrum::ZERO), matte(Spectrum::ONE)], Arc::new(self.environment)).with_lights(Arc::new(LightSet::new(self.lamps)))
    }

    fn render(self) -> Vec<f32> {
        let lighting = self.lighting.clone();
        let view = translate::View {
            camera: camera(),
            width: SIZE,
            height: SIZE,
            transparent: false,
            ground_illumination: lighting.ground_illumination,
            light_materials: true,
            light_groups: false,
            shadow_glass: lighting.shadow_glass(),
            manifold_caustics: false,
            bounces: translate::BounceLimits::of(&lighting),
        };
        let mut session = Session::new(&device::device(), 0, None).expect("a Cycles session");
        let mut images = Default::default();
        let told = self.told.then(told);
        let scene = self.scene();
        let translation = translate::build_with(&mut session, &scene, &view, &mut images).expect("the scene translates");
        if let Some(light) = &told {
            translate::lay_floor_light(&mut session, &scene, &view, &mut images, light).expect("the light is laid");
        }
        for warning in &translation.warnings {
            eprintln!("translation: {warning}");
        }
        translate::configure(&mut session, &translate::Quality::with_lighting(false, false, None, &lighting)).expect("the settings take");
        session.render(SIZE, SIZE, 512, |_, _| {}).expect("Cycles renders")
    }
}

fn installed() -> bool {
    match tequila_render_cycles::available() {
        Ok(_) => true,
        Err(why) => {
            eprintln!("skipped: {why}");
            false
        }
    }
}

/// The mean and the largest difference from `want`, over the blocks of four
/// by four pixels it has all of, and the darkest that was wanted.
fn off(picture: &[f32], want: impl Fn(usize, usize, usize) -> Option<f32>) -> (f32, f32, f32) {
    let (mut sum, mut most, mut darkest, mut count) = (0.0f32, 0.0f32, f32::INFINITY, 0);
    for block in 0..(SIZE / 4) * (SIZE / 4) {
        let (left, top) = (block % (SIZE / 4) * 4, block / (SIZE / 4) * 4);
        for channel in 0..3 {
            let all: Option<Vec<(f32, f32)>> =
                (0..16).map(|i| (left + i % 4, top + i / 4)).map(|(x, y)| want(x, y, channel).map(|w| (picture[(y * SIZE + x) * 4 + channel], w))).collect();
            let Some(all) = all else { continue };
            let (is, wanted) = all.iter().fold((0.0, 0.0), |(a, b), (c, d)| (a + c / 16.0, b + d / 16.0));
            sum += (is - wanted).abs();
            most = most.max((is - wanted).abs());
            darkest = darkest.min(wanted);
            count += 1;
        }
    }
    assert!(count > 100, "only {count} places to compare");
    (sum / count as f32, most, darkest)
}

/// Beside a black ball under an even sky, the mirrored floor is as dark as
/// the part of the sky the ball takes says, with ground illumination or
/// without, and a tint is in the shadow by as much.
#[test]
fn a_mirror_shows_the_shadow_on_the_floor() {
    if !installed() {
        return;
    }
    // What the card returns of an even white: all but what the metal keeps.
    let card = Test::mirror(false, Floor::None).render();
    let tint = Spectrum { r: 0.1, g: 0.0, b: 0.5 };
    for (what, lit, tint) in [("black", false, Spectrum::ZERO), ("ground illumination", true, Spectrum::ZERO), ("tinted", false, tint)] {
        let floor = ShadowCatcher { shadow_color: tint, ..Default::default() };
        let lighting = IntegratorConfig { ground_illumination: lit, ..IntegratorConfig::product() };
        let picture = Test { lighting, ..Test::mirror(true, Floor::Catcher(floor)) }.render();
        let tint = [tint.r, tint.g, tint.b];
        let (mean, most, darkest) = off(&picture, |x, y, c| kept(x, y).map(|kept| (kept + (1.0 - kept) * tint[c]) * card[(y * SIZE + x) * 4 + c]));
        println!("{what}: {mean:.4} off on the whole, {most:.4} at most, the darkest place {darkest:.3}");
        assert!(darkest < 0.75, "the shadow is too faint to tell ({darkest:.3})");
        assert!(mean < 0.01 && most < 0.04, "{what}: the shadow in the mirror is {mean:.4} off, {most:.4} at most");
    }
}

/// The light the floor is told of (`translate::lay_floor_light`) by where it
/// falls, like nothing that is the same turned or mirrored.
fn told_at(at: Vec3) -> [f32; 3] {
    let (u, v) = (at.x - ball_at().x + 0.5, at.z - ball_at().z + 0.4);
    if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
        return [0.0; 3];
    }
    let edge = (16.0 * u * (1.0 - u) * v * (1.0 - v)).min(1.0);
    [edge * 2.0 * u, edge * 1.5 * v, edge * (1.0 - u) * v]
}

fn told() -> FloorLight {
    let low = vec2(ball_at().x - 0.5, ball_at().z - 0.4);
    let light = (0..200 * 200).flat_map(|i| told_at(vec3(low.x + ((i % 200) as f32 + 0.5) / 200.0, 0.0, low.y + ((i / 200) as f32 + 0.5) / 200.0))).collect();
    FloorLight { patches: vec![Patch { low, high: vec2(low.x + 1.0, low.y + 1.0), width: 200, height: 200, light }] }
}

/// And the light glass and metal throw there, with the shadow it falls in.
#[test]
fn a_mirror_shows_the_light_on_the_floor() {
    if !installed() {
        return;
    }
    let card = Test::mirror(false, Floor::None).render();
    let lighting = IntegratorConfig { caustics: true, ..IntegratorConfig::product() };
    let picture = Test { lighting, told: true, ..Test::mirror(true, Floor::Catcher(ShadowCatcher::default())) }.render();
    let place = |x: usize, y: usize| floor_at(vec2((x as f32 + 0.5) / SIZE as f32, (y as f32 + 0.5) / SIZE as f32));
    let (mean, most, _) = off(&picture, |x, y, c| Some((kept(x, y)? + told_at(place(x, y)?)[c]) * card[(y * SIZE + x) * 4 + c]));
    println!("{mean:.4} off on the whole, {most:.4} at most");
    assert!(mean < 0.015 && most < 0.06, "the light in the mirror is {mean:.4} off, {most:.4} at most");
}

/// Brushed and satin metal too: what a rough card shows over the catcher is
/// what it shows over a real white floor, which under an even sky is as
/// bright as the sky.
#[test]
fn satin_metal_shows_it_as_over_a_real_floor() {
    if !installed() {
        return;
    }
    let card = || Material { specular_roughness: 0.3, ..Test::mirror(false, Floor::None).card };
    let real = Test { card: card(), ..Test::mirror(true, Floor::White) }.render();
    let caught = Test { card: card(), ..Test::mirror(true, Floor::Catcher(Default::default())) }.render();
    let without = Test { card: card(), ..Test::mirror(true, Floor::None) }.render();
    let real = |x: usize, y: usize, c: usize| Some(real[(y * SIZE + x) * 4 + c]);
    let (missed, _, _) = off(&without, real);
    let (mean, most, _) = off(&caught, real);
    println!("satin: {mean:.4} off on the whole, {most:.4} at most, and {missed:.4} without the shadow");
    assert!(missed > 0.02, "the shadow is too faint to tell ({missed:.4})");
    assert!(mean < 0.006 && most < 0.02, "the satin card is {mean:.4} off, {most:.4} at most");
}

/// Where nothing stands on it the floor is not to be seen, whatever lights
/// it: a turned sky with a pattern, and coloured lamps off to a side.
#[test]
fn an_open_floor_is_not_in_the_mirror() {
    if !installed() {
        return;
    }
    let sky = || {
        let mut sky = tequila_scene::demo::studio_environment();
        sky.set_rotation_y(0.7);
        sky.set_intensity(0.6);
        sky
    };
    let lamp = |x: f32, z: f32, colour: Spectrum| Light::new(LightKind::Point(PointLight { position: vec3(x, 1.5, z), intensity: colour, radius: 0.1 }));
    let lamps = || vec![lamp(-3.0, 4.0, Spectrum { r: 30.0, g: 12.0, b: 4.0 }), lamp(4.0, 7.0, Spectrum { r: 2.0, g: 6.0, b: 20.0 })];
    // Lamps three metres up whose pool of light, at most a metre across, ends
    // in what the mirror shows.
    let (at, aim) = (vec3(1.0, 3.0, 1.0), ball_at() - Vec3::Y * HEIGHT);
    let warm = Spectrum { r: 60.0, g: 50.0, b: 40.0 };
    // At its full brightness for `inner` of the way out. Cycles fades a spot by
    // another curve than Tequila's at any `falloff` but one, and the edge can
    // be sharp.
    let spot = |inner: f32, falloff: f32| {
        let spot = SpotLight { position: at, direction: (aim - at).normalize(), intensity: warm, inner_angle: inner * 0.1, outer_angle: 0.1, falloff };
        vec![Light::new(LightKind::Spot(spot))]
    };
    let spots = (0..20).map(|i| {
        let position = at + Vec3::X * (0.1 * i as f32);
        let direction = (aim - at).normalize();
        Light::new(LightKind::Spot(SpotLight { position, direction, intensity: warm * 0.05, inner_angle: 0.05, outer_angle: 0.1, falloff: 2.0 }))
    });
    // `size` across, and its light spread over so many degrees.
    let panel = |size: f32, degrees: f32, disc: bool| {
        let facing = (aim - at).normalize();
        let half_u = Vec3::X.cross(facing).normalize() * (0.5 * size);
        let half_v = facing.cross(half_u).normalize() * (0.5 * size);
        let radiance = warm * (0.4 / (size * size));
        vec![Light::new(LightKind::Area(AreaLight { position: at, half_u, half_v, radiance, disc, two_sided: false, spread: degrees.to_radians(), falloff: 0.5, fade: 0.3 }))]
    };
    let all = [
        ("the sky alone", Vec::new()),
        ("the sky and lamps", lamps()),
        ("a soft spot", spot(0.5, 1.0)),
        ("a spot that fades by its square", spot(0.5, 2.0)),
        ("a spot with a sharp edge", spot(1.0, 1.0)),
        ("more spots than the floor works out by themselves", spots.collect()),
        ("a softbox", panel(0.8, 180.0, false)),
        ("a softbox behind a grid", panel(0.8, 20.0, false)),
        ("a small softbox behind a grid", panel(0.1, 20.0, false)),
        ("a softbox that hardly spreads", panel(0.8, 1.0, false)),
        ("a round one that hardly spreads", panel(0.8, 5.0, true)),
    ];
    let mut wrong = Vec::new();
    for (what, lamps) in all {
        let without = Test { environment: sky(), lamps: lamps.clone(), ..Test::mirror(false, Floor::None) }.render();
        let with = Test { environment: sky(), lamps, ..Test::mirror(false, Floor::Catcher(Default::default())) }.render();
        let (mean, most, darkest) = off(&with, |x, y, c| Some(without[(y * SIZE + x) * 4 + c]));
        println!("{what}: {mean:.4} off on the whole, {most:.4} at most, the darkest place {darkest:.3}");
        if mean >= 0.01 * darkest.max(0.1) || most >= 0.04 * darkest.max(0.1) {
            wrong.push(format!("{what}: the floor shows in the mirror, {mean:.4} off, {most:.4} at most"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A mirror whose light may bounce no further shows what is past the floor,
/// and no black sheet; with a bounce to spare it shows the shadow.
#[test]
fn a_mirror_at_its_last_bounce_shows_no_black_floor() {
    if !installed() {
        return;
    }
    let limited = |bounces: u32| {
        let mut lighting = IntegratorConfig { max_bounces: 1.max(bounces), ..IntegratorConfig::product() };
        lighting.cycles.glossy_bounces = Some(bounces);
        lighting
    };
    let card = Test::mirror(false, Floor::None).render();
    let at = |x: usize, y: usize, c: usize| card[(y * SIZE + x) * 4 + c];
    let last = Test { lighting: limited(1), ..Test::mirror(true, Floor::Catcher(Default::default())) }.render();
    let (mean, most, _) = off(&last, |x, y, c| kept(x, y).map(|_| at(x, y, c)));
    println!("one bounce: {mean:.4} off on the whole, {most:.4} at most");
    assert!(mean < 0.005 && most < 0.02, "the floor is {mean:.4} off what is past it, {most:.4} at most");
    let spare = Test { lighting: limited(2), ..Test::mirror(true, Floor::Catcher(Default::default())) }.render();
    let (mean, most, _) = off(&spare, |x, y, c| kept(x, y).map(|kept| kept * at(x, y, c)));
    println!("two bounces: {mean:.4} off on the whole, {most:.4} at most");
    assert!(mean < 0.01 && most < 0.04, "the shadow in the mirror is {mean:.4} off, {most:.4} at most");
}

/// A matte card gets the light from below that it always did: the floor is
/// there for reflections and lights nothing.
#[test]
fn a_matte_part_passes_the_floor() {
    if !installed() {
        return;
    }
    let matte = || Material { specular_weight: 0.0, ..Material::plastic(Spectrum { r: 0.8, g: 0.8, b: 0.8 }, 1.0) };
    let floor = ShadowCatcher { shadow_color: Spectrum { r: 0.1, g: 0.0, b: 0.5 }, ..Default::default() };
    let without = Test { card: matte(), ..Test::mirror(true, Floor::None) }.render();
    let with = Test { card: matte(), ..Test::mirror(true, Floor::Catcher(floor)) }.render();
    let (mean, most, _) = off(&with, |x, y, c| Some(without[(y * SIZE + x) * 4 + c]));
    println!("matte: {mean:.4} off on the whole, {most:.4} at most");
    assert!(mean < 0.005 && most < 0.02, "the floor lights a matte part, or shades it: {mean:.4} off, {most:.4} at most");
}

/// With ground illumination on, the ground gives a matte card 0.8 of the
/// light that falls on it, alike all ways: under one sun, behind the card,
/// that is all the card gets, and worked out by hand. The same sum as
/// `tequila-render-cpu`'s `ground_illumination.rs` holds Tequila's renderer to.
#[test]
fn the_ground_lights_a_card_as_worked_out_by_hand() {
    if !installed() {
        return;
    }
    let matte = Material { specular_weight: 0.0, ..Material::plastic(Spectrum::splat(0.5), 1.0) };
    let sun = DistantLight { direction: vec3(0.0, -1.0, 1.0).normalize(), irradiance: Spectrum::splat(10.0), half_angle: 0.0 };
    let picture = Test {
        card: matte,
        environment: Environment::uniform(Spectrum::ZERO),
        lamps: vec![Light::new(LightKind::Distant(sun))],
        lighting: IntegratorConfig { ground_illumination: true, ..IntegratorConfig::product() },
        reach: 300.0,
        ..Test::mirror(false, Floor::Catcher(ShadowCatcher::default()))
    }
    .render();
    // The card leans over the ground, which fills (1 + 0.6) / 2 of its view.
    let ground = 0.8 * 10.0 * std::f32::consts::FRAC_1_SQRT_2 / std::f32::consts::PI;
    let due = 0.5 * (1.0 - FACING.y) / 2.0 * ground;
    let (mean, most, _) = off(&picture, |_, _, _| Some(due));
    println!("the card, due {due:.4}: {mean:.4} off on the whole, {most:.4} at most");
    assert!(mean < 0.02 * due && most < 0.1 * due, "the card is {mean:.4} off {due:.4}, {most:.4} at most");
}

/// Glass, clear or frosted, shows the backdrop where the ground is, so a
/// ground that lights the product adds nothing to it; milk is matte, for all
/// its clear surface, and has that light.
#[test]
fn the_ground_lights_milk_and_no_glass() {
    if !installed() {
        return;
    }
    use tequila_materials::material_type::MaterialType;
    let frosted = Material { specular_roughness: 0.5, ..MaterialType::GlassSolid.defaults() };
    let milk = Material {
        transmission_depth: 0.004,
        transmission_color: Spectrum::splat(0.98),
        transmission_scatter: Spectrum::splat(0.95),
        ..MaterialType::Liquid.defaults()
    };
    let mean = |card: &Material, ground_illumination: bool| {
        let sun = DistantLight { direction: vec3(0.0, -1.0, 1.0).normalize(), irradiance: Spectrum::splat(10.0), half_angle: 0.0 };
        let picture = Test {
            card: card.clone(),
            thick: 0.04,
            environment: Environment::uniform(Spectrum::ZERO),
            lamps: vec![Light::new(LightKind::Distant(sun))],
            lighting: IntegratorConfig { ground_illumination, ..IntegratorConfig::product() },
            reach: 300.0,
            ..Test::mirror(false, Floor::Catcher(ShadowCatcher::default()))
        }
        .render();
        picture.chunks(4).map(|p| p[1]).sum::<f32>() / (SIZE * SIZE) as f32
    };
    let (with, without) = (mean(&frosted, true), mean(&frosted, false));
    println!("frosted glass: {with:.4} over a ground that lights it, {without:.4} over one that does not");
    assert!((with - without).abs() < 0.002 + 0.02 * without, "frosted glass shows the ground as a white sheet: {with:.4}, and {without:.4} without its light");
    let (with, without) = (mean(&milk, true), mean(&milk, false));
    println!("milk: {with:.4} over a ground that lights it, {without:.4} over one that does not");
    assert!(with > 1.1 * without + 0.02, "the ground does not light milk: {with:.4}, and {without:.4} without its light");
}
