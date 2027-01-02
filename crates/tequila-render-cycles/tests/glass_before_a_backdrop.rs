//! What glass shows of what is behind it, in Cycles.
//!
//! To a ray that came through glass Cycles' world was the room that lights
//! the product, whatever the camera saw behind it: a clear bottle before a
//! dark backdrop was filled with grey, and frosted glass on a red background
//! was grey (`translate::backdrop`). It is to show the backdrop, as far as the
//! glass has not turned the view aside from it (`Background::past_glass`),
//! and the shadow on the floor. Through a ball and a pane of glass that is
//! known in full, by Snell's and Fresnel's laws.
//!
//! Skipped where Cycles is not installed.

mod device;

use std::sync::Arc;
use tequila_core::ids::{InstanceId, MaterialId, MeshId};
use tequila_core::math::{vec2, vec3, Transform, Vec2, Vec3};
use tequila_core::spectrum::Spectrum;
use tequila_materials::openpbr::Material;
use tequila_render_core::camera::{Camera, Projection};
use tequila_render_core::environment::{Background, Environment};
use tequila_render_core::scene::{Instance, Mesh, SceneSnapshot, ShadowCatcher};
use tequila_render_core::settings::IntegratorConfig;
use tequila_render_cycles::{translate, Session};
use tequila_texture::Image;

const SIZE: usize = 48;
const INDEX: f32 = 1.5;
const RED: Spectrum = Spectrum { r: 1.0, g: 0.0, b: 0.0 };
const GREEN: Spectrum = Spectrum { r: 0.0, g: 1.0, b: 0.0 };
const BLUE: Spectrum = Spectrum { r: 0.0, g: 0.0, b: 1.0 };

fn glass() -> Material {
    Material { transmission_weight: 1.0, specular_ior: INDEX, specular_roughness: 0.0, ..Material::plastic(Spectrum::ONE, 0.0) }
}

/// The share an unpolarised ray leaves in the mirror, meeting glass from the
/// air at this cosine.
fn mirrored(cos: f32) -> f32 {
    let within = (1.0 - (1.0 - cos * cos) / (INDEX * INDEX)).sqrt();
    let across = (cos - INDEX * within) / (cos + INDEX * within);
    let along = (INDEX * cos - within) / (INDEX * cos + within);
    0.5 * (across * across + along * along)
}

/// A box with its middle at `at`, half as large as `half` along each of three
/// directions.
fn block(at: Vec3, axes: [Vec3; 3], half: [f32; 3]) -> Mesh {
    let (mut points, mut normals, mut indices) = (Vec::new(), Vec::new(), Vec::new());
    for axis in 0..3 {
        for side in [1.0, -1.0] {
            let out = axes[axis] * side;
            let (u, v) = (axes[(axis + 1) % 3] * half[(axis + 1) % 3], axes[(axis + 2) % 3] * half[(axis + 2) % 3]);
            let first = points.len() as u32;
            for (a, b) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                points.push(at + out * half[axis] + u * a + v * b);
                normals.push(out);
            }
            let turned = u.cross(v).dot(out) < 0.0;
            for [a, b, c] in [[0, 1, 2], [0, 2, 3]] {
                indices.extend(if turned { [first + a, first + c, first + b] } else { [first + a, first + b, first + c] });
            }
        }
    }
    Mesh::new(points, indices).with_normals(normals)
}

/// Clear glass as thin as a window's across the whole of `camera`'s picture,
/// a little way in front of it.
fn pane(camera: &Camera) -> Mesh {
    let axis = |v: Vec3| camera.camera_to_world.transform_vector(v).normalize();
    let (right, up, back) = (axis(Vec3::X), axis(Vec3::Y), axis(Vec3::Z));
    let from = camera.camera_to_world.transform_point(Vec3::ZERO);
    block(from - back * 0.5, [right, up, back], [0.6, 0.6, 0.002])
}

struct Shot {
    parts: Vec<(Mesh, Vec3, Material)>,
    floor: Option<ShadowCatcher>,
    environment: Environment,
    background: Background,
    camera: Camera,
    samples: u32,
}

impl Shot {
    /// `parts` in an even room, before `background`.
    fn of(parts: Vec<(Mesh, Vec3, Material)>, room: Spectrum, background: Background, camera: Camera) -> Shot {
        Shot { parts, floor: None, environment: Environment::uniform(room), background, camera, samples: 256 }
    }

    fn scene(self) -> (SceneSnapshot, Camera, u32) {
        let (mut meshes, mut instances, mut materials) = (Vec::new(), Vec::new(), Vec::new());
        for (mesh, at, material) in self.parts {
            let i = meshes.len() as u32;
            meshes.push(Arc::new(mesh));
            materials.push(material);
            instances.push(Instance::new(InstanceId(i), MeshId(i), MaterialId(i)).with_transform(Transform::translation(at)));
        }
        if let Some(floor) = self.floor {
            let i = meshes.len() as u32;
            meshes.push(Arc::new(tequila_scene::demo::ground_plane(20.0)));
            instances.push(Instance::new(InstanceId(i), MeshId(i), MaterialId(0)).with_shadow_catcher(floor));
        }
        let mut scene = SceneSnapshot::new(meshes, instances, materials, Arc::new(self.environment));
        scene.background = self.background;
        (scene, self.camera, self.samples)
    }

    fn render(self) -> Vec<f32> {
        let lighting = IntegratorConfig::product();
        let (scene, camera, samples) = self.scene();
        let view = translate::View {
            camera,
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
        let translation = translate::build(&mut session, &scene, &view).expect("the scene translates");
        for warning in &translation.warnings {
            eprintln!("translation: {warning}");
        }
        translate::configure(&mut session, &translate::Quality::with_lighting(false, false, None, &lighting)).expect("the settings take");
        session.render(SIZE, SIZE, samples, |_, _| {}).expect("Cycles renders")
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

fn film(x: usize, y: usize) -> Vec2 {
    vec2((x as f32 + 0.5) / SIZE as f32, (y as f32 + 0.5) / SIZE as f32)
}

/// The mean and the largest difference from `want`, over the blocks of four
/// by four pixels it has all of.
fn off(picture: &[f32], want: impl Fn(usize, usize) -> Option<[f32; 3]>) -> (f32, f32) {
    let (mut sum, mut most, mut count) = (0.0f32, 0.0f32, 0);
    for block in 0..(SIZE / 4) * (SIZE / 4) {
        let (left, top) = (block % (SIZE / 4) * 4, block / (SIZE / 4) * 4);
        let all: Option<Vec<(usize, [f32; 3])>> = (0..16).map(|i| (left + i % 4, top + i / 4)).map(|(x, y)| want(x, y).map(|w| (y * SIZE + x, w))).collect();
        let Some(all) = all else { continue };
        for channel in 0..3 {
            let far = all.iter().map(|(at, wanted)| (picture[at * 4 + channel] - wanted[channel]) / 16.0).sum::<f32>().abs();
            sum += far;
            most = most.max(far);
        }
        count += 3;
    }
    assert!(count > 60, "only {count} places to compare");
    (sum / count as f32, most)
}

const BALL: f32 = 0.3;

/// Every ray the same way, so that where on the ball one leaves it is no other
/// view.
fn at_the_ball() -> Camera {
    let mut camera = Camera::look_at(vec3(0.0, 0.0, 30.0), Vec3::ZERO, Vec3::Y);
    camera.projection = Projection::Orthographic { scale: BALL * 2.18 };
    camera
}

/// What a clear ball shows by the laws of glass, with `past` for what is that
/// way through it and `room` for what its outside mirrors: a ray that comes
/// in, and leaves at once or after some turns within.
fn through_a_ball(camera: Camera, at: Vec2, room: Spectrum, past: impl Fn(Vec3, Vec3) -> Spectrum) -> Option<[f32; 3]> {
    let ray = camera.pick_ray(at, 1.0);
    let nearest = ray.origin + ray.direction * -ray.origin.dot(ray.direction);
    let inside = BALL * BALL - nearest.dot(nearest);
    // Not at the very rim, where a pixel is many views at once.
    if inside < 0.2 * BALL * BALL {
        return None;
    }
    let normal = (nearest - ray.direction * inside.sqrt()) * (1.0 / BALL);
    let cos = -ray.direction.dot(normal);
    let within = (1.0 - (1.0 - cos * cos) / (INDEX * INDEX)).sqrt();
    let outside = mirrored(cos);
    let mut sum = room * outside;
    // The way it is turned: at each surface it passes by the difference of the
    // two angles, and at each that mirrors it by what is left of a half turn.
    let (a, b) = (cos.acos(), within.acos());
    let side = (normal + ray.direction * cos).normalize();
    let mut kept = (1.0 - outside) * (1.0 - outside);
    for turns in 0..6 {
        let turned = 2.0 * (a - b) + turns as f32 * (std::f32::consts::PI - 2.0 * b);
        let direction = ray.direction * turned.cos() - side * turned.sin();
        sum += past(ray.direction, direction) * kept;
        kept *= outside;
    }
    Some([sum.r, sum.g, sum.b])
}

/// A ball before a backdrop with lamps in front of it, each of the three a
/// colour of its own: what the camera sees where the ball does not turn the
/// view, the lamps with it where it does, and the room where it turns it
/// aside. And a colour, and an environment that is what lights the ball.
#[test]
fn a_clear_ball_shows_what_is_behind_it_as_far_as_it_does_not_turn_the_view() {
    if !installed() {
        return;
    }
    let image = |colour: Spectrum| Some(Arc::new(Image::constant(16, 8, colour.to_rendering_rgb())));
    let mut pictures = Environment::uniform(RED);
    pictures.set_camera_image(image(GREEN));
    pictures.set_glass_image(image(BLUE));
    pictures.set_intensity(0.8);
    let mut behind = Environment::uniform(RED);
    behind.set_camera_image(image(GREEN));
    let colour = Background::Color(Spectrum { r: 0.1, g: 0.7, b: 0.4 });
    for (what, environment, background) in [
        ("a backdrop and lamps", pictures, Background::Environment),
        ("a picture behind", behind, Background::Environment),
        ("a colour", Environment::uniform(RED), colour),
        ("the room itself", Environment::uniform(RED), Background::Environment),
    ] {
        let ball = || tequila_scene::demo::uv_sphere(BALL, 256, 128);
        let shot = |material: Material| Shot { environment: environment.clone(), samples: 1024, ..Shot::of(vec![(ball(), Vec3::ZERO, material)], RED, background.clone(), at_the_ball()) };
        let room = environment.radiance(Vec3::Y);
        let past = |view: Vec3, direction: Vec3| background.past_glass(&environment, Vec3::ZERO, direction, vec2(0.5, 0.5), view);
        let picture = shot(glass()).render();
        let (mean, most) = off(&picture, |x, y| through_a_ball(at_the_ball(), film(x, y), room, past));
        println!("{what}: {mean:.4} off on the whole, {most:.4} at most");
        assert!(mean < 0.003 && most < 0.015, "{what}: through the ball it is {mean:.4} off, {most:.4} at most");
        // And a chrome ball mirrors the room, whatever is behind it.
        let chrome = || Material { base_metalness: 1.0, base_color: Spectrum::ONE, specular_color: Spectrum::ONE, specular_roughness: 0.0, ..Default::default() };
        let alone = Shot::of(vec![(ball(), Vec3::ZERO, chrome())], room, Background::Environment, at_the_ball()).render();
        let (mean, most) = off(&shot(chrome()).render(), |x, y| through_a_ball(at_the_ball(), film(x, y), room, past).map(|_| std::array::from_fn(|c| alone[(y * SIZE + x) * 4 + c])));
        println!("{what}: a mirror {mean:.4} off the room on the whole, {most:.4} at most");
        assert!(alone[(SIZE * SIZE / 2 + SIZE / 2) * 4] > 0.5 * room.r && mean < 0.002 && most < 0.01, "{what}: a mirror is {mean:.4} off the room, {most:.4} at most");
    }
}

/// A pane before a colour, in a room of another: clear, tinted and frosted.
/// All its light is from the one or the other, so by a colour that is only in
/// some channels the share of each is known; the two are what the pane shows
/// in the room alone.
#[test]
fn a_pane_shows_a_colour_behind_it() {
    if !installed() {
        return;
    }
    let camera = || {
        let mut camera = Camera::look_at(vec3(0.0, 0.0, 6.0), Vec3::ZERO, Vec3::Y);
        camera.set_vertical_fov(20f32.to_radians(), 1.0);
        camera
    };
    const ROOM: f32 = 0.2;
    let tint = Spectrum { r: 0.8, g: 0.8, b: 0.8 };
    let through = (1.0 - mirrored(1.0)) / (1.0 + mirrored(1.0));
    for (what, material, least) in [
        ("clear", glass(), through - 0.005),
        ("all but clear", Material { specular_roughness: 0.04, ..glass() }, through - 0.01),
        ("tinted", Material { transmission_color: tint, ..glass() }, 0.8 * through - 0.01),
        ("frosted", Material { specular_roughness: 0.4, ..glass() }, 0.6),
    ] {
        let render = |background: Background| {
            let shot = Shot::of(vec![(pane(&camera()), Vec3::ZERO, material.clone())], Spectrum::ONE * ROOM, background, camera()).render();
            let mean = |channel: usize| (0..SIZE * SIZE).map(|at| shot[at * 4 + channel]).sum::<f32>() / (SIZE * SIZE) as f32;
            ([mean(0), mean(1), mean(2)], (0..SIZE * SIZE).map(|at| shot[at * 4 + 3]).fold(f32::INFINITY, f32::min))
        };
        let (room, _) = render(Background::Environment);
        let (colour, alpha) = render(Background::Color(Spectrum { r: 1.0, g: 0.0, b: ROOM }));
        let share = colour[0] - colour[1];
        println!("{what}: {share:.4} of the colour behind it, {:.4} of the room, and {:.4} in the room alone", colour[1] / ROOM, room[0] / ROOM);
        // Nothing of what goes under the picture shows through it a second time.
        assert!(alpha > 0.999, "{what}: the glass is see-through to what goes under the picture, {alpha}");
        assert!(share > least && share < 0.95, "{what}: {share:.4} of the colour behind the glass is seen, of {least:.4}");
        // A colour the room's own changes nothing.
        assert!((colour[2] - room[2]).abs() < 0.01 * ROOM, "{what}: {:.4} before the room's own colour, {:.4} in the room", colour[2], room[2]);
    }
}

/// Redder to the right and greener down.
fn photograph() -> Background {
    let image = Image {
        width: 64,
        height: 64,
        channels: 3,
        data: (0..64 * 64).flat_map(|i| [(i % 64) as f32 / 63.0, (i / 64) as f32 / 63.0, 0.3]).collect(),
        color_space: tequila_texture::ColorSpace::Raw,
    };
    Background::Backplate { image: Arc::new(image) }
}

/// A ball turns a photograph behind it over, as a glass ball held up to a
/// place does, by as much as it turns the view.
#[test]
fn a_backplate_is_bent_as_glass_bends_it() {
    if !installed() {
        return;
    }
    let mut camera = Camera::look_at(vec3(0.0, 0.0, 1.4), Vec3::ZERO, Vec3::Y);
    camera.set_vertical_fov(27f32.to_radians(), 1.0);
    let (plate, room) = (photograph(), Environment::uniform(Spectrum::ZERO));
    let lies = camera.picture_view(1.0, None).expect("a picture with edges");
    let ball = tequila_scene::demo::uv_sphere(BALL, 256, 128);
    let picture = Shot { samples: 1024, ..Shot::of(vec![(ball, Vec3::ZERO, glass())], Spectrum::ZERO, plate.clone(), camera) }.render();
    // Where the ball turns the view by less than the backdrop's edge, which
    // Cycles tells by where the view left the ball.
    let near = |x: usize, y: usize| (film(x, y) - vec2(0.5, 0.5)).length() < 0.27;
    let want = |x: usize, y: usize| {
        let past = |view: Vec3, direction: Vec3| plate.past_glass(&room, Vec3::ZERO, direction, lies.past_glass(film(x, y), view, Vec3::ZERO, direction), view);
        through_a_ball(camera, film(x, y), Spectrum::ZERO, past).filter(|_| near(x, y))
    };
    let (mean, most) = off(&picture, want);
    let (left, right) = (want(SIZE / 2 - 6, SIZE / 2).expect("in the ball"), want(SIZE / 2 + 6, SIZE / 2).expect("in the ball"));
    println!("a ball: {mean:.4} off on the whole, {most:.4} at most; red {:.3} on its left and {:.3} on its right", left[0], right[0]);
    assert!(left[0] > right[0] + 0.1, "the ball does not turn the photograph over");
    assert!(mean < 0.01 && most < 0.05, "the photograph in the ball is {mean:.4} off, {most:.4} at most");
}

/// A backplate is a picture laid under the render, and seen through a thin
/// pane it is where it is beside it, whatever the lens.
#[test]
fn a_backplate_is_in_its_place_through_a_pane() {
    if !installed() {
        return;
    }
    let looking = |projection: Projection| {
        let mut camera = Camera::look_at(vec3(1.0, 0.7, 4.0), Vec3::ZERO, Vec3::Y);
        camera.projection = projection;
        camera
    };
    let plate = photograph();
    let room = Environment::uniform(Spectrum::ZERO);
    let through = (1.0 - mirrored(1.0)) / (1.0 + mirrored(1.0));
    for (what, projection) in [
        ("a plain lens", Projection::Perspective { focal_length_mm: 85.0 }),
        ("a shifted one", Projection::Shift { focal_length_mm: 85.0, shift_x: 0.15, shift_y: -0.1 }),
        ("none", Projection::Orthographic { scale: 0.5 }),
    ] {
        let picture = Shot::of(vec![(pane(&looking(projection)), Vec3::ZERO, glass())], Spectrum::ZERO, plate.clone(), looking(projection)).render();
        let (mean, most) = off(&picture, |x, y| {
            let there = plate.radiance(&room, Vec3::ZERO, Vec3::Z, film(x, y)) * through;
            Some([there.r, there.g, there.b])
        });
        println!("{what}: {mean:.4} off on the whole, {most:.4} at most");
        assert!(mean < 0.01 && most < 0.03, "with {what} the plate is {mean:.4} off through the pane, {most:.4} at most");
    }
}

/// Through a pane the floor is what is behind it times the light that reaches
/// it, as it is beside the pane: next to a black ball, the sky less the ball's
/// part of it.
#[test]
fn a_pane_shows_the_shadow_on_the_floor() {
    if !installed() {
        return;
    }
    const RADIUS: f32 = 0.2;
    let middle = vec3(0.0, RADIUS * 1.1, 0.0);
    let camera = || {
        let mut camera = Camera::look_at(vec3(0.0, 3.0, 3.0), Vec3::ZERO, Vec3::Y);
        camera.set_vertical_fov(13f32.to_radians(), 1.0);
        camera
    };
    let kept = |x: usize, y: usize| {
        let ray = camera().pick_ray(film(x, y), 1.0);
        let away = middle - ray.origin;
        if (away - ray.direction * away.dot(ray.direction)).length() < RADIUS * 1.15 {
            return None;
        }
        let across = ray.origin + ray.direction * (-ray.origin.y / ray.direction.y) - middle;
        let far = across.dot(across);
        Some(1.0 - RADIUS * RADIUS * middle.y / (far * far.sqrt()))
    };
    let black = Material { specular_weight: 0.0, ..Material::plastic(Spectrum::ZERO, 1.0) };
    let ball = || (tequila_scene::demo::uv_sphere(RADIUS, 96, 48), middle, black.clone());
    let (room, colour) = (Spectrum::ONE * 0.5, Spectrum { r: 1.0, g: 0.3, b: 0.1 });
    for (what, background, behind) in [("a colour", Background::Color(colour), colour), ("the room", Background::Environment, room), ("a photograph", photograph(), Spectrum::ONE)] {
        let shot = |floor: Option<ShadowCatcher>| Shot { floor, ..Shot::of(vec![(pane(&camera()), Vec3::ZERO, glass()), ball()], room, background.clone(), camera()) };
        // What the pane shows of nothing but the backdrop, its own mirroring
        // with it.
        let open = shot(None).render();
        let picture = shot(Some(ShadowCatcher::default())).render();
        let outside = mirrored(1.0) * 2.0 / (1.0 + mirrored(1.0));
        let want = |x: usize, y: usize| {
            let at = |c: usize| open[(y * SIZE + x) * 4 + c];
            let mirror = [room.r, room.g, room.b].map(|v| v * outside);
            kept(x, y).map(|kept| std::array::from_fn(|c| mirror[c] + (at(c) - mirror[c]) * kept))
        };
        let darkest = (0..SIZE * SIZE).filter_map(|i| kept(i % SIZE, i / SIZE)).fold(1.0, f32::min);
        let (mean, most) = off(&picture, want);
        println!("before {what}: {mean:.4} off on the whole, {most:.4} at most, the darkest place {darkest:.3}");
        assert!(darkest < 0.75, "the shadow is too faint to tell ({darkest:.3})");
        assert!(mean < 0.01 * behind.r.max(0.5) && most < 0.05 * behind.r.max(0.5), "before {what} the shadow through the pane is {mean:.4} off, {most:.4} at most");
    }
}
