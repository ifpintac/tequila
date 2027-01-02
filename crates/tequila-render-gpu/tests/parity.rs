//! The card's picture is the processor's (`docs/07` R2.6).
//!
//! `grey_product` from the parity set (R0.3), at its size, samples and seed,
//! through both renderers. They draw the same samples (R2.3) and trace the
//! same paths, so they differ only where floating point sends a path a
//! different way: a ray query and Embree round a triangle's edges
//! differently, the card's division, square root and trigonometry are not
//! correctly rounded, and an FMA here and there. The mean absolute
//! difference must be under 0.002 in scene-linear values, and at most 0.1%
//! of pixels more than 0.02 apart - or, for a scene in [`CHAOTIC`], no more
//! than twice the processor's own floor (see there).

use tequila_render_core::framebuffer::Framebuffer;
use tequila_render_core::scheduler::ProgressiveSchedule;
use tequila_render_core::settings::IntegratorConfig;
use tequila_render_cpu::{render_pass, Device, EmbreeIntersector, RenderContext};
use tequila_render_gpu::device::{self, Needs};
use tequila_render_gpu::transport::{FrameSettings, GpuRenderer, Whole};
use tequila_render_gpu::variants::KernelFeatures;
use tequila_scene::parity;
use tequila_scene::snapshot::{snapshot, MeshCache};

/// The card's renderer for a scene, one built at a time. Each build compiles
/// the transport kernel; when it has changed, that compile is cold and takes
/// gigabytes, and the suite has died with a dozen of them at once. Its
/// kernel is the scene's own variant (`tequila_render_gpu::variants`).
fn renderer(gpu: tequila_render_gpu::GpuDevice, snapshot: &tequila_render_core::scene::SceneSnapshot) -> GpuRenderer {
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    GpuRenderer::new(gpu, snapshot)
}

static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The picture the scene's variant of the kernel gave, `card`, against the
/// whole kernel's: the variant leaves out only what the scene never
/// reaches, so both draw the same samples in the same order, and the two
/// should be one picture to the bit. How many pixels are apart, and by how
/// much; asserted at the end of the shot, once its parity is said.
///
/// The whole kernel is the one a scene is started with: split where the
/// card takes the split's pipelines (`docs/07` D5), as one pipeline where it
/// does not. On an NVIDIA card the whole kernel as one pipeline compiles in
/// 104 s and renders about a thousand times slower since main's correctly
/// rounded square root (`docs/07` R3, the split), and four scenes at once
/// ran past Windows' two seconds until the card dropped out. On a kind of
/// card that is never given the whole kernel (`Whole::Never`) there is no
/// such picture, and nothing is compared.
fn same_as_the_whole_kernel(name: &str, renderer: &mut GpuRenderer, card: &Framebuffer, settings: &FrameSettings, samples: u32) -> usize {
    if Whole::on(&renderer.gpu) == Whole::Never {
        eprintln!("{name}: this card is never given the whole kernel; the scene's own alone is held to the processor");
        return 0;
    }
    // The scene's variant, widened to what the frame's camera reaches.
    let variant = renderer.kernel | renderer.frame_features(settings, card.width, card.height);
    let split = tequila_render_gpu::transport::split_fits(&renderer.gpu);
    {
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if split {
            renderer.set_split_edited(KernelFeatures::ALL, &|source| source);
        } else {
            renderer.set_kernel(KernelFeatures::ALL);
        }
    }
    let mut whole = Framebuffer::new(card.width, card.height);
    renderer.render_pass(&mut whole, settings, samples);
    if split {
        renderer.set_split(false);
    }
    let bits = |p: &tequila_render_core::framebuffer::Pixel| {
        [
            p.sum.r.to_bits(), p.sum.g.to_bits(), p.sum.b.to_bits(), p.background_sum.r.to_bits(), p.background_sum.g.to_bits(), p.background_sum.b.to_bits(),
            p.coverage_sum.to_bits(), p.clamped_energy.to_bits(), p.samples, p.albedo_sum.r.to_bits(), p.albedo_sum.g.to_bits(), p.albedo_sum.b.to_bits(),
            p.normal_sum.x.to_bits(), p.normal_sum.y.to_bits(), p.normal_sum.z.to_bits(), p.first_instance,
        ]
    };
    let differs: Vec<bool> = card.pixels().iter().zip(whole.pixels()).map(|(a, b)| bits(a) != bits(b) || a.sum_squared_luminance.to_bits() != b.sum_squared_luminance.to_bits()).collect();
    let differing = differs.iter().filter(|d| **d).count();
    // TEQUILA_PARITY_PNG=folder: which pixels, white.
    if let (true, Ok(folder)) = (differing > 0, std::env::var("TEQUILA_PARITY_PNG")) {
        let rgba = differs.iter().flat_map(|d| if *d { [255; 4] } else { [0, 0, 0, 255] }).collect();
        let frame = tequila_texture::video::Frame { width: card.width, height: card.height, rgba, seconds: 0.0 };
        tequila_texture::video::save_png(&frame, &std::path::Path::new(&folder).join(format!("{name}-kernels.png"))).expect("writes");
    }
    let (mut sum, mut worst, mut mean_variant, mut mean_whole) = (0.0f64, 0.0f32, 0.0f64, 0.0f64);
    for (a, b) in card.pixels().iter().zip(whole.pixels()) {
        let (a, b) = (a.mean(), b.mean());
        let d = (a.r - b.r).abs().max((a.g - b.g).abs()).max((a.b - b.b).abs());
        sum += d as f64;
        worst = worst.max(d);
        mean_variant += (a.r + a.g + a.b) as f64;
        mean_whole += (b.r + b.g + b.b) as f64;
    }
    let n = card.pixels().len() as f64;
    eprintln!(
        "{name}: its kernel keeps {}; {differing} pixels apart from the whole kernel's picture{} (mean {:.6} against {:.6}, mean |difference| {:.2e}, worst {:.2e})",
        variant.names(),
        if split { ", split" } else { "" },
        mean_variant / (3.0 * n),
        mean_whole / (3.0 * n),
        sum / n,
        worst
    );
    differing
}

/// The samples of each scene the split is held to the variant over: its
/// first, every pixel's, a path each through every part the scene reaches.
/// The split renders walks many times slower (`docs/07` R3, the split), and
/// all 256 of a subsurface wall's took the set from 35 minutes to hours;
/// `tests/split.rs` holds six scenes' every sample.
const SPLIT_SAMPLES: u32 = 16;

/// The picture the scene's variant gives split into its pipelines (`docs/07`
/// D5, `tequila_render_gpu::lanes`), against the variant's as one pipeline,
/// over its first [`SPLIT_SAMPLES`] samples: a lane carries every variable
/// from one pipeline to the next unchanged, so both trace the same paths
/// with the same draws, and the two should be one picture to the bit. How
/// many pixels are apart.
fn same_split(name: &str, renderer: &mut GpuRenderer, card: &Framebuffer, settings: &FrameSettings, samples: u32) -> usize {
    let samples = samples.min(SPLIT_SAMPLES);
    match Whole::on(&renderer.gpu) {
        Whole::Split => {}
        Whole::Never => return 0,
        Whole::One => {
            eprintln!("{name}: this card does not take the split's pipelines; its whole kernel is one pipeline");
            return 0;
        }
    }
    {
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        // Back to the scene's own variant.
        renderer.set_kernel(KernelFeatures::NONE);
    }
    let mut one = Framebuffer::new(card.width, card.height);
    renderer.render_pass(&mut one, settings, samples);
    {
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        renderer.set_split(true);
    }
    let mut split = Framebuffer::new(card.width, card.height);
    renderer.render_pass(&mut split, settings, samples);
    renderer.set_split(false);
    let bits = |p: &tequila_render_core::framebuffer::Pixel| {
        [
            p.sum.r.to_bits(), p.sum.g.to_bits(), p.sum.b.to_bits(), p.background_sum.r.to_bits(), p.background_sum.g.to_bits(), p.background_sum.b.to_bits(),
            p.coverage_sum.to_bits(), p.clamped_energy.to_bits(), p.samples, p.albedo_sum.r.to_bits(), p.albedo_sum.g.to_bits(), p.albedo_sum.b.to_bits(),
            p.normal_sum.x.to_bits(), p.normal_sum.y.to_bits(), p.normal_sum.z.to_bits(), p.first_instance,
        ]
    };
    let differing = one.pixels().iter().zip(split.pixels()).filter(|(a, b)| bits(a) != bits(b) || a.sum_squared_luminance.to_bits() != b.sum_squared_luminance.to_bits()).count();
    eprintln!("{name}: split into its pipelines, {differing} pixels apart from its picture as one over its first {samples} samples");
    differing
}

#[test]
fn the_grey_product_is_the_processors_picture() {
    same_picture("grey_product");
}

/// R3 tier A's surface: plastics, metals and a diffuse part, with mirror
/// bounces and the stack's lobe choice.
#[test]
fn the_product_in_its_materials_is_the_processors_picture() {
    same_picture("product_materials");
}

/// R3 tier A's floor: the environment's ground as a shadow catcher, its
/// shadow, its mirror reflection and the coverage it takes.
#[test]
fn the_product_on_its_floor_is_the_processors_picture() {
    same_picture("product_floor");
}

/// The floor's blurred reflection, weakened by Fresnel and fading by height,
/// over a tinted shadow.
#[test]
fn the_product_on_a_glossy_floor_is_the_processors_picture() {
    same_picture("product_floor_glossy");
}

/// A studio floor: occlusion shadows, the bounce the product sees, a
/// reflection fading by distance.
#[test]
fn the_product_on_a_studio_floor_is_the_processors_picture() {
    same_picture("product_floor_studio");
}

/// Ground illumination: the floor a bounce meets is shaded, not passed.
#[test]
fn the_product_on_a_lit_floor_is_the_processors_picture() {
    same_picture("product_floor_lit");
}

#[test]
fn looks_over_a_lit_floor_match() {
    same_picture("looks_over_a_lit_floor");
}

/// The lamps: a key, a fill and a rim, chosen down the light hierarchy, two
/// with stand-ins; the bounces that meet them, the mirrors that show them,
/// Filter Glossy.
#[test]
fn the_lamp_lit_product_is_the_processors_picture() {
    same_picture("lamp_lit");
}

/// A studio: the sky and three softboxes falling off to their edges, out of
/// the camera's sight, chosen by the alias table.
#[test]
fn the_product_in_a_studio_is_the_processors_picture() {
    same_picture("studio_lamps");
}

/// Image textures through the mesh's UVs: sRGB bytes, grey bytes, half
/// floats, from the product's feet to the horizon so every level shows.
#[test]
fn the_textured_product_is_the_processors_picture() {
    same_picture("textured_product");
}

/// Projected pictures: tri-planar, planar (a clamped label and its alpha),
/// spherical, cylindrical, a Mapping 2D read by a node, a picture at a
/// place the graph worked out.
#[test]
fn the_projected_product_is_the_processors_picture() {
    same_picture("projected_product");
}

/// Labels: planar and one-sided, one over another, in foil and in a coloured
/// ink, over a driven surface and a placed one, tri-planar, cylindrical,
/// spherical on glass, and through the UVs.
#[test]
fn the_labelled_product_is_the_processors_picture() {
    same_picture("labelled_product");
}

/// Materials mixed with others: by a number, by a program, one on another,
/// one added; on glass and over skin, grained, rounded, brushed and
/// labelled.
#[test]
fn the_mixed_product_is_the_processors_picture() {
    same_picture("mixed_product");
}

/// Bumps from pictures: a height map through a Bump node, a normal map
/// through the UVs, the normal map laid down tri-planar and planar.
#[test]
fn the_bumped_product_is_the_processors_picture() {
    same_picture("bumped_product");
}

/// Lamps the camera sees: a softbox's stand-in glowing as it lights, and
/// mirrored by the lamp itself; a disc's stand-in seen from behind.
#[test]
fn lamps_in_view_are_the_processors_picture() {
    same_picture("lamps_in_view");
}

/// Glass: a smooth ball of solid glass split at, refracted through,
/// absorbing inside, passed by shadow rays and the bounces that pass it,
/// seen as glass by those that see.
#[test]
fn the_glass_ball_is_the_processors_picture() {
    same_picture("glass_ball");
}

/// Glass on the floor: the floor's shadow through it, its reflection
/// seeing it.
#[test]
fn a_glass_ball_on_the_floor_is_the_processors_picture() {
    same_picture("glass_ball_floor");
}

/// Rough glass under a coat on the floor: the rough transmission lobe from
/// both sides, light sampled through it, no clear glass for shadow rays.
#[test]
fn rough_glass_on_the_floor_is_the_processors_picture() {
    same_picture("rough_glass_floor");
}

/// Glass a little rougher than clear on the floor, as amber bottle glass is:
/// the floor through it, shadow and all, by its light samples and by the
/// paths that go on through it.
#[test]
fn glass_a_little_rough_on_the_floor_is_the_processors_picture() {
    use tequila_materials::material_type::MaterialType;
    let scene = parity::scene("rough_glass_floor").expect("the parity set has it");
    let mut document = scene.document();
    let mut blocks = 0;
    let keys: Vec<_> = document.materials.keys().collect();
    for key in keys.iter() {
        let mut definition = document.materials.get(*key).expect("its own key").clone();
        let material = definition.graph.material_mut();
        if material.transmission_weight == 0.9 {
            let transmission_color = material.transmission_color;
            *material = tequila_materials::openpbr::Material { specular_roughness: 0.06, transmission_color, transmission_depth: 0.15, ..MaterialType::GlassSolid.defaults() };
            document.materials.insert_with_key(*key, definition);
            blocks += 1;
        }
    }
    assert_eq!(blocks, 1, "the glass block is another");
    let camera = scene.camera(&document);
    same_shot(Shot { name: "slightly_rough_glass_floor".into(), document, camera, width: scene.width, height: scene.height, samples: scene.samples, seed: scene.seed, cache: scene.cache() });
}

/// Metal from polished to rough, gloss, frosted glass and felt on a floor
/// that `ground` sets: what each sees of its shadow and its reflection, by a
/// bounce and by the light sample past it, or of its glow
/// (`integrator::floor_leaves`; `tequila-render-cpu`'s `satin_floor.rs` holds
/// the processor's to a real floor).
fn looks_over_a_floor(name: &str, lighting: IntegratorConfig, ground: &[tequila_scene::command::EnvironmentParameter]) {
    looks_over(name, lighting, ground, |_| {});
}

/// [`looks_over_a_floor`], the document changed once more at the end.
fn looks_over(name: &str, lighting: IntegratorConfig, ground: &[tequila_scene::command::EnvironmentParameter], change: impl FnOnce(&mut tequila_scene::SceneDocument)) {
    use tequila_core::spectrum::Spectrum;
    use tequila_materials::{fresnel::metals::ALUMINIUM, material_type::MaterialType, openpbr::Material};
    use tequila_scene::command::{Command, CommandBus, EnvParam, EnvironmentParameter};
    let scene = parity::scene("looks_over_a_lit_floor").expect("the parity set has it");
    let mut document = scene.document();
    // The set's row of balls, in other materials: no clear glass, past which
    // the sky's light sample does not look for the floor.
    let looks = [
        Material::metal(ALUMINIUM, 0.0),
        Material::metal(ALUMINIUM, 0.08),
        Material::metal(ALUMINIUM, 0.2),
        Material::metal(ALUMINIUM, 0.45),
        Material { specular_roughness: 0.25, ..MaterialType::GlassSolid.defaults() },
        Material { coat_weight: 1.0, coat_roughness: 0.05, ..Material::plastic(Spectrum { r: 0.05, g: 0.05, b: 0.06 }, 0.3) },
    ];
    for (ball, look) in ["Satin", "Frosted", "Clear", "Felt", "Wax", "Milk"].into_iter().zip(looks) {
        let key = document.tree.iter().find(|n| n.name == ball).and_then(|n| n.material).expect("the row of balls has it");
        let mut definition = document.materials.get(key).expect("its own key").clone();
        *definition.graph.material_mut() = look;
        document.materials.insert_with_key(key, definition);
    }
    let mut bus = CommandBus::new();
    let on = [EnvironmentParameter::flag(EnvParam::GroundEnabled, true), EnvironmentParameter::flag(EnvParam::GroundShadows, true)];
    for parameter in on.into_iter().chain(ground.iter().cloned()) {
        bus.apply(&mut document, Command::SetEnvironmentParameter { parameter }).expect("the ground is set");
    }
    bus.apply(&mut document, Command::SetLightingConfig { config: Box::new(lighting) }).expect("the lighting is set");
    let camera = scene.camera(&document);
    change(&mut document);
    same_shot(Shot { name: name.into(), document, camera, width: scene.width, height: scene.height, samples: scene.samples, seed: scene.seed, cache: scene.cache() });
}

#[test]
fn satin_metal_on_the_floor_is_the_processors_picture() {
    looks_over_a_floor("satin_floor", IntegratorConfig::product(), &[]);
}

#[test]
fn satin_metal_on_a_glossy_floor_is_the_processors_picture() {
    use tequila_scene::command::{EnvParam, EnvironmentParameter};
    looks_over_a_floor("satin_floor_glossy", IntegratorConfig::product(), &[
        EnvironmentParameter::scalar(EnvParam::GroundReflections, 0.8),
        EnvironmentParameter::scalar(EnvParam::GroundReflectionBlur, 0.1),
        EnvironmentParameter::scalar(EnvParam::GroundReflectionFadeDistance, 0.15),
    ]);
}

#[test]
fn satin_metal_on_a_studio_floor_is_the_processors_picture() {
    use tequila_scene::command::{EnvParam, EnvironmentParameter};
    looks_over_a_floor("satin_floor_studio", IntegratorConfig::product(), &[
        EnvironmentParameter::flag(EnvParam::GroundOcclusion, true),
        EnvironmentParameter::scalar(EnvParam::GroundReflections, 0.5),
        EnvironmentParameter::scalar(EnvParam::GroundReflectionFadeDistance, 0.08),
        EnvironmentParameter::new(EnvParam::GroundReflectionFadeBy, tequila_scene::command::EnvValue::Choice("distance")),
    ]);
}

/// A part made to catch the shadows in the ground's place, which casts none
/// itself: the light samples pass it as any part that casts none, and find
/// the shadow on it.
#[test]
fn satin_metal_on_a_part_that_catches_shadows_is_the_processors_picture() {
    use tequila_core::math::{vec3, Transform};
    use tequila_scene::command::{EnvParam, EnvironmentParameter};
    use tequila_scene::tree::{MeshKey, NodeKind, Rays};
    looks_over("satin_floor_part", IntegratorConfig::product(), &[EnvironmentParameter::flag(EnvParam::GroundEnabled, false)], |document| {
        let key = MeshKey(document.geometry.next_key());
        let corners = vec![vec3(-1.5, 0.0, -1.5), vec3(1.5, 0.0, -1.5), vec3(1.5, 0.0, 1.5), vec3(-1.5, 0.0, 1.5)];
        document.geometry.insert_with_key(key, tequila_scene::Mesh::new(corners, vec![0, 2, 1, 0, 3, 2]));
        let roots = document.tree.roots().to_vec();
        let mut nodes: Vec<_> = document.tree.iter().cloned().collect();
        let table = nodes.iter_mut().find(|n| n.name == "Milk").expect("the row of balls has it");
        (table.kind, table.transform) = (NodeKind::Part { mesh: key }, Transform::IDENTITY);
        table.rays = Rays { catcher: true, shadow: false, ..Rays::default() };
        document.tree.restore(nodes, roots).expect("the table is in the tree");
    });
}

/// A floor that is lit as well, and reflects: its reflection is taken up again
/// once the light the product throws on it is traced, whatever that path met.
#[test]
fn satin_metal_on_a_lit_glossy_floor_is_the_processors_picture() {
    use tequila_scene::command::{EnvParam, EnvironmentParameter};
    let lit = IntegratorConfig { ground_illumination: true, ..IntegratorConfig::product() };
    looks_over_a_floor("satin_floor_lit", lit, &[EnvironmentParameter::scalar(EnvParam::GroundReflections, 0.8)]);
}

/// Thin panes, clear and frosted, in front of the product and its lamps.
#[test]
fn panes_in_front_of_the_lamps_are_the_processors_picture() {
    same_picture("pane_and_lamps");
}

/// The same with the lamps hidden from the camera and the panes solid: glass
/// that bends light shows a hidden lamp, which the bare view does not.
#[test]
fn solid_panes_in_front_of_hidden_lamps_are_the_processors_picture() {
    use tequila_scene::command::{Command, CommandBus};
    let scene = parity::scene("pane_and_lamps").expect("the parity set has it");
    let mut document = scene.document();
    let (mut lamps, mut panes) = (0, 0);
    let lit: Vec<_> = document.tree.iter().filter_map(|n| n.kind.light().map(|settings| (n.id, settings.clone()))).collect();
    for (node, mut settings) in lit {
        settings.visibility.camera = false;
        CommandBus::new().apply(&mut document, Command::SetLight { node, settings: Box::new(settings) }).expect("the lamp hidden");
        lamps += 1;
    }
    let keys: Vec<_> = document.materials.keys().collect();
    for key in keys {
        let mut definition = document.materials.get(key).expect("its own key").clone();
        let material = definition.graph.material_mut();
        if material.geometry_thin_walled && material.transmission_weight > 0.5 {
            material.geometry_thin_walled = false;
            document.materials.insert_with_key(key, definition);
            panes += 1;
        }
    }
    assert!(lamps >= 2 && panes == 2, "{lamps} lamps and {panes} panes");
    let camera = scene.camera(&document);
    same_shot(Shot { name: "solid_panes_and_hidden_lamps".into(), document, camera, width: scene.width, height: scene.height, samples: scene.samples, seed: scene.seed, cache: scene.cache() });
}

/// Milk in a glass under lamps: a panel and a small one that light all, and
/// one linked to the milk alone, each met by the paths that leave the milk
/// through the glass and by the light samples on its faces.
#[test]
fn milk_in_glass_under_lamps_is_the_processors_picture() {
    use tequila_scene::command::{Command, CommandBus};
    use tequila_scene::lighting::{Intensity, LightSettings, LightShape};
    use tequila_core::math::{vec3, Transform, Vec3};
    let scene = parity::scene("milk_in_glass").expect("the parity set has it");
    let mut document = scene.document();
    let milk = document.tree.iter().find(|n| n.name == "Milky Liquid").expect("the milk").id;
    let down = Transform::rotation(Vec3::X, std::f32::consts::FRAC_PI_2);
    for (name, size, lumens, at, links) in [
        ("Key", 0.7, 60.0, vec3(0.55, 1.2, 0.95), None),
        ("Small", 0.05, 15.0, vec3(0.0, 0.9, 1.2), None),
        ("For the milk", 0.5, 40.0, vec3(0.3, 1.0, 0.6), Some(milk)),
    ] {
        let mut settings = LightSettings { shape: LightShape::Area { width: size, height: size, disc: false, two_sided: false }, intensity: Intensity::Lumens(lumens), ..LightSettings::default() };
        if let Some(node) = links {
            settings.links = Some(tequila_scene::lighting::LightLinking { exclude: false, nodes: vec![node], product: false });
        }
        let before: Vec<_> = document.tree.iter().map(|n| n.id).collect();
        let mut bus = CommandBus::new();
        bus.apply(&mut document, Command::AddLight { parent: None, name: name.into(), settings: Box::new(settings) }).expect("the lamp added");
        let node = document.tree.iter().map(|n| n.id).find(|id| !before.contains(id)).expect("the lamp's node");
        bus.apply(&mut document, Command::set_transform(node, Transform::translation(at) * down)).expect("the lamp placed");
    }
    let camera = scene.camera(&document);
    same_shot(Shot { name: "milk_in_glass_under_lamps".into(), document, camera, width: scene.width, height: scene.height, samples: scene.samples, seed: scene.seed, cache: scene.cache() });
}

/// A liquid in a hollow glass: nested media by priority, the wall inside
/// the liquid no interface.
#[test]
fn a_liquid_in_glass_is_the_processors_picture() {
    same_picture("liquid_in_glass");
}

/// Parts drawn touching - a drink against its glass, a white filling, glass
/// on a table - are put a hair apart before either renderer has them. A
/// drink against its glass was there for the processor in streaks and for
/// the card in some glasses and not in others.
#[test]
fn clear_parts_that_touch_are_the_processors_picture() {
    use tequila_core::math::{vec3, Vec3};
    let mut camera = tequila_render_core::camera::Camera::look_at(vec3(0.0, 0.23, 0.42), vec3(0.0, 0.035, 0.0), Vec3::Y);
    camera.set_vertical_fov(0.42, 320.0 / 224.0);
    same_shot(Shot { name: "touching_parts".into(), document: tequila_scene::demo::touching_parts(0.0), camera, width: 320, height: 224, samples: 256, seed: 7, cache: Default::default() });
}

/// Glows a program drives: a checker's colour, a picture's luminance,
/// found by bounces alone and weighed whole.
#[test]
fn glows_a_program_drives_are_the_processors_picture() {
    same_picture("glowing_pattern");
}

/// Glowing parts as lights: the tree of glowing triangles chosen down from
/// each point, a point on the triangle, MIS against the bounces that hit.
#[test]
fn a_glowing_screen_is_the_processors_picture() {
    same_picture("glowing_screen");
}

/// A glow under a block of glass: seen through it, sampled through it, met
/// past it by the bounces that see the glass.
#[test]
fn a_glow_under_glass_is_the_processors_picture() {
    same_picture("glow_under_glass");
}

/// Cutouts: a grille whose holes a program draws, crossed by the camera and
/// the bounces, its coverage averaged, its shadow cast through by the sky
/// on the product and the floor; a sheet whose opacity is a number.
#[test]
fn a_cut_out_grille_is_the_processors_picture() {
    same_picture("cutout_grille");
}

/// Cutouts by sums on the position, as the library's: worked out by the
/// walks that cross them.
#[test]
fn perforated_sheets_are_the_processors_picture() {
    same_picture("perforated_sheets");
}

/// A cutout a walk works out itself and one it has to ask about, along the
/// same rays.
#[test]
fn both_kinds_of_cutout_are_the_processors_picture() {
    same_picture("mixed_cutouts");
}

/// Holes in glass and in wax: into the glass and out of it by them, and a
/// walk under the wax that none of them lets out.
#[test]
fn half_there_glass_and_wax_are_the_processors_picture() {
    same_picture("half_there");
}

/// Glass with a cutout's holes: crossed, refracted, cast through.
#[test]
fn cut_glass_is_the_processors_picture() {
    same_picture("cut_glass");
}

/// A glowing volume: glass whose inside gives off light along every stretch
/// a path travels in it.
#[test]
fn a_glowing_volume_is_the_processors_picture() {
    same_picture("glowing_volume");
}

/// Rounded edges: sharp parts rounded by their materials at the surface a
/// path meets first, the probes refusing other parts and the far side of a
/// thin one, a program's bump over the rounded normal.
#[test]
fn the_bevelled_product_is_the_processors_picture() {
    same_picture("bevelled_product");
}

/// Relief as steep as a fleece's on balls of a few flat sides: lit from the
/// side their curve faces.
#[test]
fn deep_relief_is_the_processors_picture() {
    same_picture("deep_relief");
}

/// A dark backdrop that lights nothing: seen through clear glass and frosted
/// alike, through six faces of it unblurred, with the lamps before it where
/// the view is bent, and not in chrome.
#[test]
fn glass_before_a_backdrop_is_the_processors_picture() {
    same_picture("glass_before_a_backdrop");
}

/// A straw and a ball of ice in a liquid in a glass: what stands in a liquid
/// is there, and three media are along one path.
#[test]
fn a_straw_in_a_drink_is_the_processors_picture() {
    same_picture("straw_in_a_drink");
}

/// A background colour: seen past the parts and through glass, behind the
/// floor and in its reflection through the glass; not in chrome.
#[test]
fn a_background_colour_is_the_processors_picture() {
    same_picture("background_colour");
}

/// A backplate: read at each sample's film point past the parts and through
/// glass, behind the floor and in its reflection through the glass.
#[test]
fn a_backplate_is_the_processors_picture() {
    same_picture("backplate");
}

/// Depth of field: a thin lens wide open, focused on the product's front,
/// the floor's far edge and the horizon blurred.
#[test]
fn a_shallow_focus_is_the_processors_picture() {
    same_picture("shallow_focus");
}

/// A bladed opening: the lamps and highlights out of focus spread into its
/// shape.
#[test]
fn bladed_bokeh_is_the_processors_picture() {
    same_picture("bladed_bokeh");
}

/// The orthographic camera: parallel rays from the film plane.
#[test]
fn an_orthographic_camera_is_the_processors_picture() {
    same_picture("orthographic");
}

/// The 360-degree camera: every way round.
#[test]
fn a_360_degree_camera_is_the_processors_picture() {
    same_picture("all_round");
}

/// The shifted lens: the frame moved without turning the camera.
#[test]
fn a_shifted_lens_is_the_processors_picture() {
    same_picture("shifted_lens");
}

/// A soft pixel filter: Blackman-Harris 1.5 px, from its table.
#[test]
fn a_soft_pixel_filter_is_the_processors_picture() {
    same_picture("soft_filter");
}

/// A box two pixels wide.
#[test]
fn a_wide_box_filter_is_the_processors_picture() {
    same_picture("wide_box");
}

/// A dome of a size: the sky from where each path is.
#[test]
fn a_dome_of_a_size_is_the_processors_picture() {
    same_picture("finite_dome");
}

/// Parts hidden from some rays, and one held out: passed by those rays and
/// by the camera's coverage, a hole where the camera sees the held-out one.
#[test]
fn hidden_parts_are_the_processors_picture() {
    same_picture("hidden_parts");
}

/// Shadow links: a lamp's shadow cast by the parts its links name, or all
/// but those; a panel met past a part its shadow rays pass.
#[test]
fn shadow_links_are_the_processors_picture() {
    same_picture("shadow_links");
}

/// Parts that cast no shadow, and a lamp that casts none: the light past
/// them met where a bounce stops at them; a floor's nearness past them.
#[test]
fn parts_that_cast_no_shadow_are_the_processors_picture() {
    same_picture("shadowless_parts");
}

/// The floor's shadows from lamps of every kind.
#[test]
fn the_floors_shadows_from_lamps_are_the_processors_picture() {
    same_picture("floor_lamps");
}

/// IES lamps: three profiles on a point, a spot and a panel.
#[test]
fn ies_lamps_are_the_processors_picture() {
    same_picture("ies_lamps");
}

/// Direct lighting off: lights found by bounces alone, weighed whole.
#[test]
fn direct_lighting_off_is_the_processors_picture() {
    same_picture("direct_off");
}

/// Metallic paints: flakes under a coat, mirror flakes with none, flakes
/// over a half metal under a fuzz.
#[test]
fn metallic_paint_is_the_processors_picture() {
    same_picture("metallic_paint");
}

/// Thin films over a rough and a smooth dielectric, a rough and a smooth
/// metal, a half metal under a coat.
#[test]
fn thin_films_are_the_processors_picture() {
    same_picture("thin_film");
}

/// Dispersive glass in an RGB render: a wavelength drawn at the first such
/// glass a path meets, the index at it from there on.
#[test]
fn dispersion_in_rgb_is_the_processors_picture() {
    same_picture("dispersion_rgb");
}

/// Dispersive glass rendered by wavelength, as Auto renders it: four
/// wavelengths a path, the hero alone through the glass.
#[test]
fn dispersion_by_wavelength_is_the_processors_picture() {
    same_picture("dispersion_spectral");
}

/// A floor, the sky, the split at plain glass, all by wavelength.
#[test]
fn a_spectral_floor_is_the_processors_picture() {
    same_picture("spectral_floor");
}

/// A render by wavelength of a scene that disperses nothing: the spectral
/// tables put on the card at the first frame that asks for them.
#[test]
fn spectral_lamps_are_the_processors_picture() {
    same_picture("spectral_lamps");
}

/// Spectral On with the options: the light past parts that cast no shadow,
/// the floor's nearness past them, an IES downlight over the floor, a part
/// the camera does not see and one held out, all read at the wavelengths.
#[test]
fn the_options_by_wavelength_are_the_processors_picture() {
    same_picture("spectral_options");
}

/// The library's presets of glass that disperses light, every one of them,
/// on the Headphones' parts, rendered by wavelength as Auto renders them: as
/// many walls as they fill.
#[test]
fn a_wall_of_dispersive_presets_is_the_processors_picture() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tequila-format/tests/data/first_headphones.tequila");
    let document = tequila_format::load(&path).expect("the Headphones sample loads").document;
    let (entries, _) = tequila_format::library::read_directory(&tequila_format::library::standard_directory());
    let mut pictures = tequila_render_gpu::textures::CardPictures::default();
    pictures.finish();
    let dispersive: Vec<_> = entries
        .into_iter()
        .filter(|entry| {
            let Ok(program) = entry.graph.compile() else { return false };
            let m = &program.constants;
            m.transmission_weight > 0.0
                && m.transmission_dispersion_abbe > 0.0
                && tequila_render_gpu::program::lower_with(&program, tequila_render_gpu::textures::Pictures::On(&pictures)).is_ok()
                && tequila_render_gpu::material::GpuMaterial::supports(m)
                && m.fuzz_density <= 0.0
        })
        .collect();
    let keys: Vec<_> = document.materials.keys().collect();
    assert!(!dispersive.is_empty(), "no dispersive presets");
    for wall in 0..dispersive.len().div_ceil(keys.len()) {
        let mut document = document.clone();
        let mut names = Vec::new();
        for (j, key) in keys.iter().enumerate() {
            let entry = &dispersive[(wall * keys.len() + j) % dispersive.len()];
            names.push(entry.name.clone());
            document.materials.insert_with_key(*key, entry.definition());
        }
        eprintln!("dispersive wall {wall} (of {} presets): {}", dispersive.len(), names.join(", "));
        let camera = document.cameras.active().camera;
        let name = if wall == 0 { "dispersive_wall".into() } else { format!("dispersive_wall_{wall}") };
        same_shot(Shot { name, document, camera, width: 320, height: 180, samples: 256, seed: 7, cache: MeshCache::new() });
    }
}

/// The library's presets with metallic flakes (`flakes.rs`) on the
/// Headphones' parts, every one of them, as the presets have them - their
/// programs' bumps and rounded edges kept: the flake field in each part's
/// object space, at flakes far smaller than a pixel here, and the flake's
/// lobe under the coat.
#[test]
fn a_wall_of_flake_presets_is_the_processors_picture() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tequila-format/tests/data/first_headphones.tequila");
    let mut document = tequila_format::load(&path).expect("the Headphones sample loads").document;
    let (entries, _) = tequila_format::library::read_directory(&tequila_format::library::standard_directory());
    let mut pictures = tequila_render_gpu::textures::CardPictures::default();
    pictures.finish();
    let flaked: Vec<_> = entries
        .into_iter()
        .filter(|entry| {
            let Ok(program) = entry.graph.compile() else { return false };
            let m = &program.constants;
            m.flake_weight > 1e-4
                && tequila_render_gpu::program::lower_with(&program, tequila_render_gpu::textures::Pictures::On(&pictures)).is_ok()
                && tequila_render_gpu::material::GpuMaterial::supports(m)
                && m.fuzz_density <= 0.0
        })
        .collect();
    let keys: Vec<_> = document.materials.keys().collect();
    assert!(flaked.len() <= keys.len(), "{} flake presets, more than the {} parts one wall wears", flaked.len(), keys.len());
    let mut names = Vec::new();
    for (j, key) in keys.iter().enumerate() {
        let entry = &flaked[j % flaked.len()];
        names.push(entry.name.clone());
        document.materials.insert_with_key(*key, entry.definition());
    }
    eprintln!("flake wall ({} presets): {}", flaked.len(), names.join(", "));
    let camera = document.cameras.active().camera;
    same_shot(Shot { name: "flake_wall".into(), document, camera, width: 320, height: 180, samples: 256, seed: 7, cache: MeshCache::new() });
}

/// Glass whose transmission a program drives: a frosted film in front of
/// the product, a checker drawing how much light it lets through.
#[test]
fn a_film_a_program_drives_is_the_processors_picture() {
    same_picture("driven_film");
}

/// The library's presets whose programs drive their transmission, on the
/// Headphones' parts in turn, the other parts as the sample has them. Each
/// is a film with a share of subsurface scattering, which the card did not
/// do when this wall was built: it is taken off, as the first walls took off
/// rounded edges before the card had them (the subsurface walls wear them
/// whole). So is each one's bump, a grid
/// of filaments far finer than a pixel here, which puts 0.13% of the
/// pixels more than 0.02 apart with or without the transmission a program
/// drives (0 without the bump): the forward differences of a pattern that
/// fine move as far for an ulp of the point on the processor alone.
#[test]
fn a_wall_of_driven_transmission_is_the_processors_picture() {
    use tequila_materials::material_type::Param;
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tequila-format/tests/data/first_headphones.tequila");
    let mut document = tequila_format::load(&path).expect("the Headphones sample loads").document;
    let (entries, _) = tequila_format::library::read_directory(&tequila_format::library::standard_directory());
    let driven: Vec<_> = entries
        .into_iter()
        .filter(|entry| entry.graph.compile().is_ok_and(|p| p.driven.iter().any(|(param, _)| *param == Param::TransmissionWeight)))
        .collect();
    assert!(!driven.is_empty(), "no preset drives its transmission");
    let keys: Vec<_> = document.materials.keys().collect();
    let mut names = Vec::new();
    // Every other part, so each preset is seen beside the sample's own.
    for (j, key) in keys.iter().enumerate().filter(|(j, _)| j % 2 == 0) {
        let entry = &driven[(j / 2) % driven.len()];
        names.push(entry.name.clone());
        let mut definition = entry.definition();
        definition.graph.material_mut().subsurface_weight = 0.0;
        let output = definition.graph.output();
        definition.graph.disconnect(output, tequila_materials::graph::Socket::Param(Param::Bump));
        document.materials.insert_with_key(*key, definition);
    }
    eprintln!("driven transmission wall ({} presets): {}", driven.len(), names.join(", "));
    let camera = document.cameras.active().camera;
    same_shot(Shot { name: "driven_transmission_wall".into(), document, camera, width: 320, height: 180, samples: 256, seed: 7, cache: MeshCache::new() });
}

/// A volume that scatters: a cloudy liquid in a glass, walked through,
/// refracting where it meets the glass.
#[test]
fn milk_in_glass_is_the_processors_picture() {
    same_picture("milk_in_glass");
}

/// Volumes whose surfaces bend nothing: a haze and a wax, walked through,
/// the lights sampled directly at each collision.
#[test]
fn scattering_volumes_are_the_processors_picture() {
    same_picture("scattering_volumes");
}

/// The library's presets whose volumes scatter (milk, orange juice,
/// coffee, translucent prints), on every other part of the Headphones, the
/// other parts as the sample has them.
#[test]
fn a_wall_of_scattering_volumes_is_the_processors_picture() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tequila-format/tests/data/first_headphones.tequila");
    let mut document = tequila_format::load(&path).expect("the Headphones sample loads").document;
    let (entries, _) = tequila_format::library::read_directory(&tequila_format::library::standard_directory());
    let scattering: Vec<_> = entries
        .into_iter()
        .filter(|entry| entry.graph.compile().is_ok_and(|p| p.constants.transmission_weight > 0.0 && p.constants.volume_scattering().is_some()))
        .collect();
    assert!(!scattering.is_empty(), "no preset's volume scatters");
    let keys: Vec<_> = document.materials.keys().collect();
    let mut names = Vec::new();
    for (j, key) in keys.iter().enumerate().filter(|(j, _)| j % 2 == 0) {
        let entry = &scattering[(j / 2) % scattering.len()];
        names.push(entry.name.clone());
        document.materials.insert_with_key(*key, entry.definition());
    }
    eprintln!("scattering wall ({} presets): {}", scattering.len(), names.join(", "));
    let camera = document.cameras.active().camera;
    same_shot(Shot { name: "scattering_wall".into(), document, camera, width: 320, height: 180, samples: 256, seed: 7, cache: MeshCache::new() });
}

/// The same by wavelength, with a cloudy liquid, a waxy ball and a gem that
/// disperses light: each of a path's four wavelengths walks its own medium.
#[test]
fn media_by_wavelength_are_the_processors_picture() {
    same_picture("spectral_media");
}

/// Subsurface scattering: a translucent body walked under, guided back out.
#[test]
fn the_subsurface_product_is_the_processors_picture() {
    same_picture("subsurface_product");
}

/// Subsurface scattering lit from behind: a slab's walks guided across, a
/// thin sheet's light through it.
#[test]
fn backlit_translucency_is_the_processors_picture() {
    same_picture("backlit_translucency");
}

/// A clear shell split by material into two open parts that close each
/// other (the processor's #169): one solid, its volume left where a path
/// leaves through either part.
#[test]
fn a_shell_split_by_material_is_the_processors_picture() {
    same_picture("split_shell");
}

/// The floor showing the light the product sends onto it (the processor's
/// #171): off a red block and from a glowing bar.
#[test]
fn the_light_the_product_sends_onto_the_floor_is_the_processors_picture() {
    same_picture("product_light");
}

/// Cutaways: a box, a cylinder, a sphere, a plane and a ball of the Cutaway
/// material cutting a block and the glass ball, every walk past what they
/// cut, their caps met.
#[test]
fn cutaways_are_the_processors_picture() {
    same_picture("cutaways");
}

/// The presets of the standard library with subsurface scattering that the
/// card renders whole (their programs lowered with their pictures none
/// loaded, as no preset of these has one; their surfaces on the card's
/// stack; no fibres, no flakes, no dispersion; their colour their own, not
/// a program's), the Headphones' parts and
/// camera as the other walls have them: wall `variant` of
/// [`SUBSURFACE_WALLS`], which between them wear every one.
fn subsurface_wall(variant: usize) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tequila-format/tests/data/first_headphones.tequila");
    let mut document = tequila_format::load(&path).expect("the Headphones sample loads").document;
    let (entries, _) = tequila_format::library::read_directory(&tequila_format::library::standard_directory());
    let mut pictures = tequila_render_gpu::textures::CardPictures::default();
    pictures.finish();
    let runnable: Vec<_> = entries
        .into_iter()
        .filter(|entry| {
            let Ok(program) = entry.graph.compile() else { return false };
            let m = &program.constants;
            m.subsurface_weight > 0.0
                && tequila_render_gpu::program::lower_with(&program, tequila_render_gpu::textures::Pictures::On(&pictures)).is_ok()
                && tequila_render_gpu::material::GpuMaterial::supports(m)
                && m.fuzz_density <= 0.0
                && m.flake_weight <= 1e-4
                // Its colour its constants' (a program that drives it is
                // `a_driven_subsurface_wall`'s).
                && !program.driven.iter().any(|(param, _)| *param == tequila_materials::material_type::Param::SubsurfaceColor)
        })
        .collect();
    assert!(!runnable.is_empty(), "no preset scatters under its surface");
    let keys: Vec<_> = document.materials.keys().collect();
    assert!(SUBSURFACE_WALLS * keys.len() >= runnable.len(), "{} presets, more than {SUBSURFACE_WALLS} walls of {} wear", runnable.len(), keys.len());
    let mut names = Vec::new();
    for (j, key) in keys.iter().enumerate() {
        let entry = &runnable[(SUBSURFACE_WALLS * j + variant) % runnable.len()];
        names.push(entry.name.clone());
        document.materials.insert_with_key(*key, entry.definition());
    }
    eprintln!("subsurface wall {variant} (of {} presets): {}", runnable.len(), names.join(", "));
    let camera = document.cameras.active().camera;
    same_shot(Shot { name: format!("subsurface_wall_{variant}"), document, camera, width: 320, height: 180, samples: 256, seed: 7, cache: MeshCache::new() });
}

/// The Headphones in the library's presets whose graph drives the
/// subsurface colour (marble, jade, tortoiseshell...), each part in one of
/// them in turn: the walk under each point takes its albedo from the colour
/// there (`openpbr::walk_albedo`).
#[test]
fn a_driven_subsurface_wall_is_the_processors_picture() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tequila-format/tests/data/first_headphones.tequila");
    let mut document = tequila_format::load(&path).expect("the Headphones sample loads").document;
    let (entries, _) = tequila_format::library::read_directory(&tequila_format::library::standard_directory());
    let mut pictures = tequila_render_gpu::textures::CardPictures::default();
    pictures.finish();
    let driven: Vec<_> = entries
        .into_iter()
        .filter(|entry| {
            let Ok(program) = entry.graph.compile() else { return false };
            let m = &program.constants;
            program.driven.iter().any(|(param, _)| *param == tequila_materials::material_type::Param::SubsurfaceColor)
                && tequila_render_gpu::program::lower_with(&program, tequila_render_gpu::textures::Pictures::On(&pictures)).is_ok()
                && tequila_render_gpu::material::GpuMaterial::supports(m)
                && m.fuzz_density <= 0.0
                && m.flake_weight <= 1e-4
        })
        .collect();
    assert!(driven.len() >= 12, "the card runs {} presets that drive the subsurface colour", driven.len());
    let keys: Vec<_> = document.materials.keys().collect();
    let mut names = Vec::new();
    for (j, key) in keys.iter().enumerate() {
        let entry = &driven[j % driven.len()];
        names.push(entry.name.clone());
        document.materials.insert_with_key(*key, entry.definition());
    }
    eprintln!("driven subsurface wall: {}", names.join(", "));
    let camera = document.cameras.active().camera;
    // 512 samples, for the scatter of rounding (`preset_wall`): at 256 the
    // cards are 51 to 58 pixels more than 0.02 apart and the processor 26 to
    // 46 from itself, at 512 33 and 16 to 23, at 1,024 17 and 6 to 14.
    same_shot(Shot { name: "driven_subsurface_wall".to_string(), document, camera, width: 320, height: 180, samples: 512, seed: 7, cache: MeshCache::new() });
}

/// How many walls the presets with subsurface scattering are spread over.
const SUBSURFACE_WALLS: usize = 3;

#[test]
fn a_subsurface_wall_is_the_processors_picture() {
    subsurface_wall(0);
}

#[test]
fn another_subsurface_wall_is_the_processors_picture() {
    subsurface_wall(1);
}

#[test]
fn a_third_subsurface_wall_is_the_processors_picture() {
    subsurface_wall(2);
}

/// The scenes whose paths are chaotic: a ray an ulp apart at the start ends
/// up somewhere else, so even the processor against itself, with its camera
/// moved one unit in the last place, is more than 0.1% of pixels apart.
/// Measured on 2026-11-27 (docs/07 R3, "the processor's own floor"):
/// - `dispersive_wall`: paths bounce ten times and more inside small curved
///   gems; the processor is 65 pixels (0.113%) from itself, the card 59.
///   Since the library's clear glass disperses too (2027-01-01) there are two
///   such walls: 78 and 73 on the first, 207 and 245 on `dispersive_wall_1`.
/// - `subsurface_wall_2`: bumped faces lying square to z, where Duff's
///   frame turns over as the normal's z changes sign; the processor is 63
///   pixels (0.109%) from itself, the card 79.
///
/// For these the pixel bar is the processor's own: the test renders the
/// processor a second time with its camera moved one unit in the last place,
/// counts the pixels more than 0.02 apart between its two pictures, and lets
/// the card be at most twice that. Twice, because the card's points differ
/// from Embree's in more than one place at once (the camera ray's direction
/// an ulp, a ray query's distance two). The mean and the alpha bars are
/// unchanged. The bar still catches a real fault: before the deep-path fix
/// the card was 621 pixels from the processor on `dispersive_wall` (about
/// ten times the floor).
///
/// The denoiser's guides are held the same way there, since 2026-12-28:
/// they are taken at the first surface past the clear glass, which in a gem
/// is as many bounces in as the light is. (Until then regularization ended
/// the clear glass at the third surface, and the guides were the gem's own
/// face. Taken deep they are as good or better: a wall of gems at 32
/// samples, denoised, is 1.06% from a long render for 1.09%.)
const CHAOTIC: &[&str] = &["dispersive_wall", "dispersive_wall_1", "subsurface_wall_2"];

/// The pixels of `a` and `b` more than 0.02 apart in any channel.
fn pixels_apart(a: &Framebuffer, b: &Framebuffer) -> usize {
    a.pixels()
        .iter()
        .zip(b.pixels())
        .filter(|(a, b)| {
            let (a, b) = (a.mean(), b.mean());
            (a.r - b.r).abs().max((a.g - b.g).abs()).max((a.b - b.b).abs()) > 0.02
        })
        .count()
}

/// A picture to render on both: a scene, the camera it is seen from, and
/// how it is rendered.
struct Shot {
    name: String,
    document: tequila_scene::SceneDocument,
    camera: tequila_render_core::camera::Camera,
    width: usize,
    height: usize,
    samples: u32,
    seed: u32,
    /// What the snapshot reads its pictures from.
    cache: MeshCache,
}

fn same_picture(name: &str) {
    let scene = parity::scene(name).expect("the parity set has it");
    let document = scene.document();
    let camera = scene.camera(&document);
    same_shot(Shot { name: scene.name.to_string(), document, camera, width: scene.width, height: scene.height, samples: scene.samples, seed: scene.seed, cache: scene.cache() });
}

fn same_shot(mut scene: Shot) {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let name = scene.name.as_str();
    let document = &scene.document;
    let mut environments = tequila_scene::environment::EnvironmentCache::new();
    let environment = environments.environment(&document.environment);
    let (mut snapshot, _) = snapshot(&document, environment, &mut scene.cache);
    // What the camera sees past the parts, as the command line sets it.
    snapshot.background = parity::background(document);
    let camera = scene.camera;
    // As the application renders it: the render's pixel filter too.
    let mut config = parity::config(document);
    // TEQUILA_PARITY_BOUNCES="bounces,through glass": both renderers' limits
    // set so, to find the depth at which paths first part (a test hook; the
    // set's own limits are the bar's).
    if let Ok(limits) = std::env::var("TEQUILA_PARITY_BOUNCES") {
        let limits: Vec<u32> = limits.split(',').map(|v| v.trim().parse().expect("TEQUILA_PARITY_BOUNCES is two numbers")).collect();
        config.max_bounces = limits[0];
        config.max_transmission_bounces = limits[1];
        eprintln!("{name}: {} bounces, {} through glass (TEQUILA_PARITY_BOUNCES)", limits[0], limits[1]);
    }

    // Nothing in the set is a case the card renders otherwise.
    let mut limits = tequila_render_gpu::transport::floor_limits(&snapshot, &config);
    limits.extend(tequila_render_gpu::lights::lamp_limits(&snapshot, &config));
    limits.extend(tequila_render_gpu::transport::glass_limits(&snapshot, &config));
    limits.extend(tequila_render_gpu::textures::texture_limits(&snapshot, &config));
    limits.extend(tequila_render_gpu::transport::part_limits(&snapshot, &config));
    limits.extend(tequila_render_gpu::transport::camera_limits(&camera, &config));
    assert!(limits.is_empty(), "{name}: the card renders these otherwise: {limits:?}");
    // And every material's program is one the card runs.
    let refused: Vec<String> = tequila_render_gpu::transport::lower_programs(&snapshot)
        .iter()
        .enumerate()
        .filter_map(|(i, l)| l.as_ref().err().map(|why| format!("material {i}: {why}")))
        .collect();
    assert!(refused.is_empty(), "{name}: the card refuses {refused:?}");

    let started = std::time::Instant::now();
    let mut renderer = renderer(gpu, &snapshot);
    // The processor adds the card's samples up, as it adds up its own: the
    // comparison is of the paths alone.
    renderer.accumulate_on_card = false;
    let mut card = Framebuffer::new(scene.width, scene.height);
    let settings = FrameSettings {
        camera,
        config: config.clone(),
        scene_seed: scene.seed,
        reject_fireflies: true,
        clamp_direct: None,
        clamp_indirect: None,
    };
    renderer.render_pass(&mut card, &settings, scene.samples);
    let card_time = started.elapsed();
    let apart = same_as_the_whole_kernel(name, &mut renderer, &card, &settings, scene.samples);
    let split_apart = same_split(name, &mut renderer, &card, &settings, scene.samples);

    let started = std::time::Instant::now();
    let intersector = EmbreeIntersector::build(&Device::shared().expect("an Embree device"), snapshot).expect("builds");
    let context = RenderContext { camera, config, scene_seed: scene.seed, ..RenderContext::default() };
    let mut schedule = ProgressiveSchedule::default();
    schedule.update(60_000);
    let mut processor = Framebuffer::new(scene.width, scene.height);
    render_pass(&intersector, &mut processor, &context, &schedule, scene.samples);
    let processor_time = started.elapsed();

    let mut sum = 0.0f64;
    let mut far = 0usize;
    let mut worst = (0.0f32, 0usize);
    let (mut card_mean, mut processor_mean) = (0.0f64, 0.0f64);
    // The alpha too: a shadow catcher's coverage is the floor's shadow and
    // reflection, which the card has to find as the processor does.
    let mut alpha_sum = 0.0f64;
    let mut alpha_worst = 0.0f32;
    for (a, b) in card.pixels().iter().zip(processor.pixels()) {
        let d = (a.alpha() - b.alpha()).abs();
        alpha_sum += d as f64;
        alpha_worst = alpha_worst.max(d);
    }
    let guides = guides_apart(&card, &processor);
    for (i, (a, b)) in card.pixels().iter().zip(processor.pixels()).enumerate() {
        let (a, b) = (a.mean(), b.mean());
        let d = [(a.r - b.r).abs(), (a.g - b.g).abs(), (a.b - b.b).abs()];
        sum += (d[0] + d[1] + d[2]) as f64;
        card_mean += (a.r + a.g + a.b) as f64;
        processor_mean += (b.r + b.g + b.b) as f64;
        let largest = d[0].max(d[1]).max(d[2]);
        if largest > 0.02 {
            far += 1;
        }
        if largest > worst.0 {
            worst = (largest, i);
        }
    }
    // TEQUILA_PARITY_DUMP=folder: both pictures as raw little-endian f32
    // RGB, width x height, to look at, and their alphas.
    if let Ok(folder) = std::env::var("TEQUILA_PARITY_DUMP") {
        for (name, buffer) in [("card", &card), ("processor", &processor)] {
            let bytes: Vec<u8> = buffer
                .pixels()
                .iter()
                .flat_map(|p| {
                    let c = p.mean();
                    [c.r, c.g, c.b]
                })
                .flat_map(f32::to_le_bytes)
                .collect();
            std::fs::write(std::path::Path::new(&folder).join(format!("{}-{name}.f32", scene.name)), bytes).expect("writes");
            // And the alpha, one float a pixel: a shadow catcher's shadow
            // and reflection.
            let alpha: Vec<u8> = buffer.pixels().iter().flat_map(|p| p.alpha().to_le_bytes()).collect();
            std::fs::write(std::path::Path::new(&folder).join(format!("{}-{name}-alpha.f32", scene.name)), alpha).expect("writes");
        }
    }
    // TEQUILA_PARITY_PNG=folder: both pictures to look at, exposed alike
    // (the brightest hundredth of the processor's at white), and their
    // difference ten times over.
    if let Ok(folder) = std::env::var("TEQUILA_PARITY_PNG") {
        let mut levels: Vec<f32> = processor.pixels().iter().map(|p| p.mean().max_component()).collect();
        levels.sort_by(f32::total_cmp);
        let white = levels[levels.len() * 99 / 100].max(1e-6);
        let byte = |v: f32| ((v / white).clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0 + 0.5) as u8;
        let save = |file: &str, rgb: &dyn Fn(usize) -> [u8; 3]| {
            let rgba: Vec<u8> = (0..card.pixels().len()).flat_map(|i| {
                let [r, g, b] = rgb(i);
                [r, g, b, 255]
            }).collect();
            let frame = tequila_texture::video::Frame { width: scene.width, height: scene.height, rgba, seconds: 0.0 };
            tequila_texture::video::save_png(&frame, &std::path::Path::new(&folder).join(file)).expect("writes");
        };
        for (which, buffer) in [("card", &card), ("processor", &processor)] {
            save(&format!("{}-{which}.png", scene.name), &|i| {
                let c = buffer.pixels()[i].mean();
                [byte(c.r), byte(c.g), byte(c.b)]
            });
        }
        save(&format!("{}-difference.png", scene.name), &|i| {
            let (a, b) = (card.pixels()[i].mean(), processor.pixels()[i].mean());
            let d = |x: f32, y: f32| byte((x - y).abs() * 10.0);
            [d(a.r, b.r), d(a.g, b.g), d(a.b, b.b)]
        });
    }
    let pixels = card.pixels().len();
    let mean = sum / (pixels * 3) as f64;
    let share = far as f64 / pixels as f64;
    let alpha_mean = alpha_sum / pixels as f64;
    eprintln!(
        "{} {}x{} at {} samples: card {:.2} s, processor {:.2} s; mean {:.5} against {:.5}; \
         mean |difference| {mean:.6}; {far} pixels ({:.3}%) more than 0.02 apart; worst {:.4} at pixel {}; \
         alpha mean |difference| {alpha_mean:.6}, worst {alpha_worst:.4}; {guides}",
        scene.name,
        scene.width,
        scene.height,
        scene.samples,
        card_time.as_secs_f64(),
        processor_time.as_secs_f64(),
        card_mean / (pixels * 3) as f64,
        processor_mean / (pixels * 3) as f64,
        100.0 * share,
        worst.0,
        worst.1
    );
    if std::env::var("TEQUILA_PARITY_REPORT_ONLY").is_ok() {
        return;
    }
    assert!(mean < 0.002, "{name}: the mean absolute difference is {mean:.6}, not under 0.002");
    let mut guides_floor = None;
    if CHAOTIC.contains(&name) && (share > 0.001 || !guides.within(None)) {
        // The processor's own floor ([`CHAOTIC`]): the processor again, its
        // camera moved one unit in the last place.
        let mut moved = context.camera;
        let x = &mut moved.camera_to_world.m[0][3];
        *x = f32::from_bits(x.to_bits() + 1);
        let moved_context = RenderContext { camera: moved, ..context.clone() };
        let mut itself = Framebuffer::new(scene.width, scene.height);
        render_pass(&intersector, &mut itself, &moved_context, &schedule, scene.samples);
        let floor = pixels_apart(&processor, &itself);
        let own = guides_apart(&itself, &processor);
        eprintln!("{name}: the processor against itself, its camera moved one unit in the last place: {floor} pixels more than 0.02 apart; the card {far}, allowed {}; {own}", 2 * floor);
        guides_floor = Some(own);
        assert!(far <= pixels / 1000 || far <= 2 * floor, "{name}: {far} pixels ({:.3}%) are more than 0.02 apart, more than twice the processor's own floor of {floor}", 100.0 * share);
    } else {
        assert!(share <= 0.001, "{name}: {far} pixels ({:.3}%) are more than 0.02 apart, more than 0.1%", 100.0 * share);
    }
    // A sample's coverage is all or nothing where a shadow catcher's shadow
    // ray is (one direction, blocked or not), so the same paths give the
    // same alpha but where a ray query and Embree round an edge apart:
    // drawing the shadow from another bounce's dimensions, statistically
    // the same shadow, is 0.0015 here and passes the colour's bar.
    assert!(alpha_mean < 1e-4, "{name}: the alpha's mean absolute difference is {alpha_mean:.6}, not under 0.0001");
    assert!(guides.within(guides_floor.as_ref()), "{name}: the denoiser's guides are apart: {guides}");
    assert_eq!(apart, 0, "{name}: the scene's variant of the kernel is not the whole kernel's picture at {apart} pixels");
    assert_eq!(split_apart, 0, "{name}: the scene's variant split into its pipelines is not its picture at {split_apart} pixels");
}

/// How far apart two renders' denoiser guides are, as the denoiser is given
/// them (`Framebuffer::to_denoiser_buffers`): each pixel's albedo, its mean
/// clamped to the unit, and its normal, its sum's direction, by their
/// largest channel; and the part each pixel's first sample met, for the
/// selection's outline.
struct GuidesApart {
    albedo_mean: f64,
    albedo_far: usize,
    normal_mean: f64,
    normal_far: usize,
    parts: usize,
    pixels: usize,
}

fn guides_apart(card: &Framebuffer, processor: &Framebuffer) -> GuidesApart {
    let mut apart = GuidesApart { albedo_mean: 0.0, albedo_far: 0, normal_mean: 0.0, normal_far: 0, parts: 0, pixels: card.pixels().len() };
    for (a, b) in card.pixels().iter().zip(processor.pixels()) {
        let (x, y) = (a.mean_albedo().clamp(0.0, 1.0), b.mean_albedo().clamp(0.0, 1.0));
        let d = (x.r - y.r).abs().max((x.g - y.g).abs()).max((x.b - y.b).abs());
        apart.albedo_mean += d as f64;
        apart.albedo_far += usize::from(d > 0.02);
        let (x, y) = (a.mean_normal(), b.mean_normal());
        let d = (x.x - y.x).abs().max((x.y - y.y).abs()).max((x.z - y.z).abs());
        apart.normal_mean += d as f64;
        apart.normal_far += usize::from(d > 0.02);
        apart.parts += usize::from(a.first_instance != b.first_instance);
    }
    apart.albedo_mean /= apart.pixels.max(1) as f64;
    apart.normal_mean /= apart.pixels.max(1) as f64;
    apart
}

impl GuidesApart {
    /// The picture's own bar (mean under 0.002, at most 0.1% of pixels
    /// more than 0.02 apart) for each guide, and at most 0.1% of pixels
    /// meeting another part first. In a scene of [`CHAOTIC`], pixels up to
    /// twice the processor's own `floor`, as the picture's are.
    fn within(&self, floor: Option<&GuidesApart>) -> bool {
        let most = self.pixels / 1000;
        let far = |own: fn(&GuidesApart) -> usize| floor.map_or(most, |f| most.max(2 * own(f)));
        self.albedo_mean < 0.002
            && self.albedo_far <= far(|g| g.albedo_far)
            && self.normal_mean < 0.002
            && self.normal_far <= far(|g| g.normal_far)
            && self.parts <= most
    }
}

impl std::fmt::Display for GuidesApart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "guides: albedo mean |difference| {:.6}, {} pixels more than 0.02 apart; normal {:.6}, {}; first part met another at {}",
            self.albedo_mean, self.albedo_far, self.normal_mean, self.normal_far, self.parts
        )
    }
}

/// The card adding its samples up, firefly rejection and all, gives the
/// picture the processor's `Framebuffer` gives adding the same samples up:
/// the two differ only in the squared luminance the rejection judges by,
/// an f64 on the processor and two f32s on the card.
#[test]
fn adding_up_on_the_card_is_adding_up_on_the_processor() {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let scene = parity::scene("grey_product").expect("the parity set has it");
    let document = scene.document();
    let mut environments = tequila_scene::environment::EnvironmentCache::new();
    let environment = environments.environment(&document.environment);
    let (snapshot, _) = snapshot(&document, environment, &mut MeshCache::new());
    let settings = FrameSettings {
        camera: scene.camera(&document),
        config: document.lighting.config(),
        scene_seed: scene.seed,
        reject_fireflies: true,
        clamp_direct: None,
        clamp_indirect: None,
    };
    let mut renderer = renderer(gpu, &snapshot);
    let mut on_card = Framebuffer::new(scene.width, scene.height);
    // In two passes, so the sums go to the card and come back between them.
    renderer.render_pass(&mut on_card, &settings, scene.samples / 2);
    renderer.render_pass(&mut on_card, &settings, scene.samples - scene.samples / 2);
    renderer.accumulate_on_card = false;
    let mut on_processor = Framebuffer::new(scene.width, scene.height);
    renderer.render_pass(&mut on_processor, &settings, scene.samples);
    let mut sum = 0.0f64;
    let mut worst = 0.0f32;
    for (a, b) in on_card.pixels().iter().zip(on_processor.pixels()) {
        assert_eq!(a.samples, b.samples);
        let (a, b) = (a.mean(), b.mean());
        let d = (a.r - b.r).abs().max((a.g - b.g).abs()).max((a.b - b.b).abs());
        sum += d as f64;
        worst = worst.max(d);
    }
    let mean = sum / on_card.pixels().len() as f64;
    eprintln!("on the card against on the processor: mean |difference| {mean:.2e}, worst {worst:.2e}");
    assert!(mean < 1e-5 && worst < 0.01, "adding up on the card differs: mean {mean:.2e}, worst {worst:.2e}");
    // The guides and the part met are added up and kept as the processor
    // adds and keeps them: the same additions in the same order.
    let guides = on_card
        .pixels()
        .iter()
        .zip(on_processor.pixels())
        .filter(|(a, b)| a.albedo_sum != b.albedo_sum || a.normal_sum != b.normal_sum || a.first_instance != b.first_instance)
        .count();
    let parts = on_card.pixels().iter().filter(|p| p.first_instance != u32::MAX).count();
    eprintln!("the guides: {guides} pixels apart; {parts} of {} met a part", on_card.pixels().len());
    assert_eq!(guides, 0, "the guides added up on the card are not the processor's at {guides} pixels");
    assert!(parts > 0, "no pixel met a part");
}

/// The sums kept on the card from one pass to the next (`docs/07` R4.6,
/// the Rendered view's) are the picture passes that take them there and
/// back give: the same samples added in the same order, whether brought back
/// after each pass or once at the end, and started again from the
/// framebuffer after `forget`.
#[test]
fn keeping_the_sums_on_the_card_is_one_picture() {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let scene = parity::scene("grey_product").expect("the parity set has it");
    let document = scene.document();
    let mut environments = tequila_scene::environment::EnvironmentCache::new();
    let environment = environments.environment(&document.environment);
    let (snapshot, _) = snapshot(&document, environment, &mut MeshCache::new());
    let settings = FrameSettings {
        camera: scene.camera(&document),
        config: document.lighting.config(),
        scene_seed: scene.seed,
        reject_fireflies: true,
        clamp_direct: None,
        clamp_indirect: None,
    };
    let renderer = renderer(gpu, &snapshot);
    let mut each_time = Framebuffer::new(scene.width, scene.height);
    for samples in [1, 3, 4, 8] {
        renderer.render_pass(&mut each_time, &settings, samples);
    }
    let mut kept = tequila_render_gpu::transport::KeptPixels::new();
    let mut once = Framebuffer::new(scene.width, scene.height);
    for (samples, read) in [(1, true), (3, false), (4, false), (8, true)] {
        renderer.render_pass_kept(&mut kept, &mut once, &settings, samples, read, false);
    }
    assert_eq!(kept.samples(), Some(16));
    // Forgotten, the next pass takes the framebuffer's sums again: here
    // cleared, so its picture is a fresh render's.
    let mut again = Framebuffer::new(scene.width, scene.height);
    kept.forget();
    renderer.render_pass_kept(&mut kept, &mut again, &settings, 16, true, false);
    let mut fresh = Framebuffer::new(scene.width, scene.height);
    renderer.render_pass(&mut fresh, &settings, 16);
    let bits = |p: &tequila_render_core::framebuffer::Pixel| {
        [
            p.sum.r.to_bits(), p.sum.g.to_bits(), p.sum.b.to_bits(), p.background_sum.r.to_bits(), p.coverage_sum.to_bits(), p.samples,
            p.albedo_sum.r.to_bits(), p.normal_sum.x.to_bits(), p.first_instance,
        ]
    };
    let apart = |a: &Framebuffer, b: &Framebuffer| a.pixels().iter().zip(b.pixels()).filter(|(x, y)| bits(x) != bits(y) || x.sum_squared_luminance.to_bits() != y.sum_squared_luminance.to_bits()).count();
    let (kept_apart, forgotten_apart) = (apart(&each_time, &once), apart(&fresh, &again));
    eprintln!("kept on the card: {kept_apart} pixels apart from passes there and back; forgotten and started again: {forgotten_apart}");
    assert_eq!(kept_apart, 0);
    assert_eq!(forgotten_apart, 0);
}

/// The card goes on from pixels of several counts - the processor's
/// adaptive sampling stopped the settled ones early, and the Rendered view
/// hands the card its picture - each pixel from its own count, as the
/// processor numbers a pixel's samples (`GpuRenderer::render_pass`): a
/// pixel stopped early gets the very samples it would have had going on
/// without a stop, to the bit (`docs/07` D7), none it holds already and
/// none skipped. Kept on the card or not, one picture, and the count kept
/// the most any pixel holds. Firefly rejection off, so each pixel's samples
/// add up alone, whatever it held.
#[test]
fn the_card_goes_on_from_pixels_of_several_counts() {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let scene = parity::scene("grey_product").expect("the parity set has it");
    let document = scene.document();
    let mut environments = tequila_scene::environment::EnvironmentCache::new();
    let environment = environments.environment(&document.environment);
    let (snapshot, _) = snapshot(&document, environment, &mut MeshCache::new());
    let settings = FrameSettings {
        camera: scene.camera(&document),
        config: document.lighting.config(),
        scene_seed: scene.seed,
        reject_fireflies: false,
        clamp_direct: None,
        clamp_indirect: None,
    };
    let renderer = renderer(gpu, &snapshot);
    let width = scene.width;
    let mut fewer = Framebuffer::new(scene.width, scene.height);
    renderer.render_pass(&mut fewer, &settings, 8);
    let mut more = fewer.clone();
    renderer.render_pass(&mut more, &settings, 8);
    let mut most = more.clone();
    renderer.render_pass(&mut most, &settings, 8);
    // Every other pixel stopped at 8 samples, the first among them; the
    // rest went on to 16.
    let stopped = |i: usize| (i % width + i / width) % 2 == 0;
    let mut uneven = more.clone();
    for (i, (pixel, few)) in uneven.pixels_mut().iter_mut().zip(fewer.pixels()).enumerate() {
        if stopped(i) {
            *pixel = *few;
        }
    }
    let mut went_on = uneven.clone();
    renderer.render_pass(&mut went_on, &settings, 8);
    let mut kept = tequila_render_gpu::transport::KeptPixels::new();
    let mut kept_on = uneven.clone();
    renderer.render_pass_kept(&mut kept, &mut kept_on, &settings, 8, true, false);
    assert_eq!(kept.samples(), Some(24), "the count kept is the most any pixel holds");
    let bits = |p: &tequila_render_core::framebuffer::Pixel| {
        [
            p.sum.r.to_bits(), p.sum.g.to_bits(), p.sum.b.to_bits(), p.background_sum.r.to_bits(), p.coverage_sum.to_bits(), p.samples,
            p.albedo_sum.r.to_bits(), p.normal_sum.x.to_bits(), p.first_instance, p.sum_squared_luminance.to_bits() as u32,
        ]
    };
    let (mut stopped_apart, mut most_apart, mut kept_apart) = (0, 0, 0);
    for (i, ((on, kept), (before, (to_16, to_24)))) in went_on.pixels().iter().zip(kept_on.pixels()).zip(uneven.pixels().iter().zip(more.pixels().iter().zip(most.pixels()))).enumerate() {
        assert_eq!(on.samples, before.samples + 8, "pixel {i} holds {} samples, not its {} and the 8 added", on.samples, before.samples);
        kept_apart += usize::from(bits(on) != bits(kept));
        if stopped(i) {
            stopped_apart += usize::from(bits(on) != bits(to_16));
        } else {
            most_apart += usize::from(bits(on) != bits(to_24));
        }
    }
    eprintln!("from several counts: {stopped_apart} pixels stopped early apart from going on without a stop, {most_apart} holding the most apart, {kept_apart} kept on the card apart from not");
    assert_eq!(stopped_apart, 0, "pixels stopped early did not go on from their own count");
    assert_eq!(most_apart, 0, "pixels holding the most did not get their own next samples");
    assert_eq!(kept_apart, 0, "kept on the card, the picture is another");
}

/// The Headphones sample as the tests of the card's adaptive sampling
/// render it: its snapshot, and its camera and lighting at the parity
/// set's seed, settling pixels at `threshold`, or at its own where none.
fn adaptive_headphones(threshold: Option<f32>) -> (tequila_render_core::scene::SceneSnapshot, FrameSettings) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tequila-format/tests/data/first_headphones.tequila");
    let document = tequila_format::load(&path).expect("the Headphones sample loads").document;
    let mut environments = tequila_scene::environment::EnvironmentCache::new();
    let environment = environments.environment(&document.environment);
    let (mut snap, _) = snapshot(&document, environment, &mut MeshCache::new());
    snap.background = parity::background(&document);
    let mut config = parity::config(&document);
    if let Some(threshold) = threshold {
        config.adaptive_sampling_threshold = threshold;
    }
    assert!(config.adaptive_sampling_threshold > 0.0, "the sample settles no pixels");
    let settings = FrameSettings {
        camera: document.cameras.active().camera,
        config,
        scene_seed: 7,
        reject_fireflies: true,
        clamp_direct: None,
        clamp_indirect: None,
    };
    (snap, settings)
}

/// A pixel's sums and count, bit for bit.
fn pixel_bits(p: &tequila_render_core::framebuffer::Pixel) -> [u32; 12] {
    [
        p.sum.r.to_bits(), p.sum.g.to_bits(), p.sum.b.to_bits(), p.clamped_energy.to_bits(), p.background_sum.r.to_bits(), p.coverage_sum.to_bits(), p.samples,
        p.albedo_sum.r.to_bits(), p.normal_sum.x.to_bits(), p.first_instance, p.sum_squared_luminance.to_bits() as u32, (p.sum_squared_luminance.to_bits() >> 32) as u32,
    ]
}

/// The card judges which pixels have settled by the processor's rule
/// (`Framebuffer::update_adaptive_retirement`, `settle.wgsl`): on the same
/// sums, the same pixels - but for one whose noise, or a neighbour's, is
/// within a thousandth of the line, which the card works out in single
/// precision and the processor in double.
#[test]
fn the_card_settles_the_pixels_the_processor_would() {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let threshold = 0.02;
    let (snap, settings) = adaptive_headphones(Some(threshold));
    let renderer = renderer(gpu, &snap);
    let (width, height) = (480, 270);
    let mut framebuffer = Framebuffer::new(width, height);
    renderer.render_pass(&mut framebuffer, &settings, 32);
    let mut processor = framebuffer.clone();
    processor.update_adaptive_retirement(threshold, 16);
    let mut card = framebuffer.clone();
    renderer.settle_on_card(&mut card, threshold);
    let (apart, explained) = settled_apart(&framebuffer, &processor, &card, threshold);
    let settled = processor.converged_fraction();
    eprintln!(
        "settled at 32 samples: {:.2}% by the processor, {:.2}% by the card; {apart} pixels apart, {explained} of them within a thousandth of the line",
        settled * 100.0,
        card.converged_fraction() * 100.0
    );
    assert!(settled > 0.1 && settled < 0.9, "{:.0}% settled: too few or too many for this to say anything", settled * 100.0);
    assert_eq!(apart, explained, "the card settled pixels the processor would not, or left ones it would settle");
}

/// The pixels the processor and the card settled differently in
/// `framebuffer`, judged by `threshold`, and how many of them lie within a
/// thousandth of the line, their own noise or a neighbour's, where the two
/// may round apart.
fn settled_apart(framebuffer: &Framebuffer, processor: &Framebuffer, card: &Framebuffer, threshold: f32) -> (usize, usize) {
    let (width, height) = (framebuffer.width, framebuffer.height);
    let near = |error: f32, line: f32| (error / line - 1.0).abs() < 1e-3;
    let (mut apart, mut explained) = (0, 0);
    for i in 0..width * height {
        if processor.pixels()[i].retired == card.pixels()[i].retired {
            continue;
        }
        apart += 1;
        let (x, y) = (i % width, i / width);
        let own = near(framebuffer.pixels()[i].relative_error(), threshold);
        let neighbour = (y.saturating_sub(1)..(y + 2).min(height)).any(|ny| (x.saturating_sub(1)..(x + 2).min(width)).any(|nx| near(framebuffer.pixel(nx, ny).relative_error(), threshold * 4.0)));
        explained += usize::from(own || neighbour);
    }
    (apart, explained)
}

/// A frame of more than 4,194,240 pixels - past which the card's lists
/// take more than the 65,535 workgroups a dispatch's row may have - settles
/// on the card as on the processor, and the card counts the pixels still
/// sampling it would catch up: 2560 x 1640, tiled from the Headphones at
/// 480 x 270, its tiles at 24 and 32 samples by turns.
#[test]
fn a_frame_past_4k_pixels_settles_on_the_card() {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let threshold = 0.02;
    let (snap, settings) = adaptive_headphones(Some(threshold));
    let renderer = renderer(gpu, &snap);
    let (tile_width, tile_height) = (480, 270);
    let mut fewer = Framebuffer::new(tile_width, tile_height);
    renderer.render_pass(&mut fewer, &settings, 24);
    let mut more = fewer.clone();
    renderer.render_pass(&mut more, &settings, 8);
    let (width, height) = (2560, 1640);
    assert!(width * height > 65_535 * 64, "the frame is not past the lists' first row");
    let mut framebuffer = Framebuffer::new(width, height);
    for y in 0..height {
        for x in 0..width {
            let tile = if (x / tile_width + y / tile_height) % 2 == 0 { &fewer } else { &more };
            framebuffer.pixels_mut()[y * width + x] = *tile.pixel(x % tile_width, y % tile_height);
        }
    }
    let mut processor = framebuffer.clone();
    processor.update_adaptive_retirement(threshold, 16);
    let mut card = framebuffer.clone();
    let lagging = renderer.settle_on_card(&mut card, threshold) as usize;
    let (apart, explained) = settled_apart(&framebuffer, &processor, &card, threshold);
    let behind = |judged: &Framebuffer| judged.pixels().iter().filter(|p| !p.retired && p.samples < 32).count();
    eprintln!(
        "{width} x {height}: {:.2}% settled by the processor, {:.2}% by the card, {apart} pixels apart ({explained} within a thousandth of the line); {lagging} still sampling at 24 on the card, {} on the processor",
        processor.converged_fraction() * 100.0,
        card.converged_fraction() * 100.0,
        behind(&processor)
    );
    assert_eq!(apart, explained, "the card settled pixels the processor would not, or left ones it would settle");
    assert_eq!(lagging, behind(&card), "the card counted otherwise the pixels it would catch up");
    assert!(lagging > 100_000, "too few pixels behind for this to say anything: {lagging}");
}

/// A settling pass brings every pixel still sampling to the most any holds
/// and the pass's samples (`GpuRenderer::render_pass_settling`), as the
/// processor's pass does: pixels the processor settled early that wake
/// beside noisy ones catch up, each with its own next samples - so a pixel
/// at the pass's count is, to the bit, the pixel rendered straight there -
/// and none is left behind. A pixel left with fewer has settled, its noise
/// under the line. Kept on the card or not, one picture, and the card
/// counts the settled pixels as the framebuffer does.
#[test]
fn a_settling_pass_catches_up_the_pixels_that_wake() {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let threshold = 0.01;
    let (snap, settings) = adaptive_headphones(Some(threshold));
    let renderer = renderer(gpu, &snap);
    let (width, height) = (480, 270);
    let mut at_16 = Framebuffer::new(width, height);
    renderer.render_pass(&mut at_16, &settings, 16);
    let mut at_64 = at_16.clone();
    renderer.render_pass(&mut at_64, &settings, 48);
    let mut at_72 = at_64.clone();
    renderer.render_pass(&mut at_72, &settings, 8);
    // Every other pixel settled at 16 samples, as if by the processor; the
    // rest at 64, still sampling.
    let early = |i: usize| (i % width + i / width) % 2 == 0;
    let mut uneven = at_64.clone();
    for (i, (pixel, few)) in uneven.pixels_mut().iter_mut().zip(at_16.pixels()).enumerate() {
        if early(i) {
            *pixel = *few;
            pixel.retired = true;
        }
    }
    let mut settled = uneven.clone();
    renderer.render_pass_settling(&mut settled, &settings, 8);
    let mut kept = tequila_render_gpu::transport::KeptPixels::new();
    let mut kept_on = uneven.clone();
    renderer.render_pass_kept(&mut kept, &mut kept_on, &settings, 8, true, true);
    assert_eq!(kept.samples(), Some(72));
    let (mut caught_up, mut left, mut apart, mut kept_apart) = (0, 0, 0, 0);
    for (i, ((p, k), straight)) in settled.pixels().iter().zip(kept_on.pixels()).zip(at_72.pixels()).enumerate() {
        kept_apart += usize::from(pixel_bits(p) != pixel_bits(k) || p.retired != k.retired);
        if !p.retired {
            assert_eq!(p.samples, 72, "pixel {i}, still sampling, holds {} samples, not the pass's 72", p.samples);
        }
        if p.samples == 72 {
            apart += usize::from(pixel_bits(p) != pixel_bits(straight));
            caught_up += usize::from(early(i));
        } else {
            left += 1;
            assert!(p.relative_error() < threshold * 1.001, "pixel {i}, settled at {} samples, is noisier than the line: {}", p.samples, p.relative_error());
        }
    }
    let fraction = settled.converged_fraction();
    eprintln!(
        "a settling pass from 64 to 72 samples: {caught_up} pixels settled at 16 woke and caught up, {left} stayed settled with fewer; {:.2}% settled; {apart} pixels at 72 apart from rendered straight there, {kept_apart} kept on the card apart from not",
        fraction * 100.0
    );
    assert!(caught_up > 1000, "too few pixels woke for this to say anything");
    assert!(left > 0, "no pixel stayed settled");
    assert_eq!(apart, 0, "pixels that caught up did not draw their own next samples");
    assert_eq!(kept_apart, 0, "kept on the card, the picture is another");
    let counted = kept.settled().expect("kept");
    assert!((counted - fraction).abs() < 1e-6, "the card counts {:.4}% settled, the framebuffer {:.4}%", counted * 100.0, fraction * 100.0);
}

/// The card's adaptive sampling is the processor's: the Headphones at 64
/// samples, settling pixels at the sample's own threshold, against the
/// processor's final render, which judges after each pass of 2 samples, as
/// the card does up to 64 (`settle_after`) - within the parity set's bar,
/// the same pixels settled and the same samples drawn, within a hair. Cut
/// into calls of other sizes, the card's picture is the same to the bit.
#[test]
fn adaptive_sampling_on_the_card_is_the_processors() {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let (snap, settings) = adaptive_headphones(None);
    let threshold = settings.config.adaptive_sampling_threshold;
    let (width, height, samples) = (480, 270, 64);
    let renderer = renderer(gpu, &snap);
    let time = |settle: bool| {
        let started = std::time::Instant::now();
        let mut framebuffer = Framebuffer::new(width, height);
        if settle {
            renderer.render_pass_settling(&mut framebuffer, &settings, samples);
        } else {
            renderer.render_pass(&mut framebuffer, &settings, samples);
        }
        (framebuffer, started.elapsed().as_secs_f64())
    };
    // Once for the kernel's build, then each way.
    let _ = time(false);
    let (every, every_time) = time(false);
    let (card, card_time) = time(true);
    let mut cut = Framebuffer::new(width, height);
    for n in [3, 13, 1, 30, 17] {
        renderer.render_pass_settling(&mut cut, &settings, n);
    }
    let cut_apart = card.pixels().iter().zip(cut.pixels()).filter(|(a, b)| pixel_bits(a) != pixel_bits(b) || a.retired != b.retired).count();

    let started = std::time::Instant::now();
    let intersector = EmbreeIntersector::build(&Device::shared().expect("an Embree device"), snap).expect("builds");
    let context = RenderContext { camera: settings.camera, config: settings.config.clone(), scene_seed: settings.scene_seed, ..RenderContext::default() };
    let mut schedule = ProgressiveSchedule::default();
    schedule.update(60_000);
    let mut processor = Framebuffer::new(width, height);
    while processor.min_samples() < samples && processor.converged_fraction() < 1.0 {
        render_pass(&intersector, &mut processor, &context, &schedule, 2);
    }
    let processor_time = started.elapsed().as_secs_f64();

    let (mut sum, mut far) = (0.0f64, 0usize);
    for (a, b) in card.pixels().iter().zip(processor.pixels()) {
        let (a, b) = (a.mean(), b.mean());
        let d = [(a.r - b.r).abs(), (a.g - b.g).abs(), (a.b - b.b).abs()];
        sum += (d[0] + d[1] + d[2]) as f64;
        far += usize::from(d[0].max(d[1]).max(d[2]) > 0.02);
    }
    let pixels = width * height;
    let mean = sum / (pixels * 3) as f64;
    let drawn = |f: &Framebuffer| f.pixels().iter().map(|p| p.samples as u64).sum::<u64>() as f64 / pixels as f64;
    let settled_apart = card.pixels().iter().zip(processor.pixels()).filter(|(a, b)| a.retired != b.retired).count();
    eprintln!(
        "adaptive at {threshold}, {width}x{height}, {samples} samples: mean |difference| {mean:.6}, {far} pixels ({:.3}%) more than 0.02 apart; \
         settled {:.2}% on the card, {:.2}% on the processor, {settled_apart} pixels settled one way and not the other; \
         samples a pixel {:.2} on the card, {:.2} on the processor; cut into calls, {cut_apart} pixels apart; \
         the card {card_time:.2} s settling against {every_time:.2} s sampling every pixel, the processor {processor_time:.2} s",
        100.0 * far as f64 / pixels as f64,
        card.converged_fraction() * 100.0,
        processor.converged_fraction() * 100.0,
        drawn(&card),
        drawn(&processor),
    );
    assert!(mean < 0.002, "the mean absolute difference is {mean:.6}, not under 0.002");
    assert!(far * 1000 <= pixels, "{far} pixels more than 0.02 apart");
    assert!(settled_apart * 200 <= pixels, "{settled_apart} pixels settled on one and not the other");
    assert!((drawn(&card) / drawn(&processor) - 1.0).abs() < 0.01, "the card drew {:.2} samples a pixel, the processor {:.2}", drawn(&card), drawn(&processor));
    assert!(card.converged_fraction() > 0.05, "too few pixels settled for this to say anything");
    assert_eq!(cut_apart, 0, "cut into calls of other sizes, the card's picture is another");
    let _ = every;
}

/// The Headphones sample as it shipped until 2026-12-28, which this file's
/// limits were measured on
/// (`tequila-format/tests/data/first_headphones.tequila`): its five graph
/// materials - leather, the brushed stainless hairline that draws the
/// anisotropy's tangent, the rest grained by noise into their bump - run as
/// programs on the card (`docs/07` R3, stage 1), from its own camera, at the
/// parity set's size, samples and seed.
#[test]
fn the_headphones_are_the_processors_picture() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tequila-format/tests/data/first_headphones.tequila");
    let loaded = tequila_format::load(&path).expect("the Headphones sample loads");
    let document = loaded.document;
    let camera = document.cameras.active().camera;
    // Every one of its graphs is one the card runs.
    let mut environments = tequila_scene::environment::EnvironmentCache::new();
    let environment = environments.environment(&document.environment);
    let (snap, _) = snapshot(&document, environment, &mut MeshCache::new());
    let lowered = tequila_render_gpu::transport::lower_programs(&snap);
    let refused: Vec<String> = lowered.iter().enumerate().filter_map(|(i, l)| l.as_ref().err().map(|why| format!("material {i}: {why}"))).collect();
    let runs = lowered.iter().filter(|l| matches!(l, Ok(Some(_)))).count();
    eprintln!("Headphones: {runs} materials run as programs on the card");
    assert!(refused.is_empty(), "the card refuses: {refused:?}");
    same_shot(Shot { name: "headphones".into(), document, camera, width: 320, height: 180, samples: 256, seed: 7, cache: MeshCache::new() });
}

/// The headphones that ship now (`assets/samples/Headphones.tequila`), as the
/// first pair is: half a million triangles, fifteen materials, most of them
/// graphs, and a floor that blurs and fades what it reflects.
#[test]
fn the_shipped_headphones_are_the_processors_picture() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/samples/Headphones.tequila");
    let document = tequila_format::load(&path).expect("the Headphones sample loads").document;
    let camera = document.cameras.active().camera;
    same_shot(Shot { name: "shipped_headphones".into(), document, camera, width: 320, height: 180, samples: 256, seed: 7, cache: MeshCache::new() });
}

/// A preset wall: the Headphones' parts and camera, every material of it
/// swapped for a preset of the standard library that the card runs as a
/// program - one opaque on the card's stack, glowing nowhere, with no
/// cutout and no fibres - spread over the library by `variant`. Their
/// rounded edges are taken off, as the card has no Bevel yet.
fn preset_wall(variant: usize) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tequila-format/tests/data/first_headphones.tequila");
    let mut document = tequila_format::load(&path).expect("the Headphones sample loads").document;
    let (entries, _) = tequila_format::library::read_directory(&tequila_format::library::standard_directory());
    let runnable: Vec<_> = entries
        .into_iter()
        .filter(|entry| {
            let Ok(program) = entry.graph.compile() else { return false };
            let m = &program.constants;
            matches!(tequila_render_gpu::program::lower(&program), Ok(Some(_)))
                && tequila_render_gpu::material::GpuMaterial::supports(m)
                // Opaque, as the walls were before the card took glass.
                && m.transmission_weight == 0.0
                // Nor walked under, as the walls were before the card took
                // subsurface: the subsurface walls wear those.
                && m.subsurface_weight == 0.0
                && m.emission_luminance <= 0.0
                && m.geometry_opacity >= 0.999
                && m.fuzz_density <= 0.0
                // Nor glowing or cut out where its program says.
                && !program.driven.iter().any(|(param, _)| {
                    use tequila_materials::material_type::Param;
                    matches!(param, Param::Opacity | Param::EmissionColor | Param::EmissionLuminance)
                })
        })
        .collect();
    let keys: Vec<_> = document.materials.keys().collect();
    let stride = (runnable.len() / (2 * keys.len()).max(1)).max(1);
    let mut names = Vec::new();
    for (j, key) in keys.iter().enumerate() {
        let entry = &runnable[((2 * j + variant) * stride) % runnable.len()];
        let mut definition = entry.definition();
        definition.graph.material_mut().edge_radius = 0.0;
        names.push(entry.name.clone());
        document.materials.insert_with_key(*key, definition);
    }
    eprintln!("preset wall {variant}: {}", names.join(", "));
    let camera = document.cameras.active().camera;
    // 512 samples, not the set's 256, where the first wall's bumped cushions
    // scatter by rounding alone: 66 pixels of the card's were more than 0.02
    // apart, and 37 to 61 of the processor's from its own with the camera
    // moved one unit in the last place. At 1,024 they are 4, and 3 to 6; a
    // difference that is one stays, whatever the samples.
    same_shot(Shot { name: format!("preset_wall_{variant}"), document, camera, width: 320, height: 180, samples: 512, seed: 7, cache: MeshCache::new() });
}

#[test]
fn a_preset_wall_is_the_processors_picture() {
    preset_wall(0);
}

#[test]
fn another_preset_wall_is_the_processors_picture() {
    preset_wall(1);
}

/// Whether the card runs `program` now where stage 1's lowering did not:
/// the transport's lowering takes it (its pictures none loaded, as no
/// preset of these has one), `program::lower` refuses it.
fn newly_on_the_card(program: &tequila_materials::graph::CompiledGraph) -> bool {
    let mut pictures = tequila_render_gpu::textures::CardPictures::default();
    pictures.finish();
    tequila_render_gpu::program::lower(program).is_err()
        && matches!(tequila_render_gpu::program::lower_with(program, tequila_render_gpu::textures::Pictures::On(&pictures)), Ok(Some(_)))
}

/// Whether a program reads a wear pattern (`tequila_texture::wear`).
fn worn(program: &tequila_materials::graph::CompiledGraph) -> bool {
    use tequila_materials::graph::Instruction;
    program.instructions.iter().any(|i| matches!(i, Instruction::Evaluate { procedural, .. } if procedural.is_wear()))
}

/// A wall of the presets the card has run since R3's procedural nodes
/// (`newly_on_the_card`: Tequila's procedurals, Wave, Gabor, the curvature
/// and the baked occlusion; the worn ones are `a_worn_wall`'s), the Headphones' parts and camera as the preset
/// walls have them, opaque and glowing nowhere: wall `variant` of
/// [`NEW_WALLS`], which between them wear every one of those presets.
fn new_preset_wall(variant: usize) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tequila-format/tests/data/first_headphones.tequila");
    let mut document = tequila_format::load(&path).expect("the Headphones sample loads").document;
    let (entries, _) = tequila_format::library::read_directory(&tequila_format::library::standard_directory());
    let runnable: Vec<_> = entries
        .into_iter()
        .filter(|entry| {
            let Ok(program) = entry.graph.compile() else { return false };
            let m = &program.constants;
            newly_on_the_card(&program)
                && !worn(&program)
                && tequila_render_gpu::material::GpuMaterial::supports(m)
                && m.transmission_weight == 0.0
                && m.emission_luminance <= 0.0
                && m.geometry_opacity >= 0.999
                && m.fuzz_density <= 0.0
                // Nor glowing or cut out where its program says, as the
                // older walls: the card took those after these nodes.
                && !program.driven.iter().any(|(param, _)| {
                    use tequila_materials::material_type::Param;
                    matches!(param, Param::Opacity | Param::EmissionColor | Param::EmissionLuminance)
                })
        })
        .collect();
    assert!(!runnable.is_empty(), "no preset is newly on the card");
    let keys: Vec<_> = document.materials.keys().collect();
    let mut names = Vec::new();
    for (j, key) in keys.iter().enumerate() {
        let entry = &runnable[(NEW_WALLS * j + variant) % runnable.len()];
        let mut definition = entry.definition();
        definition.graph.material_mut().edge_radius = 0.0;
        names.push(entry.name.clone());
        document.materials.insert_with_key(*key, definition);
    }
    assert!(NEW_WALLS * keys.len() >= runnable.len(), "{} presets newly on the card, more than {NEW_WALLS} walls of {} wear", runnable.len(), keys.len());
    eprintln!("new preset wall {variant} (of {} newly on the card): {}", runnable.len(), names.join(", "));
    let camera = document.cameras.active().camera;
    same_shot(Shot { name: format!("new_preset_wall_{variant}"), document, camera, width: 320, height: 180, samples: 256, seed: 7, cache: MeshCache::new() });
}

#[test]
fn a_wall_of_the_new_presets_is_the_processors_picture() {
    new_preset_wall(0);
}

#[test]
fn another_wall_of_the_new_presets_is_the_processors_picture() {
    new_preset_wall(1);
}

#[test]
fn a_third_wall_of_the_new_presets_is_the_processors_picture() {
    new_preset_wall(2);
}

/// The Headphones in the library's worn presets alone that the card runs,
/// those whose program reads a wear pattern (`tequila_texture::wear`: dust,
/// fingerprints, scuffs, worn edges; scratches are the processor's still),
/// each part in one of them in turn.
#[test]
fn a_worn_wall_is_the_processors_picture() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tequila-format/tests/data/first_headphones.tequila");
    let mut document = tequila_format::load(&path).expect("the Headphones sample loads").document;
    let (entries, _) = tequila_format::library::read_directory(&tequila_format::library::standard_directory());
    let worn: Vec<_> = entries
        .into_iter()
        .filter(|entry| {
            let Ok(program) = entry.graph.compile() else { return false };
            worn(&program) && newly_on_the_card(&program)
        })
        .collect();
    assert!(worn.len() >= 2, "the card runs {} worn presets", worn.len());
    let keys: Vec<_> = document.materials.keys().collect();
    let mut names = Vec::new();
    for (j, key) in keys.iter().enumerate() {
        let entry = &worn[j % worn.len()];
        let mut definition = entry.definition();
        definition.graph.material_mut().edge_radius = 0.0;
        names.push(entry.name.clone());
        document.materials.insert_with_key(*key, definition);
    }
    eprintln!("worn wall: {}", names.join(", "));
    let camera = document.cameras.active().camera;
    same_shot(Shot { name: "worn_wall".to_string(), document, camera, width: 320, height: 180, samples: 256, seed: 7, cache: MeshCache::new() });
}

/// The presets that wear their edges (Edge Wear on the part itself) on
/// every part of the Headphones, close enough that the worn edges are
/// pixels wide, which they are not on `a_worn_wall`: the pattern reads the
/// curvature the card uploads only for a program that reads it.
#[test]
fn worn_edges_are_the_processors_picture() {
    use tequila_materials::graph::Instruction;
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tequila-format/tests/data/first_headphones.tequila");
    let mut document = tequila_format::load(&path).expect("the Headphones sample loads").document;
    let (entries, _) = tequila_format::library::read_directory(&tequila_format::library::standard_directory());
    let edges: Vec<_> = entries
        .into_iter()
        .filter(|entry| {
            let Ok(program) = entry.graph.compile() else { return false };
            program.instructions.iter().any(|i| matches!(i, Instruction::Evaluate { procedural, mapping: None, .. } if matches!(**procedural, tequila_texture::procedural::Procedural::EdgeWear(_))))
        })
        .collect();
    assert!(!edges.is_empty(), "no preset wears its edges");
    let keys: Vec<_> = document.materials.keys().collect();
    let mut names = Vec::new();
    for (j, key) in keys.iter().enumerate() {
        let entry = &edges[j % edges.len()];
        let mut definition = entry.definition();
        definition.graph.material_mut().edge_radius = 0.0;
        names.push(entry.name.clone());
        document.materials.insert_with_key(*key, definition);
    }
    eprintln!("worn edges: {}", names.join(", "));
    let camera = document.cameras.active().camera;
    same_shot(Shot { name: "worn_edges".to_string(), document, camera, width: 640, height: 360, samples: 256, seed: 7, cache: MeshCache::new() });
}

/// How many walls the presets newly on the card are spread over.
const NEW_WALLS: usize = 3;

/// The presets of the standard library that round their edges
/// (`edge_radius`) and that the card renders whole: its lowering takes
/// their programs (their pictures none loaded, as no preset of these has
/// one), its stack their surfaces, and they grow no fibres and wear no
/// flakes. Glass, glows and cutouts among them.
fn rounding_presets() -> Vec<tequila_format::library::LibraryEntry> {
    let (entries, _) = tequila_format::library::read_directory(&tequila_format::library::standard_directory());
    let mut pictures = tequila_render_gpu::textures::CardPictures::default();
    pictures.finish();
    entries
        .into_iter()
        .filter(|entry| {
            let Ok(program) = entry.graph.compile() else { return false };
            let m = &program.constants;
            m.edge_radius > 0.0
                && tequila_render_gpu::program::lower_with(&program, tequila_render_gpu::textures::Pictures::On(&pictures)).is_ok()
                && tequila_render_gpu::material::GpuMaterial::supports(m)
                && m.fuzz_density <= 0.0
                // Nor flakes, which the card left out when these walls
                // were chosen: kept out, so the walls keep their members
                // (the flake presets have a wall of their own).
                && m.flake_weight <= 1e-4
                // Nor glass that disperses light, for the same reason.
                && !(m.transmission_weight > 0.0 && m.transmission_dispersion_abbe > 0.0)
                // Nor walked in or under, as the walls were before the card
                // took media: the subsurface and scattering walls wear those.
                && m.subsurface_weight == 0.0
                && !(m.transmission_weight > 0.0 && m.volume_scattering().is_some())
        })
        .collect()
}

/// A bevel wall: the Headphones' parts and camera, every material swapped
/// for a preset that rounds its edges, its radius and probes kept
/// ([`rounding_presets`]), spread over them by `variant` of
/// [`BEVEL_WALLS`].
fn bevel_wall(variant: usize) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tequila-format/tests/data/first_headphones.tequila");
    let mut document = tequila_format::load(&path).expect("the Headphones sample loads").document;
    let runnable = rounding_presets();
    assert!(!runnable.is_empty(), "no preset rounds its edges");
    let keys: Vec<_> = document.materials.keys().collect();
    let stride = (runnable.len() / (BEVEL_WALLS * keys.len()).max(1)).max(1);
    let mut names = Vec::new();
    for (j, key) in keys.iter().enumerate() {
        let entry = &runnable[((BEVEL_WALLS * j + variant) * stride) % runnable.len()];
        names.push(format!("{} ({} m)", entry.name, entry.graph.material().edge_radius));
        document.materials.insert_with_key(*key, entry.definition());
    }
    eprintln!("bevel wall {variant} (of {} presets that round their edges): {}", runnable.len(), names.join(", "));
    let camera = document.cameras.active().camera;
    same_shot(Shot { name: format!("bevel_wall_{variant}"), document, camera, width: 320, height: 180, samples: 256, seed: 7, cache: MeshCache::new() });
}

#[test]
fn a_bevel_wall_is_the_processors_picture() {
    bevel_wall(0);
}


#[test]
fn another_bevel_wall_is_the_processors_picture() {
    bevel_wall(1);
}

#[test]
fn a_third_bevel_wall_is_the_processors_picture() {
    bevel_wall(2);
}

/// How many walls the presets that round their edges are spread over.
const BEVEL_WALLS: usize = 3;

/// Which presets of the bevel walls the card renders otherwise: each swapped
/// in alone, rounded, and again with its edges sharp. Run by hand,
/// `TEQUILA_PARITY_REPORT_ONLY=1 cargo test --test parity -- --ignored
/// --nocapture bevel_walls_one_by_one`.
#[test]
#[ignore]
fn the_bevel_walls_one_by_one() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tequila-format/tests/data/first_headphones.tequila");
    let original = tequila_format::load(&path).expect("the Headphones sample loads").document;
    let runnable = rounding_presets();
    let keys: Vec<_> = original.materials.keys().collect();
    let stride = (runnable.len() / (BEVEL_WALLS * keys.len()).max(1)).max(1);
    for variant in 0..BEVEL_WALLS {
        for (j, key) in keys.iter().enumerate() {
            let entry = &runnable[((BEVEL_WALLS * j + variant) * stride) % runnable.len()];
            for rounded in [true, false] {
                let mut document = original.clone();
                let mut definition = entry.definition();
                if !rounded {
                    definition.graph.material_mut().edge_radius = 0.0;
                }
                document.materials.insert_with_key(*key, definition);
                let camera = document.cameras.active().camera;
                eprint!("{} on {key:?}, {}: ", entry.name, if rounded { "rounded" } else { "sharp" });
                same_shot(Shot { name: format!("bevel_one_{variant}_{j}_{rounded}"), document, camera, width: 160, height: 90, samples: 128, seed: 7, cache: MeshCache::new() });
            }
        }
    }
}

/// What the snapshot measures at the mesh's corners, read by programs on the
/// card (R3: the curvature, the baked occlusion, the distance to other parts,
/// vertex colours): the Headphones' parts, every mesh given vertex colours
/// banded over it, every material its constants with one of the measures
/// driving its base colour or its roughness - the barycentrics worked out
/// again at the hit, the measures uploaded and weighed, the curvature by the
/// part's scale, the colours into the rendering space.
#[test]
fn the_measured_headphones_are_the_processors_picture() {
    use tequila_materials::graph::{CurvatureMode, MaterialGraph, Node, NodeKind, Socket, Value};
    use tequila_materials::material_type::Param;
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tequila-format/tests/data/first_headphones.tequila");
    let mut document = tequila_format::load(&path).expect("the Headphones sample loads").document;
    let meshes: Vec<_> = document.geometry.keys().collect();
    for key in meshes {
        let mut mesh = document.geometry.get(key).expect("a mesh").clone();
        let band = |x: f32| 0.5 + 0.5 * (x * 60.0).sin();
        mesh.colors = mesh.positions.iter().map(|p| tequila_core::math::Vec4 { x: band(p.x), y: band(p.y + 0.01), z: band(p.z - 0.02), w: 1.0 }).collect();
        document.geometry.insert_with_key(key, mesh);
    }
    let colour = |r: f32, g: f32, b: f32| Value::Color(tequila_core::spectrum::Spectrum { r, g, b });
    let keys: Vec<_> = document.materials.keys().collect();
    for (j, key) in keys.iter().enumerate() {
        let mut definition = document.materials.get(*key).expect("a material").clone();
        let mut graph = MaterialGraph::from_material(definition.graph.material().clone());
        graph.material_mut().edge_radius = 0.0;
        let output = graph.output();
        // A mask between two colours, into the base colour.
        let mix_into_base = |graph: &mut MaterialGraph, mask: NodeKind| {
            let mask = graph.add_node(Node::new(mask));
            let mut mix = Node::new(NodeKind::Mix);
            mix.literals.insert(Socket::Input(0), colour(0.05, 0.05, 0.06));
            mix.literals.insert(Socket::Input(1), colour(0.9, 0.55, 0.2));
            let mix = graph.add_node(mix);
            graph.connect(mask, mix, Socket::Input(2));
            graph.connect(mix, output, Socket::Param(Param::BaseColor));
        };
        match j % 5 {
            0 => mix_into_base(&mut graph, NodeKind::Curvature { mode: CurvatureMode::Convex, radius: 0.004, contrast: 1.2 }),
            1 => mix_into_base(&mut graph, NodeKind::Occlusion { radius: 0.01, contrast: 1.5 }),
            2 => {
                let distance = graph.add_node(Node::new(NodeKind::Distance { radius: 0.02 }));
                graph.connect(distance, output, Socket::Param(Param::SpecularRoughness));
                let curvature = graph.add_node(Node::new(NodeKind::Curvature { mode: CurvatureMode::Both, radius: 0.003, contrast: 0.7 }));
                graph.connect(curvature, output, Socket::Param(Param::BaseColor));
            }
            3 => {
                let painted = graph.add_node(Node::new(NodeKind::VertexColor));
                graph.connect(painted, output, Socket::Param(Param::BaseColor));
            }
            _ => mix_into_base(&mut graph, NodeKind::Curvature { mode: CurvatureMode::Concave, radius: 0.004, contrast: 1.0 }),
        }
        definition.graph = graph;
        document.materials.insert_with_key(*key, definition);
    }
    let camera = document.cameras.active().camera;
    same_shot(Shot { name: "measured_headphones".into(), document, camera, width: 320, height: 180, samples: 256, seed: 7, cache: MeshCache::new() });
}

/// Every Tequila procedural the card runs, at the menu's settings
/// (`Procedural::catalog`; Wood (Advanced) and the wear patterns are not on
/// the card): the
/// Headphones' parts, each material its constants with one pattern mixing
/// its base colour between two and, on every other part, bumping it too;
/// in the part's space, and on every third part through a planar mapping.
#[test]
fn the_patterned_headphones_are_the_processors_picture() {
    use tequila_materials::graph::{MaterialGraph, Node, NodeKind, Socket, Value};
    use tequila_materials::material_type::Param;
    use tequila_texture::procedural::Procedural;
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tequila-format/tests/data/first_headphones.tequila");
    let mut document = tequila_format::load(&path).expect("the Headphones sample loads").document;
    let patterns: Vec<Procedural> = Procedural::catalog().into_iter().filter(|p| !matches!(p, Procedural::WoodAdvanced { .. }) && !p.is_wear()).collect();
    let colour = |r: f32, g: f32, b: f32| Value::Color(tequila_core::spectrum::Spectrum { r, g, b });
    let keys: Vec<_> = document.materials.keys().collect();
    let mut names = Vec::new();
    for (j, key) in keys.iter().enumerate() {
        let mut definition = document.materials.get(*key).expect("a material").clone();
        let mut graph = MaterialGraph::from_material(definition.graph.material().clone());
        graph.material_mut().edge_radius = 0.0;
        let output = graph.output();
        let pattern = patterns[j % patterns.len()];
        names.push(pattern.label());
        let node = graph.add_node(Node::new(NodeKind::Procedural { procedural: Box::new(pattern), seed: j as u32 * 7 }));
        if j % 3 == 2 {
            let planar = tequila_texture::projection::Mapping { projection: tequila_texture::projection::Projection::Planar, axis: tequila_texture::projection::Axis::Z, real_world_units: true, scale: tequila_core::math::vec3(0.05, 0.05, 1.0), ..Default::default() };
            let m = graph.add_node(Node::new(NodeKind::Mapping2d { mapping: planar }));
            graph.connect(m, node, Socket::Input(0));
        }
        let mut mix = Node::new(NodeKind::Mix);
        mix.literals.insert(Socket::Input(0), colour(0.06, 0.07, 0.08));
        mix.literals.insert(Socket::Input(1), colour(0.85, 0.6, 0.3));
        let mix = graph.add_node(mix);
        graph.connect(node, mix, Socket::Input(2));
        graph.connect(mix, output, Socket::Param(Param::BaseColor));
        if j % 2 == 0 {
            let bump = graph.add_node(Node::new(NodeKind::Bump { depth: 0.0003 }));
            graph.connect(node, bump, Socket::Input(0));
            graph.connect(bump, output, Socket::Param(Param::Bump));
        }
        definition.graph = graph;
        document.materials.insert_with_key(*key, definition);
    }
    eprintln!("patterned headphones: {}", names.join(", "));
    let camera = document.cameras.active().camera;
    same_shot(Shot { name: "patterned_headphones".into(), document, camera, width: 320, height: 180, samples: 256, seed: 7, cache: MeshCache::new() });
}

/// Which presets of the walls the card renders otherwise: each swapped in
/// alone. Run by hand, `TEQUILA_PARITY_REPORT_ONLY=1 cargo test --test parity
/// -- --ignored --nocapture one_by_one`.
#[test]
#[ignore]
fn the_preset_walls_one_by_one() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tequila-format/tests/data/first_headphones.tequila");
    let original = tequila_format::load(&path).expect("the Headphones sample loads").document;
    let (entries, _) = tequila_format::library::read_directory(&tequila_format::library::standard_directory());
    let runnable: Vec<_> = entries
        .into_iter()
        .filter(|entry| {
            let Ok(program) = entry.graph.compile() else { return false };
            let m = &program.constants;
            matches!(tequila_render_gpu::program::lower(&program), Ok(Some(_)))
                && tequila_render_gpu::material::GpuMaterial::supports(m)
                // Opaque, as the walls were before the card took glass.
                && m.transmission_weight == 0.0
                // Nor walked under, as the walls were before the card took
                // subsurface: the subsurface walls wear those.
                && m.subsurface_weight == 0.0
                && m.emission_luminance <= 0.0
                && m.geometry_opacity >= 0.999
                && m.fuzz_density <= 0.0
                // Nor glowing or cut out where its program says.
                && !program.driven.iter().any(|(param, _)| {
                    use tequila_materials::material_type::Param;
                    matches!(param, Param::Opacity | Param::EmissionColor | Param::EmissionLuminance)
                })
        })
        .collect();
    let keys: Vec<_> = original.materials.keys().collect();
    let stride = (runnable.len() / (2 * keys.len()).max(1)).max(1);
    for variant in 0..2 {
        for (j, key) in keys.iter().enumerate() {
            let entry = &runnable[((2 * j + variant) * stride) % runnable.len()];
            let mut document = original.clone();
            let mut definition = entry.definition();
            definition.graph.material_mut().edge_radius = 0.0;
            document.materials.insert_with_key(*key, definition);
            let camera = document.cameras.active().camera;
            eprint!("{} on {key:?}: ", entry.name);
            same_shot(Shot { name: format!("one_{variant}_{j}"), document, camera, width: 160, height: 90, samples: 128, seed: 7, cache: MeshCache::new() });
        }
    }
}

/// A preset on the Headphones' cups as its program and as its constants
/// alone: whether what the card renders otherwise is the program's or the
/// surface's. Run by hand, `TEQUILA_PARITY_REPORT_ONLY=1 TEQUILA_PRESETS=..
/// cargo test --test parity -- --ignored --nocapture program_or_surface`.
#[test]
#[ignore]
fn a_preset_as_program_or_surface() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tequila-format/tests/data/first_headphones.tequila");
    let original = tequila_format::load(&path).expect("the Headphones sample loads").document;
    let (entries, _) = tequila_format::library::read_directory(&tequila_format::library::standard_directory());
    let key = original.materials.keys().nth(12).expect("the cups' material");
    for name in std::env::var("TEQUILA_PRESETS").unwrap_or_default().split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let Some(entry) = entries.iter().find(|e| e.name == name) else { continue };
        let program = entry.graph.compile().expect("compiles");
        eprintln!("{name}: driven {:?}; fuzz {} coat {} metal {} aniso {}", program.driven.iter().map(|(p, _)| p.label()).collect::<Vec<_>>(), program.constants.fuzz_weight, program.constants.coat_weight, program.constants.base_metalness, program.constants.specular_roughness_anisotropy);
        for constant in [false, true] {
            let mut document = original.clone();
            let mut definition = entry.definition();
            if constant {
                definition.graph = tequila_materials::graph::MaterialGraph::from_material(program.constants.clone());
            }
            definition.graph.material_mut().edge_radius = 0.0;
            document.materials.insert_with_key(key, definition);
            let camera = document.cameras.active().camera;
            eprint!("  {}: ", if constant { "constants" } else { "program" });
            same_shot(Shot { name: format!("pos_{constant}"), document, camera, width: 160, height: 90, samples: 128, seed: 7, cache: MeshCache::new() });
        }
    }
}

/// The card drawing a scene again, with the same kernel, gives the same
/// picture to the bit. Run by hand: on an M3 Max about one render in thirty
/// of `bevelled_product` has one 4x4 block of pixels - a quarter of a
/// workgroup, half of a SIMD group - a hair from the others' (`docs/07` §2.6,
/// open item 8). TEQUILA_REPEAT_SCENE names the scene, TEQUILA_REPEAT_TIMES
/// how many renders, and TEQUILA_REPEAT_WHOLE=1 draws with the whole kernel.
#[test]
#[ignore = "by hand: the Mac's rare differing blocks (docs/07 2.6, item 8)"]
fn a_scene_drawn_again_is_the_same_picture() {
    let name = std::env::var("TEQUILA_REPEAT_SCENE").unwrap_or("bevelled_product".into());
    let times: usize = std::env::var("TEQUILA_REPEAT_TIMES").ok().and_then(|v| v.parse().ok()).unwrap_or(40);
    let scene = parity::scene(&name).expect("the parity set has it");
    let document = scene.document();
    let camera = scene.camera(&document);
    let mut cache = scene.cache();
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let mut environments = tequila_scene::environment::EnvironmentCache::new();
    let environment = environments.environment(&document.environment);
    let (mut snapshot, _) = snapshot(&document, environment, &mut cache);
    snapshot.background = parity::background(&document);
    let config = parity::config(&document);
    let mut renderer = renderer(gpu, &snapshot);
    renderer.accumulate_on_card = false;
    let settings = FrameSettings { camera, config, scene_seed: scene.seed, reject_fireflies: true, clamp_direct: None, clamp_indirect: None };
    if std::env::var("TEQUILA_REPEAT_WHOLE").is_ok_and(|v| v == "1") { renderer.set_kernel(KernelFeatures::ALL); }
    let bits = |p: &tequila_render_core::framebuffer::Pixel| [p.sum.r.to_bits(), p.sum.g.to_bits(), p.sum.b.to_bits(), p.coverage_sum.to_bits(), p.samples];
    let mut first = Framebuffer::new(scene.width, scene.height);
    renderer.render_pass(&mut first, &settings, scene.samples);
    let mut differing = 0;
    for t in 1..times {
        let mut again = Framebuffer::new(scene.width, scene.height);
        renderer.render_pass(&mut again, &settings, scene.samples);
        let idx: Vec<usize> = first.pixels().iter().zip(again.pixels()).enumerate().filter(|(_, (a, b))| bits(a) != bits(b)).map(|(i, _)| i).collect();
        let xy: Vec<(usize, usize)> = idx.iter().map(|i| (i % scene.width as usize, i / scene.width as usize)).collect();
        if idx.is_empty() {
            continue;
        }
        differing += 1;
        eprintln!("{name} render {t}: {} pixels differ from the first: {:?}", idx.len(), &xy[..xy.len().min(40)]);
        for &i in idx.iter().take(4) {
            let (a, b) = (&first.pixels()[i], &again.pixels()[i]);
            eprintln!("  pixel {i}: first sum {:?} samples {} coverage {}; again sum {:?} samples {} coverage {}", a.sum, a.samples, a.coverage_sum, b.sum, b.samples, b.coverage_sum);
        }
    }
    assert_eq!(differing, 0, "{name}: {differing} of {} renders are not the first one's picture", times - 1);
}

