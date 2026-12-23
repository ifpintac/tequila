//! Parts changed in a running Cycles session (`translate::Held`) - hidden and
//! shown, deleted and imported, given another material - against the same scene
//! translated whole: the same picture each time, with what a part leaves
//! elsewhere - its shadow on the floor, its reflection in another part, the
//! light it gave - gone with it and back with it.
//!
//! Skipped where Cycles is not installed (`TEQUILA_CYCLES`). On the processor
//! unless `TEQUILA_TEST_CYCLES_GPU` says there is a card to test with, or names
//! the kind to test ("CUDA", "OPTIX"): a card hides a part its own way (OptiX
//! and MetalRT each build their own list of objects), so a change to how is
//! worth a run on one.

use std::sync::Arc;
use std::time::{Duration, Instant};
use tequila_core::math::{vec3, Transform, Vec3};
use tequila_core::spectrum::Spectrum;
use tequila_materials::material_type::MaterialType;
use tequila_materials::openpbr::Material;
use tequila_render_core::camera::Camera;
use tequila_render_core::scene::SceneSnapshot;
use tequila_render_cycles::{translate, FrameBuffers, Session};
use tequila_scene::command::Command;
use tequila_scene::demo::{document_of, studio_environment, uv_sphere};
use tequila_scene::material::MaterialDefinition;
use tequila_scene::snapshot::{snapshot, MeshCache};
use tequila_scene::tree::NodeId;
use tequila_scene::{CommandBus, SceneDocument};

const WIDTH: usize = 160;
const HEIGHT: usize = 90;
const SAMPLES: u32 = 32;

/// The parts, by their place in the document.
const BODY: usize = 0;
const MIRROR: usize = 1;
const LAMP: usize = 2;
const GLASS: usize = 3;
const FAR: usize = 4;

/// A plastic ball, a polished one, a glowing one, one of tinted glass and one
/// far off to the side, which the floor is fitted around; the far one wears
/// the first one's plastic.
fn document() -> SceneDocument {
    let named = |name: &str, kind, material| MaterialDefinition::new(name, kind, material);
    let glass = Material {
        transmission_weight: 1.0,
        transmission_color: Spectrum { r: 0.2, g: 0.7, b: 0.4 },
        transmission_depth: 0.3,
        ..Material::plastic(Spectrum::ONE, 0.0)
    };
    let materials = vec![
        named("Red plastic", MaterialType::Plastic, Material::plastic(Spectrum { r: 0.7, g: 0.08, b: 0.05 }, 0.3)),
        named("Gold", MaterialType::Metal, Material::metal(tequila_materials::fresnel::metals::GOLD, 0.05)),
        named("Glow", MaterialType::Emissive, Material::emissive(Spectrum { r: 0.4, g: 0.6, b: 1.0 }, 12.0)),
        named("Green glass", MaterialType::Glass, glass),
    ];
    let ball = |radius: f32, x: f32, z: f32, material: usize| (uv_sphere(radius, 48, 24), Transform::translation(vec3(x, radius, z)), material);
    let mut document = document_of(materials, &[ball(0.5, 0.0, 0.0, 0), ball(0.5, 1.1, 0.0, 1), ball(0.2, 0.5, 0.9, 2), ball(0.4, -1.1, 0.4, 3), ball(0.3, 3.2, -1.4, 0)]);
    document.environment.ground.reflections = 0.4;
    document.environment.ground.reflection_length = 0.5;
    document
}

fn device() -> String {
    match std::env::var("TEQUILA_TEST_CYCLES_GPU") {
        // CUDA stands in for OptiX while its programs are built, on the same
        // card, and hides a part its own way.
        Ok(kind) if ["CUDA", "OPTIX", "HIP", "METAL"].contains(&kind.as_str()) => kind,
        Ok(_) => tequila_render_cycles::best_gpu().expect("a graphics card").to_string(),
        Err(_) => "CPU".to_string(),
    }
}

fn view() -> translate::View {
    translate::View {
        camera: Camera::look_at(vec3(0.6, 1.6, 4.6), vec3(0.4, 0.3, 0.0), Vec3::Y),
        width: WIDTH,
        height: HEIGHT,
        transparent: false,
        ground_illumination: false,
        light_materials: true,
        light_groups: false,
        shadow_glass: lighting().shadow_glass(),
        manifold_caustics: false,
    }
}

fn lighting() -> tequila_render_core::settings::IntegratorConfig {
    tequila_render_core::settings::IntegratorConfig::product()
}

/// A live session and what it holds, as the Rendered view keeps them.
struct Live {
    session: Session,
    images: translate::Images,
    held: translate::Held,
    seen: u64,
}

impl Live {
    fn new() -> Live {
        Live { session: Session::live(&device(), 0, None).expect("a live session"), images: Default::default(), held: Default::default(), seen: 0 }
    }

    /// `scene` translated whole, and its picture.
    fn translated(&mut self, scene: &SceneSnapshot) -> FrameBuffers {
        self.session.begin_edit();
        self.session.clear_scene();
        let made = translate::build_with(&mut self.session, scene, &view(), &mut self.images).expect("the scene translates");
        translate::keep_raytrace_kernels(&mut self.session).expect("the kernels are kept");
        translate::configure(&mut self.session, &translate::Quality::with_lighting(true, false, None, &lighting())).expect("the settings take");
        self.held = translate::Held::of(scene, made.objects, made.meshes, made.shaders);
        self.picture()
    }

    /// `new` reached from `old` in place, and its picture; `None` where it
    /// has to be translated.
    fn rearranged(&mut self, old: &SceneSnapshot, new: &SceneSnapshot) -> Option<FrameBuffers> {
        let plan = self.held.plan(old, new)?;
        self.session.begin_edit();
        let done = self.held.rearrange(&mut self.session, old, new, &plan, &mut self.images, &view());
        assert_eq!(done, Ok(true), "the plan could not be carried out");
        Some(self.picture())
    }

    fn picture(&mut self) -> FrameBuffers {
        self.session.end_edit(WIDTH, HEIGHT, SAMPLES);
        let (mut frame, mut shown) = (FrameBuffers::default(), false);
        // Long enough for a card's kernels, built the first time it is used.
        let deadline = Instant::now() + Duration::from_secs(900);
        loop {
            // Done, and nothing newer than a picture already taken: what a
            // frame says of its samples is only about right, and until the
            // first one the session may still say the last render is done.
            let done = self.session.status().expect("Cycles renders").starts_with("Rendering Done");
            if self.session.latest_frame(&mut frame, (WIDTH, HEIGHT), &mut self.seen).is_some() {
                shown = true;
            } else if done && shown {
                return frame;
            }
            assert!(Instant::now() < deadline, "Cycles never finished the picture");
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// How far apart two pictures are: the mean over the pixels, and how many
/// show another object.
fn apart(a: &FrameBuffers, b: &FrameBuffers) -> (f64, usize) {
    let sum: f64 = a.rgba.iter().zip(&b.rgba).map(|(a, b)| f64::from((a - b).abs())).sum();
    (sum / a.rgba.len() as f64, a.object.iter().zip(&b.object).filter(|(a, b)| a.round() != b.round()).count())
}

/// A document edited step by step, and its scenes as the application makes
/// them: one cache, so an unchanged mesh is the same mesh.
struct Edited {
    document: SceneDocument,
    bus: CommandBus,
    cache: MeshCache,
    environment: Arc<tequila_render_core::environment::Environment>,
    parts: Vec<NodeId>,
}

impl Edited {
    fn new(document: SceneDocument) -> Edited {
        let parts = document.tree.iter().filter(|n| n.mesh().is_some()).map(|n| n.id).collect();
        Edited { document, bus: CommandBus::new(), cache: MeshCache::new(), environment: Arc::new(studio_environment()), parts }
    }

    fn scene(&mut self) -> SceneSnapshot {
        self.cache.refit();
        snapshot(&self.document, self.environment.clone(), &mut self.cache).0
    }

    fn see(&mut self, parts: &[usize], shown: bool) {
        let command = Command::set_visibility_of(parts.iter().map(|&i| self.parts[i]), shown);
        self.run(command);
    }

    fn run(&mut self, command: Command) {
        self.bus.apply(&mut self.document, command).expect("the edit");
    }

    fn undo(&mut self) {
        assert!(self.bus.undo(&mut self.document).expect("undone").is_some());
    }

    fn redo(&mut self) {
        assert!(self.bus.redo(&mut self.document).expect("done again").is_some());
    }

    fn material_of(&self, part: usize) -> tequila_scene::tree::MaterialKey {
        self.document.tree.get(self.parts[part]).and_then(|n| n.material).expect("a material")
    }

    /// A ball imported, in a material that comes with it.
    fn import(&mut self, material: MaterialDefinition, radius: f32, x: f32, z: f32) {
        let ball = (uv_sphere(radius, 48, 24), Transform::translation(vec3(x, radius, z)), 0);
        let import = tequila_scene::demo::import_of(&self.document, vec![material], &[ball]);
        self.run(import);
    }
}

type Step = (&'static str, fn(&mut Edited));

/// Take each step in place in one session, and whole in another, and compare
/// the pictures.
fn walk(edited: &mut Edited, steps: &[Step]) {
    let (mut live, mut whole) = (Live::new(), Live::new());
    let mut old = edited.scene();
    let first = live.translated(&old);
    let again = whole.translated(&old);
    // What two sessions differ by anyway, on a card whose sums are not in
    // the same order twice.
    let (noise, _) = apart(&first, &again);
    eprintln!("on {}: two translations of one scene differ by {noise:.2e}", device());
    let most = 1e-5 + noise * 2.0;
    for (what, step) in steps {
        step(edited);
        let new = edited.scene();
        let before = whole.translated(&old);
        let after = whole.translated(&new);
        let (changed, _) = apart(&before, &after);
        assert!(changed > most * 5.0, "{what}: the step changes nothing in the picture, so this proves nothing ({changed:.2e})");
        let in_place = live.rearranged(&old, &new).unwrap_or_else(|| panic!("{what}: the whole scene would be translated again"));
        let (off, objects) = apart(&in_place, &after);
        eprintln!("{what}: the picture changed by {changed:.2e}, and in place is {off:.2e} off, {objects} pixels of another object");
        assert!(off <= most, "{what}: in place the picture is not the translated one ({off:.2e} off, {objects} pixels of another object)");
        assert!(objects <= WIDTH * HEIGHT / 1000, "{what}: {objects} pixels say they show another object");
        old = new;
    }
}

#[test]
fn a_part_hidden_or_shown_in_place_gives_the_picture_a_translation_does() {
    if let Err(why) = tequila_render_cycles::available() {
        eprintln!("skipped: {why}");
        return;
    }
    let mut edited = Edited::new(document());
    // A lamp the camera sees, over the parts and turned down on them.
    let lamp = tequila_scene::lighting::LightSettings {
        intensity: tequila_scene::lighting::Intensity::Lumens(4000.0),
        visibility: tequila_render_core::light::Visibility { camera: true, ..Default::default() },
        ..Default::default()
    };
    edited.bus.apply(&mut edited.document, Command::AddLight { parent: None, name: "Lamp".into(), settings: Box::new(lamp) }).expect("a lamp");
    let light = edited.document.tree.iter().find(|n| n.light().is_some()).expect("the lamp").id;
    let above = Transform::from_matrix(tequila_core::math::Mat4::translation(vec3(-0.6, 2.6, 0.4)) * tequila_core::math::Mat4::rotation(Vec3::X, -1.4)).expect("a place");
    edited.bus.apply(&mut edited.document, Command::set_transform(light, above)).expect("the lamp hung");

    walk(&mut edited, &[
        ("the mirror hidden", |e| e.see(&[MIRROR], false)),
        ("the glowing part hidden", |e| e.see(&[LAMP], false)),
        ("the glass hidden", |e| e.see(&[GLASS], false)),
        ("that undone", |e| e.undo()),
        ("the far part hidden, the floor fitted again", |e| e.see(&[FAR], false)),
        ("the body hidden, its plastic worn by nothing", |e| e.see(&[BODY], false)),
        ("the glowing part shown", |e| e.see(&[LAMP], true)),
        ("the body and the far part shown", |e| e.see(&[BODY, FAR], true)),
        ("that undone", |e| e.undo()),
        ("and done again", |e| e.redo()),
        ("the glass hidden and the mirror still", |e| e.see(&[GLASS], false)),
        ("both shown", |e| e.see(&[GLASS, MIRROR], true)),
        ("all but the body hidden", |e| e.see(&[MIRROR, LAMP, GLASS, FAR], false)),
    ]);
}

#[test]
fn a_part_imported_deleted_or_in_another_material_in_place_gives_the_picture_a_translation_does() {
    if let Err(why) = tequila_render_cycles::available() {
        eprintln!("skipped: {why}");
        return;
    }
    let mut edited = Edited::new(document());
    walk(&mut edited, &[
        ("the mirror deleted", |e| e.run(Command::DeleteNodes { nodes: vec![e.parts[MIRROR]] })),
        ("that undone", |e| e.undo()),
        ("the glass and the glowing part deleted", |e| e.run(Command::DeleteNodes { nodes: vec![e.parts[GLASS], e.parts[LAMP]] })),
        ("that undone", |e| e.undo()),
        ("a part imported with its own material", |e| {
            e.import(MaterialDefinition::new("Blue plastic", MaterialType::Plastic, Material::plastic(Spectrum { r: 0.05, g: 0.1, b: 0.7 }, 0.2)), 0.3, -0.3, 1.2)
        }),
        ("that undone", |e| e.undo()),
        ("and done again", |e| e.redo()),
        ("a glass part imported", |e| {
            e.import(MaterialDefinition::new("Clear", MaterialType::Glass, Material { transmission_weight: 1.0, transmission_depth: 0.4, transmission_color: Spectrum { r: 0.9, g: 0.6, b: 0.2 }, ..Material::plastic(Spectrum::ONE, 0.0) }), 0.25, 1.2, 1.2)
        }),
        ("the body in the mirror's gold", |e| e.run(Command::AssignMaterial { nodes: vec![e.parts[BODY]], material: e.material_of(MIRROR) })),
        ("that undone", |e| e.undo()),
        ("the mirror in the glass's glass", |e| e.run(Command::AssignMaterial { nodes: vec![e.parts[MIRROR]], material: e.material_of(GLASS) })),
        ("a copy of the glass's material on the far part", |e| e.run(Command::PasteMaterial { material: e.material_of(GLASS), nodes: vec![e.parts[FAR]] })),
        ("the body moved as the glass is hidden", |e| {
            e.run(Command::set_transform(e.parts[BODY], Transform::translation(vec3(-0.1, 0.9, -0.3))));
            e.see(&[GLASS], false);
        }),
        ("a part that casts no shadow", |e| {
            e.run(Command::SetRays { states: vec![(e.parts[BODY], tequila_scene::tree::Rays { shadow: false, ..Default::default() })] })
        }),
        ("a glowing part imported", |e| {
            e.import(MaterialDefinition::new("Orange glow", MaterialType::Emissive, Material::emissive(Spectrum { r: 1.0, g: 0.5, b: 0.1 }, 9.0)), 0.15, 0.2, 1.6)
        }),
    ]);
}

/// The same over a walk of edits in no order anyone thought of, several of
/// them often in one step, as they are when Cycles is busy: whatever came
/// before, the picture is the translated scene's. `TEQUILA_WALK` sets how
/// many steps, and `TEQUILA_WALK_SEED` which.
#[test]
fn a_walk_of_edits_in_place_stays_the_scene_it_should_be() {
    if let Err(why) = tequila_render_cycles::available() {
        eprintln!("skipped: {why}");
        return;
    }
    let set = |name: &str, otherwise: u64| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(otherwise);
    let (steps, mut state) = (set("TEQUILA_WALK", 30), set("TEQUILA_WALK_SEED", 7).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    // xorshift: the same walk every time.
    let mut any = move |below: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 33) as usize % below
    };
    let mut edited = Edited::new(document());
    let (mut live, mut whole) = (Live::new(), Live::new());
    let mut old = edited.scene();
    let (first, again) = (live.translated(&old), whole.translated(&old));
    // Cycles picks lights in the order it was given them, so a glowing part
    // made again is drawn with other noise: that one is left as it is.
    let most = 1e-5 + apart(&first, &again).0 * 2.0;
    let glowing = edited.parts[LAMP];
    let (mut in_place, mut translated, mut unchanged) = (0, 0, 0);
    for step in 0..steps {
        let mut said = Vec::new();
        for _ in 0..1 + any(3) {
            let parts: Vec<NodeId> = edited.document.tree.iter().filter(|n| n.mesh().is_some() && n.id != glowing).map(|n| n.id).collect();
            let materials: Vec<_> = parts.iter().filter_map(|id| edited.document.tree.get(*id)?.material).collect();
            let part = parts.get(any(parts.len().max(1))).copied();
            let place = |any: &mut dyn FnMut(usize) -> usize| (any(400) as f32 / 100.0 - 1.5, any(250) as f32 / 100.0 - 1.0);
            match (any(9), part) {
                (0, _) if parts.len() < 9 => {
                    let ((x, z), tint) = (place(&mut any), any(3));
                    let colour = Spectrum { r: [0.1, 0.8, 0.3][tint], g: 0.4, b: [0.8, 0.1, 0.3][tint] };
                    let glass = Material { transmission_weight: 1.0, transmission_depth: 0.4, transmission_color: colour, ..Material::plastic(Spectrum::ONE, 0.0) };
                    let new = if any(3) == 0 { MaterialDefinition::new("Glass", MaterialType::Glass, glass) } else { MaterialDefinition::new("New", MaterialType::Plastic, Material::plastic(colour, 0.2)) };
                    edited.import(new, 0.2, x, z);
                    said.push("import");
                }
                (1, Some(part)) if parts.len() > 2 => {
                    edited.run(Command::DeleteNodes { nodes: vec![part] });
                    said.push("delete");
                }
                (2, Some(part)) if !materials.is_empty() => {
                    edited.run(Command::AssignMaterial { nodes: vec![part], material: materials[any(materials.len())] });
                    said.push("assign");
                }
                (3 | 4, Some(part)) => {
                    let shown = any(2) == 0;
                    edited.run(Command::set_visibility_of([part], shown));
                    said.push(if shown { "show" } else { "hide" });
                }
                (5, Some(part)) => {
                    let (x, z) = place(&mut any);
                    edited.run(Command::set_transform(part, Transform::translation(vec3(x, 0.4, z))));
                    said.push("move");
                }
                (6 | 7, _) => {
                    if edited.bus.undo(&mut edited.document).expect("undone").is_some() {
                        said.push("undo");
                    }
                }
                _ => {
                    if edited.bus.redo(&mut edited.document).expect("done again").is_some() {
                        said.push("redo");
                    }
                }
            }
        }
        let new = edited.scene();
        let after = whole.translated(&new);
        // As the view goes about it: moved, in place, or whole.
        let picture = if translate::only_moved(&old, &new) {
            unchanged += 1;
            live.session.begin_edit();
            translate::move_objects(&mut live.session, &new, &live.held.objects).expect("moved");
            live.picture()
        } else if let Some(picture) = live.rearranged(&old, &new) {
            in_place += 1;
            picture
        } else {
            translated += 1;
            live.translated(&new)
        };
        let (off, objects) = apart(&picture, &after);
        assert!(off <= most && objects <= WIDTH * HEIGHT / 1000, "step {step}, {said:?}: {off:.2e} off the translated scene, {objects} pixels of another object");
        old = new;
    }
    eprintln!("on {}: {in_place} steps in place, {unchanged} only moved, {translated} translated whole", device());
    assert!(in_place > translated, "most steps translated the whole scene, so this proves little");
}
