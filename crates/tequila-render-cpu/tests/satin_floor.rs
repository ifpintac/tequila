//! What a blurred reflection shows of a shadow-catching floor.
//!
//! A mirror shows the floor as the camera sees it, the product's shadow on
//! it. Satin metal used to show it less the rougher it was, and past a
//! roughness of 0.15 not at all: a brushed foot stood in its own shadow and
//! reflected a floor with none, and frosted glass showed none behind it.
//! Over a real white floor under an even sky, which in the open is as bright
//! as the sky, the same metal shows the shadow at every roughness, and the
//! catcher is held to that.
//!
//! And in the open the floor is not to be there at all. Below a roughness of
//! 0.15 the light from below the horizon counted twice, once off the floor
//! and once by the light sample that sees past it: glossy black plastic over
//! a bright band was 30% too bright.
//!
//! The same place as `tequila-render-cycles`' `mirrored_floor.rs`: a card
//! that leans over the floor, small and high enough to take next to none of
//! its light, and a black ball standing where the card looks.

use std::sync::Arc;
use tequila_core::ids::{InstanceId, MaterialId, MeshId};
use tequila_core::math::{vec3, Transform, Vec3};
use tequila_core::spectrum::Spectrum;
use tequila_materials::material_type::MaterialType;
use tequila_materials::openpbr::Material;
use tequila_render_core::camera::Camera;
use tequila_render_core::environment::Environment;
use tequila_render_core::framebuffer::Framebuffer;
use tequila_render_core::scene::{Instance, Mesh, SceneSnapshot, ShadowCatcher};
use tequila_render_core::scheduler::ProgressiveSchedule;
use tequila_render_core::settings::IntegratorConfig;
use tequila_render_cpu::{render_pass, Device, EmbreeIntersector, RenderContext};

const SIZE: usize = 48;
const RADIUS: f32 = 0.2;
const HEIGHT: f32 = 0.22;
const CARD: Vec3 = Vec3 { x: 0.0, y: 5.0, z: 0.0 };
const FACING: Vec3 = Vec3 { x: 0.0, y: -0.6, z: 0.8 };

/// The card, `thick` metres of it behind the face the camera sees, or none.
fn card(thick: f32) -> Mesh {
    let up = vec3(0.0, FACING.z, -FACING.y);
    if thick <= 0.0 {
        let corner = |x: f32, y: f32| CARD + Vec3::X * (x * 0.22) + up * (y * 0.22);
        return Mesh::new(vec![corner(-1.0, -1.0), corner(1.0, -1.0), corner(1.0, 1.0), corner(-1.0, 1.0)], vec![0, 1, 2, 0, 2, 3]).with_normals(vec![FACING; 4]);
    }
    let at = |i: u32| {
        let side = |bit: u32, half: f32| if i & bit == 0 { -half } else { half };
        CARD + Vec3::X * side(1, 0.22) + up * side(2, 0.22) - FACING * if i & 4 == 0 { thick } else { 0.0 }
    };
    let faces: [[u32; 4]; 6] = [[4, 5, 7, 6], [1, 0, 2, 3], [5, 1, 3, 7], [0, 4, 6, 2], [6, 7, 3, 2], [0, 1, 5, 4]];
    let positions: Vec<Vec3> = faces.iter().flatten().map(|&i| at(i)).collect();
    Mesh::new(positions, (0..6u32).flat_map(|f| [0, 1, 2, 0, 2, 3].map(|i| 4 * f + i)).collect())
}

/// In front of the card, or behind it: where the camera stands to see the
/// floor mirrored in it, or through it.
#[derive(Clone, Copy, PartialEq)]
enum From {
    Front,
    Behind,
}

fn camera(from: From) -> Camera {
    // Behind it, where the mirrored view would come from.
    let eye = vec3(0.0, 4.2, 3.0);
    let eye = if from == From::Front { eye } else { eye - FACING * (2.0 * (eye - CARD).dot(FACING)) };
    let mut camera = Camera::look_at(eye, CARD, Vec3::Y);
    camera.set_vertical_fov(7f32.to_radians(), 1.0);
    camera
}

/// Where the ball stands: in the middle of what the card mirrors.
fn ball_at() -> Vec3 {
    let along = (CARD - vec3(0.0, 4.2, 3.0)).normalize();
    let along = along - FACING * (2.0 * along.dot(FACING));
    let seen = CARD + along * (-CARD.y / along.y);
    vec3(seen.x, HEIGHT, seen.z)
}

#[derive(Clone, Copy)]
enum Floor {
    None,
    Catcher(ShadowCatcher),
    /// The same as a part that casts no shadow itself.
    Shadowless(ShadowCatcher),
    /// A real one, that returns all the light it gets.
    White,
    /// A real mirror.
    Mirror,
}

#[derive(Clone)]
struct Test {
    card: Material,
    thick: f32,
    from: From,
    ball: bool,
    floor: Floor,
    environment: Arc<Environment>,
    lighting: IntegratorConfig,
    samples: u32,
}

/// A picture's pixels, linear.
struct Picture {
    pixels: Vec<f32>,
}

impl Test {
    fn new(card: Material, ball: bool, floor: Floor) -> Test {
        let lighting = IntegratorConfig { adaptive_sampling_threshold: 0.0, ..IntegratorConfig::product() };
        Test { card, thick: 0.0, from: From::Front, ball, floor, environment: Arc::new(Environment::uniform(Spectrum::ONE)), lighting, samples: 512 }
    }

    fn render(&self) -> Picture {
        let matte = |level| Material { specular_weight: 0.0, ..Material::plastic(Spectrum::splat(level), 1.0) };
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
        add(card(self.thick), Transform::IDENTITY, 0, None);
        if self.ball {
            add(tequila_scene::demo::uv_sphere(RADIUS, 96, 48), Transform::translation(ball_at()), 1, None);
        }
        match self.floor {
            Floor::None => {}
            Floor::Catcher(catcher) => add(tequila_scene::demo::ground_plane(60.0), Transform::IDENTITY, 1, Some(catcher)),
            Floor::Shadowless(catcher) => add(tequila_scene::demo::ground_plane(60.0), Transform::IDENTITY, 1, Some(catcher)),
            Floor::White => add(tequila_scene::demo::ground_plane(60.0), Transform::IDENTITY, 2, None),
            Floor::Mirror => add(tequila_scene::demo::ground_plane(60.0), Transform::IDENTITY, 3, None),
        }
        if let (Floor::Shadowless(_), Some(floor)) = (self.floor, instances.last_mut()) {
            floor.casts_shadows = false;
        }
        let scene = SceneSnapshot::new(meshes, instances, vec![self.card.clone(), matte(0.0), matte(1.0), metal(0.0)], self.environment.clone());
        let device = Device::shared().expect("an Embree device");
        let intersector = EmbreeIntersector::build(&device, scene).expect("builds");
        let mut framebuffer = Framebuffer::new(SIZE, SIZE);
        let context = RenderContext { camera: camera(self.from), config: self.lighting.clone(), reject_fireflies: false, ..RenderContext::default() };
        render_pass(&intersector, &mut framebuffer, &context, &ProgressiveSchedule::default(), self.samples);
        Picture { pixels: framebuffer.to_denoiser_buffers().color }
    }
}

/// The mean and the largest difference of two pictures, over blocks of eight
/// by eight pixels.
fn off(a: &Picture, b: &Picture) -> (f32, f32) {
    let blocks = SIZE / 8;
    let (mut sum, mut most) = (0.0f32, 0.0f32);
    for block in 0..blocks * blocks {
        let (left, top) = (block % blocks * 8, block / blocks * 8);
        for channel in 0..3 {
            let mean = |p: &Picture| (0..64).map(|i| p.pixels[((top + i / 8) * SIZE + left + i % 8) * 3 + channel]).sum::<f32>() / 64.0;
            let apart = (mean(a) - mean(b)).abs();
            sum += apart;
            most = most.max(apart);
        }
    }
    (sum / (blocks * blocks * 3) as f32, most)
}

/// How far neighbouring pixels lie apart: the grain of a picture of something
/// smooth.
fn grain(p: &Picture) -> f32 {
    let mut sum = 0.0;
    for y in 0..SIZE {
        for x in 0..SIZE - 1 {
            sum += (p.pixels[(y * SIZE + x) * 3 + 1] - p.pixels[(y * SIZE + x + 1) * 3 + 1]).powi(2);
        }
    }
    (sum / (2 * SIZE * (SIZE - 1)) as f32).sqrt()
}

fn metal(roughness: f32) -> Material {
    Material { base_metalness: 1.0, base_color: Spectrum::ONE, specular_color: Spectrum::ONE, specular_roughness: roughness, ..Default::default() }
}

const ROUGHNESSES: [f32; 7] = [0.0, 0.05, 0.1, 0.15, 0.3, 0.6, 1.0];

/// A sky with a band of light all the way round below the horizon, where the
/// card's mirrored view is.
fn banded() -> Arc<Environment> {
    let (width, height) = (128usize, 64usize);
    let mut data = vec![0.1f32; width * height * 3];
    for y in 44..50 {
        data[y * width * 3..(y + 1) * width * 3].fill(6.0);
    }
    let image = tequila_texture::Image { width, height, channels: 3, data, color_space: tequila_texture::ColorSpace::LinearSrgb };
    Arc::new(Environment::new(Arc::new(image), 1.0))
}

fn level(p: &Picture) -> f32 {
    p.pixels.iter().sum::<f32>() / p.pixels.len() as f32
}

/// Holds what stands before the camera in `test` to what it shows over a
/// real white floor, whose shadow it must see at least `seen` of.
fn as_over_a_real_floor(what: &str, test: impl Fn(Floor) -> Test, seen: f32) {
    let [real, caught, without] = [Floor::White, Floor::Catcher(ShadowCatcher::default()), Floor::None].map(|floor| test(floor).render());
    let (missed, _) = off(&without, &real);
    let (mean, most) = off(&caught, &real);
    println!("{what}: {mean:.5} off on the whole, {most:.5} at most; {missed:.5} without the shadow");
    assert!(missed > seen, "{what}: the shadow is too faint to tell ({missed:.5})");
    // The real floor lights the ball and the card a little, which the
    // catcher does not: a mirror's 0.0029.
    let level = level(&real);
    assert!(mean < 0.005 * level && most < 0.01 * level, "{what} is {mean:.5} off, {most:.5} at most, of {level:.3}");
}

/// Holds it to what it shows with no floor at all, where nothing stands on
/// the floor, in a sky with a bright band behind it; and the grain to that.
fn as_with_no_floor(what: &str, test: impl Fn(Floor) -> Test, floor: ShadowCatcher) {
    let [with, without] = [Floor::Catcher(floor), Floor::None].map(|floor| Test { environment: banded(), ball: false, ..test(floor) }.render());
    let level = level(&without);
    let (mean, most) = off(&with, &without);
    let (grainy, grain) = (grain(&with), grain(&without));
    println!("{what}, open: {:.2}% off on the whole, {:.2}% at most; grain {grainy:.5}, {grain:.5} with no floor", 100.0 * mean / level, 100.0 * most / level);
    assert!(mean < 0.004 * level && most < 0.008 * level, "{what}: the floor shows, {mean:.5} off, {most:.5} at most, of {level:.3}");
    assert!(grainy < 1.1 * grain + 2e-4, "{what}: the floor adds grain, {grainy:.5} for {grain:.5}");
}

#[test]
fn metal_of_any_roughness_shows_the_floor_as_it_is() {
    for roughness in ROUGHNESSES {
        let test = |floor| Test::new(metal(roughness), true, floor);
        as_over_a_real_floor(&format!("roughness {roughness}"), test, if roughness < 0.5 { 0.015 } else { 0.0015 });
        as_with_no_floor(&format!("roughness {roughness}"), test, ShadowCatcher::default());
    }
}

/// A floor that casts no shadow itself, as a part made to catch one may be,
/// is found by the light samples all the same.
#[test]
fn a_floor_that_casts_no_shadow_is_seen_as_any() {
    for roughness in [0.1, 0.3] {
        let shown = |floor: fn(ShadowCatcher) -> Floor| Test::new(metal(roughness), true, floor(ShadowCatcher::default())).render();
        let (casts, not) = (shown(Floor::Catcher), shown(Floor::Shadowless));
        let (mean, most) = off(&casts, &not);
        println!("a floor casting no shadow, roughness {roughness}: {mean:.5} off on the whole, {most:.5} at most");
        assert!(mean < 0.001 && most < 0.004, "at roughness {roughness} it is {mean:.5} off, {most:.5} at most");
    }
}

/// Its gloss shows the shadow; its colour is lit as with no floor.
#[test]
fn plastic_shows_the_floor_in_its_gloss() {
    for roughness in [0.05, 0.1, 0.3, 0.6] {
        let test = |floor| Test::new(Material::plastic(Spectrum::splat(0.02), roughness), true, floor);
        as_over_a_real_floor(&format!("plastic {roughness}"), test, 0.0001);
        as_with_no_floor(&format!("plastic {roughness}"), test, ShadowCatcher::default());
    }
}

#[test]
fn frosted_glass_shows_the_floor_behind_it() {
    for roughness in [0.0, 0.1, 0.3, 0.6] {
        let glass = || Material { transmission_weight: 1.0, specular_roughness: roughness, ..MaterialType::GlassSolid.defaults() };
        let test = |floor| Test { thick: 0.02, from: From::Behind, ..Test::new(glass(), true, floor) };
        as_over_a_real_floor(&format!("glass {roughness}"), test, 0.005);
        as_with_no_floor(&format!("glass {roughness}"), test, ShadowCatcher::default());
    }
}

/// And off its front, which is the glass's own lobe and not a mirror's.
#[test]
fn frosted_glass_shows_the_floor_off_its_front() {
    for roughness in [0.0, 0.1, 0.3] {
        let glass = || Material { transmission_weight: 1.0, specular_ior: 2.4, specular_roughness: roughness, ..MaterialType::GlassSolid.defaults() };
        let test = |floor| Test { thick: 0.02, ..Test::new(glass(), true, floor) };
        as_over_a_real_floor(&format!("glass's front {roughness}"), test, 0.002);
        as_with_no_floor(&format!("glass's front {roughness}"), test, ShadowCatcher::default());
    }
}

/// A floor that mirrors what stands on it shows that in metal too, as a real
/// mirror does: each by how much the ball takes of it, for a real mirror
/// keeps a little of the light.
#[test]
fn metal_shows_a_mirroring_floor_as_a_real_one() {
    let mirrors = ShadowCatcher { shadows: false, reflections: 1.0, ..ShadowCatcher::default() };
    for roughness in ROUGHNESSES {
        let taken = |floor| {
            let [with, without] = [true, false].map(|ball| Test::new(metal(roughness), ball, floor).render());
            Picture { pixels: with.pixels.iter().zip(&without.pixels).map(|(a, b)| a / b).collect() }
        };
        let (real, caught) = (taken(Floor::Mirror), taken(Floor::Catcher(mirrors)));
        let (mean, most) = off(&caught, &real);
        println!("mirroring floor, roughness {roughness}: {mean:.4} off on the whole, {most:.4} at most, of {:.3}", level(&real));
        assert!(mean < 0.005 && most < 0.01, "at roughness {roughness} the mirroring floor is {mean:.4} off, {most:.4} at most");
        as_with_no_floor(&format!("mirroring floor, roughness {roughness}"), |floor| Test::new(metal(roughness), true, floor), mirrors);
    }
}

/// A floor that glows for the product does so in every reflection, a
/// mirror's too: it showed the backdrop there, and the glow from a roughness
/// of 0.15 on.
#[test]
fn a_glowing_floor_glows_in_a_mirror() {
    let glows = ShadowCatcher { bounce: Some(Spectrum::splat(3.0)), ..ShadowCatcher::default() };
    let shown = |roughness, floor| level(&Test::new(metal(roughness), false, floor).render());
    let (mirror, satin) = (shown(0.0, Floor::Catcher(glows)), shown(0.05, Floor::Catcher(glows)));
    let due = 3.0 * shown(0.0, Floor::None);
    println!("the glow in a mirror {mirror:.3}, in polished metal {satin:.3}, due {due:.3}");
    assert!((mirror / due - 1.0).abs() < 0.01 && (satin / due - 1.0).abs() < 0.02, "the glow in a mirror is {mirror:.3}, in polished metal {satin:.3}, due {due:.3}");
}
