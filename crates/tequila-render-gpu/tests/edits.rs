//! A scene edited (`docs/07` R4.3): the renderer it had goes on to the next,
//! taking over what the edit left as it was (`GpuRenderer::edited`,
//! `GpuRenderer::after`), and draws the picture a renderer made for the
//! edited scene alone draws, to the bit. Edits one after another, as a person
//! makes them, so a renderer here has come through every edit before.

use std::sync::Arc;

use tequila_core::math::{vec3, Transform};
use tequila_core::spectrum::Spectrum;
use tequila_materials::graph::{CurvatureMode, Node, NodeKind, Socket, TextureId};
use tequila_materials::material_type::Param;
use tequila_render_core::framebuffer::{Framebuffer, Pixel};
use tequila_render_core::scene::SceneSnapshot;
use tequila_render_gpu::device::{self, Needs};
use tequila_render_gpu::transport::{FrameSettings, GpuRenderer};
use tequila_render_gpu::variants::KernelCache;
use tequila_scene::command::{Command, CommandBus};
use tequila_scene::document::{BackgroundMode, SceneDocument};
use tequila_scene::environment::EnvironmentCache;
use tequila_scene::parity;
use tequila_scene::snapshot::{snapshot, MeshCache};
use tequila_texture::image::{ColorSpace, Image};
use tequila_texture::projection::Mapping;
use tequila_texture::texture::{MapRole, Texture};

const SAMPLES: u32 = 4;

fn bits(p: &Pixel) -> [u32; 10] {
    [
        p.sum.r.to_bits(),
        p.sum.g.to_bits(),
        p.sum.b.to_bits(),
        p.background_sum.r.to_bits(),
        p.background_sum.g.to_bits(),
        p.background_sum.b.to_bits(),
        p.coverage_sum.to_bits(),
        p.clamped_energy.to_bits(),
        p.samples,
        (p.sum_squared_luminance as f32).to_bits(),
    ]
}

/// A document being worked on, with the caches the application makes its
/// scenes through: what an edit leaves as it was, the next scene shares.
struct Work {
    document: SceneDocument,
    bus: CommandBus,
    meshes: MeshCache,
    environments: EnvironmentCache,
}

impl Work {
    fn scene(&mut self) -> SceneSnapshot {
        let environment = self.environments.environment(&self.document.environment);
        let (mut scene, _) = snapshot(&self.document, environment, &mut self.meshes);
        scene.background = self.environments.background(&self.document.environment);
        scene
    }

    fn apply(&mut self, command: Command) {
        self.bus.apply(&mut self.document, command).expect("the edit is made");
    }

    /// The graph of the material called `name`, changed by `change`.
    fn graph(&mut self, name: &str, change: impl Fn(&mut tequila_materials::graph::MaterialGraph)) {
        let (key, material) = self.document.materials.iter().find(|(_, m)| m.name == name).unwrap_or_else(|| panic!("no material {name}"));
        let mut graph = Box::new(material.graph.clone());
        change(&mut graph);
        self.apply(Command::SetGraph { material: key, graph });
    }

    /// The material called `name`, changed by `change`.
    fn material(&mut self, name: &str, change: impl Fn(&mut tequila_render_core::material::Material)) {
        self.graph(name, |graph| change(graph.material_mut()));
    }

    /// The first part wearing the material called `name`.
    fn part(&self, name: &str) -> tequila_scene::tree::NodeId {
        let (key, _) = self.document.materials.iter().find(|(_, m)| m.name == name).unwrap_or_else(|| panic!("no material {name}"));
        self.document.tree.iter().find(|n| n.mesh().is_some() && n.material == Some(key)).unwrap_or_else(|| panic!("no part wears {name}")).id
    }

    fn lamp(&mut self, change: impl Fn(&mut tequila_scene::lighting::LightSettings)) {
        let node = self.document.tree.iter().find(|n| n.kind.light().is_some()).expect("a lamp");
        let (id, mut settings) = (node.id, node.kind.light().expect("a lamp").clone());
        change(&mut settings);
        self.apply(Command::SetLight { node: id, settings: Box::new(settings) });
    }
}

/// An edit, what it is, and whether the renderer takes it at once.
type Edit = (&'static str, bool, fn(&mut Work));

/// `name` of the parity set worked on by `edits` in turn, the renderer going
/// through them all; after each its picture against a new renderer's.
fn through(name: &str, edits: &[Edit]) {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let set = parity::scene(name).expect("the parity set has it");
    let dir = std::env::temp_dir().join(format!("tequila-edits-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let cache = KernelCache::new(&dir, &gpu.info);
    let mut work = Work { document: set.document(), bus: CommandBus::new(), meshes: set.cache(), environments: EnvironmentCache::new() };
    let settings = FrameSettings {
        camera: set.camera(&work.document),
        config: parity::config(&work.document),
        scene_seed: set.seed,
        reject_fireflies: true,
        clamp_direct: None,
        clamp_indirect: None,
    };
    let picture = |renderer: &GpuRenderer| {
        let mut framebuffer = Framebuffer::new(set.width, set.height);
        renderer.render_pass(&mut framebuffer, &settings, SAMPLES);
        framebuffer
    };
    let mut renderer = GpuRenderer::with_cache(gpu.clone(), &work.scene(), &cache);
    renderer.wait_for_aside();
    let mut last = picture(&renderer);
    let mut wrong = Vec::new();
    for (what, at_once, edit) in edits {
        edit(&mut work);
        let scene = work.scene();
        let begun = std::time::Instant::now();
        let took_at_once;
        renderer = match renderer.edited(&scene, &cache) {
            Ok(edited) => {
                took_at_once = true;
                edited
            }
            Err(before) => {
                took_at_once = false;
                GpuRenderer::after(before, gpu.clone(), &scene, &cache)
            }
        };
        let took = begun.elapsed().as_secs_f64() * 1000.0;
        let edited = picture(&renderer);
        renderer.wait_for_aside();
        let taken_up = picture(&renderer);
        let fresh = picture(&GpuRenderer::with_cache(gpu.clone(), &scene, &cache));
        let apart = |a: &Framebuffer, b: &Framebuffer| a.pixels().iter().zip(b.pixels()).filter(|(a, b)| bits(a) != bits(b)).count();
        eprintln!(
            "{name}, {what}: {} in {took:.1} ms ({}); {} pixels from a new renderer's picture, {} once its kernel is taken up; {} changed by the edit",
            if took_at_once { "at once" } else { "set up again" },
            renderer.kernel_now().names(),
            apart(&edited, &fresh),
            apart(&taken_up, &fresh),
            apart(&fresh, &last),
        );
        if apart(&edited, &fresh) != 0 || apart(&taken_up, &fresh) != 0 {
            wrong.push(format!("{what}: another picture than a new renderer's"));
        }
        if took_at_once != *at_once {
            wrong.push(format!("{what}: {}", if *at_once { "not taken at once" } else { "taken at once, where something new was to be uploaded or built" }));
        }
        if (*what != "nothing") != (apart(&fresh, &last) != 0) {
            wrong.push(format!("{what}: the picture {}", if *what == "nothing" { "changed" } else { "did not change, so the edit tests nothing" }));
        }
        last = fresh;
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(wrong.is_empty(), "{name}: {}", wrong.join("; "));
}

/// The studio floor under lamps, a glowing panel over it: colours, places,
/// the sky and the lamps at once; a part hidden, a kernel not built yet and
/// a new sky set up again, with all the rest taken over.
#[test]
fn an_edited_scene_is_the_picture_made_for_it() {
    through(
        "shadowless_parts",
        &[
            ("nothing", true, |_| {}),
            ("a colour", true, |w| w.material("Body", |m| m.base_color = Spectrum { r: 0.7, g: 0.3, b: 0.1 })),
            ("a part moved", true, |w| {
                let part = w.part("Bezel");
                let moved = Transform::translation(vec3(0.03, 0.05, 0.0)) * w.document.tree.get(part).expect("the part").transform;
                w.apply(Command::set_transform(part, moved));
            }),
            ("the sky turned", true, |w| w.document.environment.rotation += 0.8),
            ("the sky dimmed", true, |w| w.document.environment.brightness *= 0.4),
            ("a lamp brighter", true, |w| w.lamp(|l| l.intensity = tequila_scene::lighting::Intensity::Lumens(900.0))),
            ("a background colour", false, |w| {
                w.document.environment.background = BackgroundMode::Color;
                w.document.environment.background_color = Spectrum { r: 0.1, g: 0.3, b: 0.2 };
            }),
            ("another background colour", true, |w| w.document.environment.background_color = Spectrum { r: 0.4, g: 0.1, b: 0.2 }),
            ("the background put back", true, |w| w.document.environment.background = BackgroundMode::Environment),
            ("a part hidden", false, |w| {
                let part = w.part("Bezel");
                w.apply(Command::set_visibility(part, false));
            }),
            ("the part shown", false, |w| {
                let part = w.part("Bezel");
                w.apply(Command::set_visibility(part, true));
            }),
            ("a panel no longer glowing", true, |w| w.material("Glow Panel", |m| m.emission_luminance = 0.0)),
            ("the panel glowing again", true, |w| w.material("Glow Panel", |m| m.emission_luminance = 3.0)),
            ("another sky", false, |w| w.document.environment.contrast *= 1.5),
        ],
    );
}

/// Pictures on the parts, driving their colour and roughness: a colour and a
/// place at once, a picture changed for another set up again.
#[test]
fn a_picture_changed_is_the_one_drawn() {
    through(
        "textured_product",
        &[
            ("nothing", true, |_| {}),
            ("a colour", true, |w| w.material("Bezel", |m| m.base_color = Spectrum { r: 0.7, g: 0.3, b: 0.1 })),
            ("another picture", false, |w| {
                let checks = Image { width: 8, height: 8, channels: 3, color_space: ColorSpace::LinearSrgb, data: (0..64).flat_map(|i| if (i + i / 8) % 2 == 0 { [0.8, 0.2, 0.1] } else { [0.1, 0.3, 0.7] }).collect() };
                w.meshes.insert_texture(TextureId(1), Arc::new(Texture::from_linear(checks, MapRole::Color, Mapping::default())));
            }),
            ("a part moved", true, |w| {
                let part = w.part("Body");
                let moved = Transform::translation(vec3(0.03, 0.02, 0.0)) * w.document.tree.get(part).expect("the part").transform;
                w.apply(Command::set_transform(part, moved));
            }),
            ("a part added", false, |w| {
                let ball = tequila_scene::demo::uv_sphere(0.06, 32, 16);
                let red = tequila_scene::MaterialDefinition::new("Ball", tequila_materials::material_type::MaterialType::Diffuse, tequila_render_core::material::Material::diffuse(Spectrum { r: 0.8, g: 0.1, b: 0.1 }));
                w.apply(tequila_scene::demo::import_of(&w.document, vec![red], &[(ball, Transform::translation(vec3(0.3, 0.07, 0.9)), 0)]));
            }),
            ("a material reading the parts' curvature", false, |w| {
                w.graph("Bezel", |graph| {
                    let output = graph.output();
                    let curvature = graph.add_node(Node::new(NodeKind::Curvature { mode: CurvatureMode::Convex, radius: 0.02, contrast: 1.0 }));
                    graph.connect(curvature, output, Socket::Param(Param::SpecularRoughness));
                });
            }),
            ("a colour of the added part", true, |w| w.material("Ball", |m| m.base_color = Spectrum { r: 0.1, g: 0.7, b: 0.2 })),
        ],
    );
}

/// Glass and the liquid in it: tinted and turned at once; dispersing light
/// set up again, for the spectrum's tables and another kernel, and back.
#[test]
fn glass_edited_is_the_glass_drawn() {
    through(
        "liquid_in_glass",
        &[
            ("nothing", true, |_| {}),
            ("the sky turned", true, |w| w.document.environment.rotation += 0.8),
            ("a tint", true, |w| w.material("Liquid", |m| m.transmission_color = Spectrum { r: 0.3, g: 0.8, b: 0.4 })),
            ("glass that disperses", false, |w| w.material("Glass Shell", |m| m.transmission_dispersion_abbe = 20.0)),
            ("another tint", true, |w| w.material("Liquid", |m| m.transmission_color = Spectrum { r: 0.8, g: 0.3, b: 0.4 })),
            ("glass that does not", false, |w| w.material("Glass Shell", |m| m.transmission_dispersion_abbe = 0.0)),
        ],
    );
}
