//! A clean backdrop with the pin lighting intact.
//!
//! Pins are painted onto the environment, so they light the scene *and* show up
//! behind it. For a product shot on a white sweep that second part is usually
//! not wanted, and the answer already exists: §1.5 decouples the background
//! from the lighting, so a solid background colour replaces what the camera
//! sees and not one photon landing on the product.
//!
//! That is a claim about behaviour, written into `docs/06` and a commit
//! message, so it is a test. Reading `Background::radiance` and
//! `past_the_scene` and concluding it must be so is how this project has
//! been wrong before.
//!
//! And what the backdrop is to a mirror and to glass: a mirror shows what
//! lights the product, and glass shows the backdrop behind it.

use tequila_core::ids::{InstanceId, MaterialId, MeshId};
use tequila_core::math::{vec2, vec3, Transform, Vec3};
use tequila_core::spectrum::Spectrum;
use tequila_materials::material_type::MaterialType;
use tequila_render_core::environment::{Background, Environment};
use tequila_render_core::framebuffer::Framebuffer;
use tequila_render_core::pins::{composite, Pin};
use tequila_render_core::scene::{Instance, Mesh, SceneSnapshot};
use tequila_render_core::scheduler::ProgressiveSchedule;
use tequila_render_cpu::{render_pass, Device, EmbreeIntersector, RenderContext};
use tequila_texture::image::{ColorSpace, Image};
use std::sync::Arc;

/// A big softbox above and slightly in front, bright enough to dominate.
fn key_light() -> Pin {
    Pin {
        name: "Key".into(),
        direction: vec3(0.0, 0.7, 0.7),
        angular_size: vec2(1.1, 1.1),
        softness: 0.5,
        intensity: 25.0,
        ..Default::default()
    }
}

/// A second softbox out beyond the product, up and to one side.
///
/// The camera sees this one: it sits clear of the sphere's silhouette, in the
/// upper-left of the frame. A light that lights the camera-facing side of a
/// product is behind the camera and cannot be seen, so a test about what is in
/// the backdrop needs a light that is somewhere else.
fn visible_light() -> Pin {
    Pin {
        name: "Visible".into(),
        direction: vec3(-0.45, 0.38, -0.81),
        angular_size: vec2(0.45, 0.45),
        softness: 0.4,
        intensity: 20.0,
        ..Default::default()
    }
}

fn environment_with_pin() -> Environment {
    // A dim even sky, so the pin is the light that matters and the difference
    // below cannot come from the sky alone.
    let mut base = Image {
        width: 256,
        height: 128,
        channels: 3,
        data: vec![0.02; 256 * 128 * 3],
        color_space: ColorSpace::Raw,
    };
    base.color_space = ColorSpace::Raw;
    Environment::new(
        Arc::new(composite(&base, &[key_light(), visible_light()])),
        1.0,
    )
}

fn render(background: Background) -> Framebuffer {
    let sphere = tequila_scene::demo::uv_sphere(0.8, 48, 24);
    let mut scene = SceneSnapshot::new(
        vec![Arc::new(sphere)],
        vec![Instance::new(InstanceId(0), MeshId(0), MaterialId(0))
            .with_transform(Transform::IDENTITY)],
        vec![MaterialType::Diffuse.defaults()],
        Arc::new(environment_with_pin()),
    );
    scene.background = background;

    let device = Device::shared().expect("an Embree device");
    let intersector = EmbreeIntersector::build(&device, scene).expect("builds");
    let mut framebuffer = Framebuffer::new(48, 48);
    let context = RenderContext {
        camera: tequila_render_core::camera::Camera::look_at(
            vec3(0.0, 0.0, 7.0),
            Vec3::ZERO,
            Vec3::Y,
        ),
        ..RenderContext::default()
    };
    render_pass(
        &intersector,
        &mut framebuffer,
        &context,
        &ProgressiveSchedule::default(),
        48,
    );
    framebuffer
}

/// Mean brightness over a patch, so a few noisy pixels cannot decide anything.
fn patch(image: &Framebuffer, x0: usize, y0: usize, size: usize) -> f32 {
    let mut total = 0.0;
    for y in y0..y0 + size {
        for x in x0..x0 + size {
            total += image.pixel(x, y).mean().g;
        }
    }
    total / (size * size) as f32
}

/// The brightest pixel in a box. What a mirror needs: it reflects the softbox
/// as a small bright spot, and a patch mean around that spot washes it out.
fn brightest(image: &Framebuffer, x0: usize, y0: usize, x1: usize, y1: usize) -> f32 {
    let mut best = 0.0f32;
    for y in y0..y1 {
        for x in x0..x1 {
            best = best.max(image.pixel(x, y).mean().g);
        }
    }
    best
}

/// Switching the background to a solid colour changes the backdrop and leaves
/// the light on the product alone.
#[test]
fn a_solid_background_hides_the_pin_without_unlighting_the_product() {
    let showing = render(Background::Environment);
    let clean = render(Background::Color(Spectrum::splat(0.5)));

    // The corner is empty space: the backdrop, and it must change.
    let corner_showing = patch(&showing, 1, 1, 6);
    let corner_clean = patch(&clean, 1, 1, 6);
    assert!(
        (corner_clean - 0.5).abs() < 0.02,
        "the backdrop reads {corner_clean} rather than the colour asked for"
    );
    assert!(
        (corner_showing - corner_clean).abs() > 0.05,
        "the backdrop did not change ({corner_showing} against {corner_clean}), \
         so this test is comparing two identical pictures"
    );

    // The top of the sphere faces the key light. Its brightness comes from the
    // environment on both renders and must not move.
    let lit_showing = patch(&showing, 22, 19, 4);
    let lit_clean = patch(&clean, 22, 19, 4);
    assert!(
        lit_showing > 0.15,
        "the pin is not lighting the sphere at all ({lit_showing}), so there is \
         nothing for this test to protect"
    );
    assert!(
        (lit_showing - lit_clean).abs() < 0.02,
        "hiding the background changed the light on the product from \
         {lit_showing} to {lit_clean}; §1.5 says the two are decoupled"
    );
}

/// A mirror shows what lights the scene, whatever stands behind it.
///
/// The camera's backdrop is behind the product. A solid colour used to
/// replace the view along the whole chain of mirrors, so a clean backdrop
/// took the softboxes out of chrome, and a backplate showed in it the piece
/// of the photograph the chrome covered.
#[test]
fn a_mirror_keeps_the_softbox_before_a_solid_background() {
    let mut mirror = MaterialType::Metal.defaults();
    mirror.specular_roughness = 0.0;
    mirror.base_metalness = 1.0;
    let showing = shot(environment_with_pin(), Background::Environment, uv_ball(), mirror.clone());
    let clean = shot(environment_with_pin(), Background::Color(Spectrum::splat(0.05)), uv_ball(), mirror);

    // The top of the sphere mirrors the sky above it, where the softbox is.
    let reflection_showing = brightest(&showing, 16, 14, 32, 30);
    let reflection_clean = brightest(&clean, 16, 14, 32, 30);
    assert!(reflection_showing > 0.2, "the mirror is not reflecting the softbox at all ({reflection_showing})");
    assert!(
        (reflection_clean - reflection_showing).abs() < 0.02,
        "a solid background changed the softbox in the mirror from {reflection_showing} to {reflection_clean}"
    );
}

fn uv_ball() -> Mesh {
    tequila_scene::demo::uv_sphere(0.8, 48, 24)
}

/// A flat block of glass across the view, `count` of them one behind another.
fn slabs(count: usize) -> Mesh {
    let mut positions = Vec::new();
    let mut indices = Vec::new();
    for slab in 0..count {
        let z = 0.5 - 0.6 * slab as f32;
        for (at, normal) in [(z, 1.0f32), (z - 0.3, -1.0)] {
            let first = positions.len() as u32;
            for (x, y) in [(-3.0f32, -3.0f32), (3.0, -3.0), (3.0, 3.0), (-3.0, 3.0)] {
                positions.push(vec3(x, y, at));
            }
            let order: [u32; 6] = if normal > 0.0 { [0, 1, 2, 0, 2, 3] } else { [0, 2, 1, 0, 3, 2] };
            indices.extend(order.map(|i| first + i));
        }
    }
    Mesh::new(positions, indices)
}

/// One part before the camera at 48 by 48, 64 samples.
fn shot(environment: Environment, background: Background, mesh: Mesh, material: tequila_materials::openpbr::Material) -> Framebuffer {
    let mut scene = SceneSnapshot::new(
        vec![Arc::new(mesh)],
        vec![Instance::new(InstanceId(0), MeshId(0), MaterialId(0)).with_transform(Transform::IDENTITY)],
        vec![material],
        Arc::new(environment),
    );
    scene.background = background;
    let device = Device::shared().expect("an Embree device");
    let intersector = EmbreeIntersector::build(&device, scene).expect("builds");
    let mut framebuffer = Framebuffer::new(48, 48);
    let context = RenderContext {
        camera: tequila_render_core::camera::Camera::look_at(vec3(0.0, 0.0, 7.0), Vec3::ZERO, Vec3::Y),
        ..RenderContext::default()
    };
    render_pass(&intersector, &mut framebuffer, &context, &ProgressiveSchedule::default(), 64);
    framebuffer
}

/// A lit room, 0.4 every way, and what the camera sees in its place: a dark
/// backdrop, 0.05.
fn room_with_a_dark_backdrop() -> Environment {
    let even = |level: f32| Arc::new(Image { width: 64, height: 32, channels: 3, data: vec![level; 64 * 32 * 3], color_space: ColorSpace::Raw });
    let mut environment = Environment::new(even(0.4), 1.0);
    environment.set_camera_image(Some(even(0.05)));
    environment.set_glass_image(Some(even(0.05)));
    environment
}

fn glass(roughness: f32) -> tequila_materials::openpbr::Material {
    tequila_materials::openpbr::Material { specular_roughness: roughness, transmission_color: Spectrum::ONE, ..MaterialType::GlassSolid.defaults() }
}

/// Clear glass shows the backdrop that stands behind it, however the
/// backdrop is made, and not the room that lights the product: a bottle on a
/// dark sweep is dark where it is clear. All the room adds is what the glass
/// mirrors of it, 4% at each face.
#[test]
fn clear_glass_shows_the_backdrop_behind_it() {
    let photograph = Arc::new(Image { width: 8, height: 8, channels: 3, data: vec![0.05; 8 * 8 * 3], color_space: ColorSpace::Raw });
    for (name, environment, background) in [
        ("a pin only the camera sees", room_with_a_dark_backdrop(), Background::Environment),
        ("a colour", room_with_a_dark_backdrop(), Background::Color(Spectrum::splat(0.05))),
        ("a backplate", room_with_a_dark_backdrop(), Background::Backplate { image: photograph }),
    ] {
        let picture = shot(environment, background, slabs(1), glass(0.0));
        // 0.05 through a slab that mirrors 7.7% of the room's 0.4.
        let seen = patch(&picture, 20, 20, 8);
        assert!((seen - 0.077).abs() < 0.01, "{name}: a clear slab shows {seen} where the backdrop is 0.05 and the room 0.4");
    }
}

/// And so does frosted glass, whose light samples and bounces have to agree
/// on what is there: turning a clear part a little rough must not fill it
/// with the room.
#[test]
fn frosted_glass_shows_the_backdrop_behind_it() {
    let clear = patch(&shot(room_with_a_dark_backdrop(), Background::Environment, slabs(1), glass(0.0)), 20, 20, 8);
    for roughness in [0.02, 0.1, 0.2] {
        for (name, background) in [("pin", Background::Environment), ("colour", Background::Color(Spectrum::splat(0.05)))] {
            let seen = patch(&shot(room_with_a_dark_backdrop(), background, slabs(1), glass(roughness)), 20, 20, 8);
            assert!((seen - clear).abs() < 0.02, "{name}: a slab of roughness {roughness} shows {seen}, a clear one {clear}");
        }
    }
}

/// Clear glass stays clear however much of it the camera looks through.
/// Path regularization roughened every surface from the third on, and what
/// was seen past it was the light on a frosted pane.
#[test]
fn clear_glass_behind_clear_glass_shows_the_backdrop() {
    let seen = patch(&shot(room_with_a_dark_backdrop(), Background::Environment, slabs(3), glass(0.0)), 20, 20, 8);
    // Three slabs mirror 20% of the room between them.
    assert!((seen - 0.12).abs() < 0.015, "three clear slabs show {seen} where the backdrop is 0.05 and the room 0.4");
}

/// A backdrop does not stand all round the product: glass that turns the
/// view far enough shows the lit room beside it, which is what draws the
/// edges of a bottle shot against black.
#[test]
fn glass_that_turns_the_view_aside_shows_the_room() {
    let picture = shot(room_with_a_dark_backdrop(), Background::Environment, uv_ball(), glass(0.0));
    let middle = patch(&picture, 22, 22, 4);
    let rim = brightest(&picture, 10, 20, 24, 28);
    assert!(middle < 0.12, "the middle of a glass ball shows {middle} where the backdrop behind it is 0.05");
    assert!(rim > 0.3, "the rim of a glass ball shows {rim} of a room of 0.4");
}

/// Nor is a cloudy body a view of the backdrop: what scatters in it is the
/// light that reaches it, from the room.
#[test]
fn a_backdrop_does_not_light_a_cloudy_body() {
    let cloudy = tequila_materials::openpbr::Material { transmission_scatter: Spectrum::splat(0.95), transmission_depth: 0.05, ..glass(0.0) };
    let seen = |level: f32| patch(&shot(room_with_a_dark_backdrop(), Background::Color(Spectrum::splat(level)), uv_ball(), cloudy.clone()), 22, 22, 4);
    let (dark, bright) = (seen(0.0), seen(5.0));
    assert!(dark > 0.1, "the cloudy ball is not lit at all ({dark})");
    assert!((dark - bright).abs() < 0.01, "a brighter backdrop lit a cloudy ball: {dark} to {bright}");
}

/// The backdrop lights nothing, through glass either: a white part under a
/// pane is lit by the room alone.
#[test]
fn a_backdrop_seen_through_glass_lights_nothing() {
    let lit = |level: f32| {
        let mut scene = SceneSnapshot::new(
            vec![Arc::new(slabs(1)), Arc::new(tequila_scene::demo::uv_sphere(0.4, 32, 16))],
            vec![
                Instance::new(InstanceId(0), MeshId(0), MaterialId(0)).with_transform(Transform::IDENTITY),
                Instance::new(InstanceId(1), MeshId(1), MaterialId(1)).with_transform(Transform::translation(vec3(0.0, 0.0, -0.8))),
            ],
            vec![glass(0.0), MaterialType::Diffuse.defaults()],
            Arc::new(room_with_a_dark_backdrop()),
        );
        scene.background = Background::Color(Spectrum::splat(level));
        let device = Device::shared().expect("an Embree device");
        let intersector = EmbreeIntersector::build(&device, scene).expect("builds");
        let mut framebuffer = Framebuffer::new(48, 48);
        let context = RenderContext {
            camera: tequila_render_core::camera::Camera::look_at(vec3(0.0, 0.0, 7.0), Vec3::ZERO, Vec3::Y),
            ..RenderContext::default()
        };
        render_pass(&intersector, &mut framebuffer, &context, &ProgressiveSchedule::default(), 64);
        patch(&framebuffer, 22, 22, 4)
    };
    let (dark, bright) = (lit(0.0), lit(5.0));
    assert!(dark > 0.1, "the part under the pane is not lit at all ({dark})");
    assert!((dark - bright).abs() < 0.01, "a brighter backdrop lit a part under glass: {dark} to {bright}");
}

/// A pin kept out of the backdrop: a clean backdrop, a lit product, and the
/// softbox still reflected in chrome.
///
/// The pin is left out of the image the camera reads and kept in the one the
/// renderer samples, so the light on the product and the reflection survive.
#[test]
fn a_hidden_pin_still_lights_and_still_reflects() {
    use tequila_render_core::pins::composite_where;

    fn scene_with(hidden: bool, material: tequila_materials::openpbr::Material) -> Framebuffer {
        // Both: the key lights the camera-facing side and is behind the
        // camera, the second one is what the camera can actually see. Hiding
        // applies to both, so the backdrop assertion is about the visible one
        // and the lighting assertion about the key.
        let pins = [
            Pin {
                show_in_background: !hidden,
                ..key_light()
            },
            Pin {
                show_in_background: !hidden,
                ..visible_light()
            },
        ];
        let base = Image {
            width: 256,
            height: 128,
            channels: 3,
            data: vec![0.02; 256 * 128 * 3],
            color_space: ColorSpace::Raw,
        };
        let mut environment =
            Environment::new(Arc::new(composite_where(&base, &pins, |_| true)), 1.0);
        if hidden {
            environment.set_camera_image(Some(Arc::new(composite_where(
                &base,
                &pins,
                |p| p.show_in_background,
            ))));
        }

        let sphere = tequila_scene::demo::uv_sphere(0.8, 48, 24);
        let scene = SceneSnapshot::new(
            vec![Arc::new(sphere)],
            vec![Instance::new(InstanceId(0), MeshId(0), MaterialId(0))
                .with_transform(Transform::IDENTITY)],
            vec![material],
            Arc::new(environment),
        );

        let device = Device::shared().expect("an Embree device");
        let intersector = EmbreeIntersector::build(&device, scene).expect("builds");
        let mut framebuffer = Framebuffer::new(48, 48);
        let context = RenderContext {
            camera: tequila_render_core::camera::Camera::look_at(
                vec3(0.0, 0.0, 7.0),
                Vec3::ZERO,
                Vec3::Y,
            ),
            ..RenderContext::default()
        };
        render_pass(
            &intersector,
            &mut framebuffer,
            &context,
            &ProgressiveSchedule::default(),
            48,
        );
        framebuffer
    }

    let mut mirror = MaterialType::Metal.defaults();
    mirror.specular_roughness = 0.0;
    mirror.base_metalness = 1.0;

    // The backdrop: the pin must be gone from it.
    let shown = scene_with(false, MaterialType::Diffuse.defaults());
    let hidden = scene_with(true, MaterialType::Diffuse.defaults());
    let sky_shown = patch(&shown, 1, 1, 6);
    let sky_hidden = patch(&hidden, 1, 1, 6);
    assert!(
        sky_shown > sky_hidden * 2.0,
        "hiding the pin left the backdrop at {sky_hidden} against {sky_shown}; \
         it is still in the picture"
    );

    // The product: still lit, by the same amount.
    let lit_shown = patch(&shown, 22, 19, 4);
    let lit_hidden = patch(&hidden, 22, 19, 4);
    assert!(
        lit_shown > 0.15 && (lit_shown - lit_hidden).abs() < 0.02,
        "hiding the pin changed the light on the product from {lit_shown} to \
         {lit_hidden}"
    );

    // Chrome: still reflecting it.
    let chrome_shown = brightest(&scene_with(false, mirror.clone()), 16, 14, 32, 30);
    let chrome_hidden = brightest(&scene_with(true, mirror), 16, 14, 32, 30);
    assert!(
        chrome_shown > 0.2,
        "the mirror is not reflecting the softbox at all ({chrome_shown})"
    );
    assert!(
        (chrome_shown - chrome_hidden).abs() < 0.02,
        "hiding the pin took it out of the mirror too ({chrome_hidden} against \
         {chrome_shown}), which is the whole thing this flag exists to avoid"
    );
}
