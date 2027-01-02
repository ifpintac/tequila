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
use tequila_core::math::{vec2, vec3, Transform, Vec3};
use tequila_core::spectrum::Spectrum;
use tequila_materials::material_type::MaterialType;
use tequila_materials::openpbr::Material;
use tequila_render_core::camera::Camera;
use tequila_render_core::environment::Background;
use tequila_render_core::integrator::floor_light::{FloorLight, Patch};
use tequila_render_core::scene::SceneSnapshot;
use tequila_render_cycles::{translate, FrameBuffers, Session};
use tequila_scene::command::Command;
use tequila_scene::demo::{document_of, studio_environment, uv_sphere};
use tequila_scene::lighting::{Intensity, LightSettings, LightShape};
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
        bounces: Default::default(),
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
    view: translate::View,
    seen: u64,
    /// The light its glass and metal throw on the floor, where the view tells
    /// the floor of any; laid as a finished render lays it, or as the view.
    thrown: Option<FloorLight>,
    finished: bool,
}

/// Light thrown on the floor beside the parts, another for each `which`: what
/// it is to be is not asked here, only that it is the same in place.
fn thrown(which: usize) -> FloorLight {
    let (width, height) = (48, 40);
    let at = which as f32 * 0.21;
    let mut light = Vec::new();
    for row in 0..height {
        for column in 0..width {
            let (u, v) = ((column as f32 + 0.5) / width as f32, (row as f32 + 0.5) / height as f32);
            let there = (16.0 * u * (1.0 - u) * v * (1.0 - v)).min(1.0);
            light.extend([there * 3.0 * u, there * 2.0 * v, there * (1.0 + at)]);
        }
    }
    let low = vec2(-1.6 + at, 0.1);
    FloorLight { patches: vec![Patch { low, high: low + vec2(2.2, 1.7), width, height, light }] }
}

impl Live {
    fn new() -> Live {
        Live { session: Session::live(&device(), 0, None).expect("a live session"), images: Default::default(), held: Default::default(), view: view(), seen: 0, thrown: None, finished: false }
    }

    /// One whose floor is told of the light thrown on it.
    fn with_light(finished: bool) -> Live {
        let mut live = Live { thrown: Some(thrown(0)), finished, ..Live::new() };
        live.view.shadow_glass = tequila_render_core::settings::ShadowGlass::Solid;
        live
    }

    /// The light thrown on the floor of `scene`, laid in place.
    fn lay(&mut self, scene: &SceneSnapshot) {
        if let Some(light) = &self.thrown {
            let light = Arc::new(translate::Thrown::of(light));
            assert_eq!(self.held.lay_floor_light(&mut self.session, scene, &mut self.images, &self.view, light), Ok(true), "the light could not be laid");
        }
    }

    /// `scene` translated whole, and its picture.
    fn translated(&mut self, scene: &SceneSnapshot) -> FrameBuffers {
        self.session.begin_edit();
        self.session.clear_scene();
        let made = translate::build_with(&mut self.session, scene, &self.view, &mut self.images).expect("the scene translates");
        translate::keep_raytrace_kernels(&mut self.session).expect("the kernels are kept");
        self.stop_early(true);
        self.held = translate::Held::of(scene, &made);
        match self.thrown.as_ref().filter(|_| self.finished) {
            Some(light) => translate::lay_floor_light(&mut self.session, scene, &self.view, &mut self.images, light).expect("the light is laid"),
            None => self.lay(scene),
        }
        self.picture()
    }

    /// `new` reached from `old` in place, and its picture; `None` where it
    /// has to be translated. With `light`, another is thrown on the floor.
    fn rearranged(&mut self, old: &SceneSnapshot, new: &SceneSnapshot, light: Option<&FloorLight>) -> Option<FrameBuffers> {
        let plan = self.held.plan(old, new)?;
        self.session.begin_edit();
        let done = self.held.rearrange(&mut self.session, old, new, &plan, &mut self.images, &self.view);
        assert_eq!(done, Ok(true), "the plan could not be carried out");
        if let Some(light) = light {
            self.thrown = Some(light.clone());
            self.lay(new);
        }
        Some(self.picture())
    }

    fn picture(&mut self) -> FrameBuffers {
        self.picture_of(SAMPLES)
    }

    /// The scene as it is, with this many samples in every pixel.
    fn again(&mut self, samples: u32) -> FrameBuffers {
        self.session.begin_edit();
        self.stop_early(false);
        let picture = self.picture_of(samples);
        self.session.begin_edit();
        self.stop_early(true);
        self.picture();
        picture
    }

    /// Whether Cycles leaves a pixel once it looks clean, as in the view.
    fn stop_early(&mut self, stop: bool) {
        translate::configure(&mut self.session, &translate::Quality::with_lighting(stop, false, None, &lighting())).expect("the settings take");
    }

    fn picture_of(&mut self, samples: u32) -> FrameBuffers {
        self.session.end_edit(WIDTH, HEIGHT, samples);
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

/// How far apart two pictures look: a sun mirrored in a ball is 30,000 times
/// as bright as white, and what its edge differs by would be all there is.
fn seen_apart(a: &FrameBuffers, b: &FrameBuffers) -> f64 {
    let seen = |v: f32| f64::from(v / (1.0 + v.max(0.0)));
    a.rgba.iter().zip(&b.rgba).map(|(&a, &b)| (seen(a) - seen(b)).abs()).sum::<f64>() / a.rgba.len() as f64
}

/// A document edited step by step, and its scenes as the application makes
/// them: one cache, so an unchanged mesh is the same mesh.
struct Edited {
    document: SceneDocument,
    bus: CommandBus,
    cache: MeshCache,
    environment: Arc<tequila_render_core::environment::Environment>,
    /// What is behind the scene, which the application gives a snapshot.
    background: Background,
    parts: Vec<NodeId>,
}

impl Edited {
    fn new(document: SceneDocument) -> Edited {
        let parts = document.tree.iter().filter(|n| n.mesh().is_some()).map(|n| n.id).collect();
        Edited { document, bus: CommandBus::new(), cache: MeshCache::new(), environment: Arc::new(studio_environment()), background: Background::Environment, parts }
    }

    fn scene(&mut self) -> SceneSnapshot {
        self.cache.refit();
        let mut scene = snapshot(&self.document, self.environment.clone(), &mut self.cache).0;
        scene.background = self.background.clone();
        scene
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

    fn lamps(&self) -> Vec<NodeId> {
        self.document.tree.iter().filter(|n| n.light().is_some()).map(|n| n.id).collect()
    }

    /// A lamp above the parts, aimed down at them.
    fn lamp(&mut self, shape: LightShape, lumens: f32, change: fn(&mut LightSettings)) {
        let intensity = if matches!(shape, LightShape::Sun { .. }) { Intensity::Lux(lumens) } else { Intensity::Lumens(lumens) };
        let mut settings = LightSettings { shape, intensity, ..Default::default() };
        change(&mut settings);
        self.run(Command::AddLight { parent: None, name: "Lamp".into(), settings: Box::new(settings) });
        let last = self.lamps().len() - 1;
        self.move_lamp(last, vec3(1.0 - last as f32 * 0.7, 2.2, 0.6));
    }

    fn move_lamp(&mut self, lamp: usize, to: Vec3) {
        let id = self.lamps()[lamp];
        // Turned down on the parts: a panel shines along its +Z, any other
        // lamp along its -Z.
        let panel = matches!(self.document.tree.get(id).and_then(|n| n.light()).expect("a lamp").shape, LightShape::Area { .. });
        let turn = if panel { 1.2 } else { -1.2 };
        let place = tequila_core::math::Mat4::translation(to) * tequila_core::math::Mat4::rotation(Vec3::X, turn);
        self.run(Command::set_transform(id, Transform::from_matrix(place).expect("it inverts")));
    }

    fn change_lamp(&mut self, lamp: usize, change: fn(&mut LightSettings)) {
        let id = self.lamps()[lamp];
        let mut settings = self.document.tree.get(id).and_then(|n| n.light()).expect("a lamp").clone();
        change(&mut settings);
        self.run(Command::SetLight { node: id, settings: Box::new(settings) });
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

/// Whether two pictures that are not the same differ in their grain alone, or
/// in what rounding does under a lamp: a floor fitted again is the one sent
/// scaled, its points a millionth of a metre from a new one's, and one sample
/// in 25,000 falls on the other side of a shadow's edge. Too few to a pixel
/// to average out, they are 3e-6 of the picture whatever the samples.
fn only_grain(live: &mut Live, whole: &mut Live, in_place: &FrameBuffers, after: &FrameBuffers, may: bool) -> Result<(), String> {
    if !may {
        return Err("there is no lamp to give it another grain".into());
    }
    let few = seen_apart(in_place, after);
    let mut many = few;
    // The second only where the first has not settled it: a sun's edge in a
    // mirror is slow to.
    for samples in [SAMPLES * 32, SAMPLES * 256] {
        many = seen_apart(&live.again(samples), &whole.again(samples));
        eprintln!("  another grain: {few:.2e} apart to the eye at {SAMPLES} samples, {many:.2e} at {samples}");
        if many <= 1e-5 || many * 4.0 <= few {
            return Ok(());
        }
    }
    Err(format!("no nearer with more samples: {few:.2e} apart to the eye, then {many:.2e}"))
}

type Step = (&'static str, fn(&mut Edited));

/// Take each step in place in one session, and whole in another, and compare
/// the pictures.
///
/// Cycles chooses among the lamps by their order, and a lamp added in place
/// comes after the world's light and any lamp there was, where a translation
/// has them as the document does: the same picture in another grain. So where
/// two are not the same, they must come together as samples are added, which
/// a picture that is wrong does not.
fn walk(edited: &mut Edited, steps: &[Step]) {
    walk_in((Live::new(), Live::new()), edited, steps)
}

/// [`walk`], in these sessions: every other step another light is thrown on
/// the floor, where it is told of any.
fn walk_in((mut live, mut whole): (Live, Live), edited: &mut Edited, steps: &[Step]) {
    let mut old = edited.scene();
    let first = live.translated(&old);
    let again = whole.translated(&old);
    // What two sessions differ by anyway, on a card whose sums are not in
    // the same order twice.
    let (noise, _) = apart(&first, &again);
    eprintln!("on {}: two translations of one scene differ by {noise:.2e}", device());
    let most = 1e-5 + noise * 2.0;
    let mut wrong = Vec::new();
    for (index, (what, step)) in steps.iter().enumerate() {
        step(edited);
        let new = edited.scene();
        let before = whole.translated(&old);
        let light = whole.thrown.is_some().then(|| thrown(index / 2 + 1)).filter(|_| index % 2 == 1);
        whole.thrown = light.clone().or(whole.thrown);
        let after = whole.translated(&new);
        let (changed, _) = apart(&before, &after);
        assert!(changed > most * 5.0, "{what}: the step changes nothing in the picture, so this proves nothing ({changed:.2e})");
        let in_place = live.rearranged(&old, &new, light.as_ref()).unwrap_or_else(|| panic!("{what}: the whole scene would be translated again"));
        let (off, objects) = apart(&in_place, &after);
        eprintln!("{what}: the picture changed by {changed:.2e}, and in place is {off:.2e} off, {objects} pixels of another object");
        if objects > WIDTH * HEIGHT / 1000 {
            wrong.push(format!("{what}: {objects} pixels of another object"));
        }
        if off > most {
            if let Err(why) = only_grain(&mut live, &mut whole, &in_place, &after, !new.lights.lights().is_empty()) {
                wrong.push(format!("{what}: {off:.2e} off, and {why}"));
            }
        }
        old = new;
    }
    assert!(wrong.is_empty(), "in place the picture is not the translated one: {wrong:#?}");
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
    let above = Transform::from_matrix(tequila_core::math::Mat4::translation(vec3(-0.6, 2.6, 0.4)) * tequila_core::math::Mat4::rotation(Vec3::X, 1.4)).expect("a place");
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

/// Glass that spreads light into its colours (`translate::rainbow`), which
/// keeps something of its own on every clear part, moved, hidden, deleted
/// and joined by more; and with the first such glass, or without the last,
/// the scene is translated again, all clear glass being another.
#[test]
fn glass_that_spreads_colours_follows_edits_in_place() {
    if let Err(why) = tequila_render_cycles::available() {
        eprintln!("skipped: {why}");
        return;
    }
    let spreading = || Material {
        transmission_weight: 1.0,
        transmission_dispersion_abbe: 18.0,
        specular_ior: 1.7,
        ..Material::plastic(Spectrum::ONE, 0.0)
    };
    let mut edited = Edited::new(document());
    edited.import(MaterialDefinition::new("Prism", MaterialType::Glass, spreading()), 0.45, 0.2, 1.3);
    let prism = edited.document.tree.iter().filter(|n| n.mesh().is_some()).last().expect("the prism").id;
    edited.parts.push(prism);
    const PRISM: usize = 5;

    // In place, into a scene that spreads none, it cannot come.
    let mut live = Live::new();
    let (without, with) = (Edited::new(document()).scene(), edited.scene());
    assert!(!without.has_dispersion() && with.has_dispersion());
    live.translated(&without);
    assert!(live.rearranged(&without, &with, None).is_none(), "the first glass to spread light came in place");
    live.translated(&with);
    assert!(live.rearranged(&with, &without, None).is_none(), "the last went in place");

    walk(&mut edited, &[
        ("the plain glass hidden", |e| e.see(&[GLASS], false)),
        ("and shown", |e| e.see(&[GLASS], true)),
        ("the prism moved", |e| e.run(Command::set_transform(e.parts[PRISM], Transform::translation(vec3(-0.2, 0.5, 1.25))))),
        ("the plain glass moved", |e| e.run(Command::set_transform(e.parts[GLASS], Transform::translation(vec3(-1.3, 0.4, 0.9))))),
        ("another that spreads light imported", |e| {
            let glass = Material { transmission_weight: 1.0, transmission_dispersion_abbe: 25.0, ..Material::plastic(Spectrum::ONE, 0.0) };
            e.import(MaterialDefinition::new("Flint", MaterialType::Glass, glass), 0.25, 1.2, 1.2)
        }),
        ("the first deleted", |e| e.run(Command::DeleteNodes { nodes: vec![e.parts[PRISM]] })),
        ("that undone", |e| e.undo()),
        ("the mirror in the plain glass", |e| e.run(Command::AssignMaterial { nodes: vec![e.parts[MIRROR]], material: e.material_of(GLASS) })),
        ("that undone", |e| e.undo()),
        ("the body hidden, seen through both", |e| e.see(&[BODY], false)),
    ]);
}

/// Lamps of each kind added, changed and taken away, and the environment.
#[test]
fn a_lamp_or_the_environment_changed_in_place_gives_the_picture_a_translation_does() {
    if let Err(why) = tequila_render_cycles::available() {
        eprintln!("skipped: {why}");
        return;
    }
    let mut edited = Edited::new(document());
    walk(&mut edited, &[
        ("a softbox added", |e| e.lamp(LightShape::Area { width: 1.0, height: 0.6, disc: false, two_sided: false }, 900.0, |_| {})),
        ("it moved", |e| e.move_lamp(0, vec3(-1.4, 1.6, 1.0))),
        ("it dimmed", |e| e.change_lamp(0, |s| s.intensity = Intensity::Lumens(200.0))),
        ("it coloured, faded and gridded", |e| {
            e.change_lamp(0, |s| (s.intensity, s.color, s.fade, s.edge_falloff, s.spread_degrees) = (Intensity::Lumens(1500.0), Spectrum { r: 1.0, g: 0.4, b: 0.1 }, 0.8, 0.5, 90.0))
        }),
        ("its fade the other way", |e| e.change_lamp(0, |s| s.fade = -0.8)),
        ("it seen by the camera", |e| e.change_lamp(0, |s| (s.visibility.camera, s.spread_degrees) = (true, 180.0))),
        ("it moved, seen by the camera", |e| e.move_lamp(0, vec3(-0.9, 1.3, 0.4))),
        ("a part hidden and it shining both ways", |e| {
            e.see(&[MIRROR], false);
            e.change_lamp(0, |s| s.shape = LightShape::Area { width: 0.8, height: 0.8, disc: true, two_sided: true });
        }),
        ("that undone", |e| {
            e.undo();
            e.undo();
        }),
        ("a spot", |e| e.lamp(LightShape::Spot { inner_degrees: 20.0, outer_degrees: 40.0, falloff: 1.0 }, 900.0, |_| {})),
        ("a point", |e| e.lamp(LightShape::Point { radius: 0.1 }, 300.0, |s| s.visibility.shadow = false)),
        ("the softbox deleted", |e| {
            let id = e.lamps()[0];
            e.run(Command::DeleteNodes { nodes: vec![id] })
        }),
        ("that undone", |e| e.undo()),
        ("the lamps hidden", |e| {
            let lamps = e.lamps();
            e.run(Command::set_visibility_of(lamps, false))
        }),
        ("that undone", |e| e.undo()),
        ("the environment turned", |e| Arc::make_mut(&mut e.environment).set_rotation_y(2.0)),
        ("the environment brighter", |e| {
            let more = e.environment.intensity() * 2.0;
            Arc::make_mut(&mut e.environment).set_intensity(more)
        }),
        ("another environment, and a part imported", |e| {
            e.environment = Arc::new(tequila_render_core::environment::Environment::uniform(Spectrum { r: 0.2, g: 0.3, b: 0.6 }));
            e.import(MaterialDefinition::new("White", MaterialType::Plastic, Material::plastic(Spectrum::ONE * 0.8, 0.4)), 0.3, -0.3, 1.2)
        }),
        ("a colour behind", |e| e.background = Background::Color(Spectrum { r: 0.7, g: 0.2, b: 0.1 })),
        ("the environment behind again", |e| e.background = Background::Environment),
    ]);
}

fn one_colour(r: f32, g: f32, b: f32) -> Option<Arc<tequila_texture::Image>> {
    Some(Arc::new(tequila_texture::Image::constant(16, 8, vec3(r, g, b))))
}

/// Redder to the right and greener down.
fn photograph() -> tequila_texture::Image {
    tequila_texture::Image {
        width: 32,
        height: 18,
        channels: 3,
        data: (0..32 * 18).flat_map(|i| [(i % 32) as f32 / 31.0, (i / 32) as f32 / 17.0, 0.4]).collect(),
        color_space: tequila_texture::ColorSpace::Raw,
    }
}

/// What glass shows of the backdrop behind it: the backdrop changed, glass
/// coming to it and going, and none there when it was first put up.
#[test]
fn what_glass_shows_behind_it_follows_edits_in_place() {
    if let Err(why) = tequila_render_cycles::available() {
        eprintln!("skipped: {why}");
        return;
    }
    let mut edited = Edited::new(document());
    walk(&mut edited, &[
        ("a colour behind", |e| e.background = Background::Color(Spectrum { r: 0.7, g: 0.2, b: 0.1 })),
        ("the glass hidden", |e| e.see(&[GLASS], false)),
        ("another colour, and the glass shown", |e| {
            e.background = Background::Color(Spectrum { r: 0.1, g: 0.3, b: 0.7 });
            e.see(&[GLASS], true);
        }),
        ("the body in the glass's glass", |e| e.run(Command::AssignMaterial { nodes: vec![e.parts[BODY]], material: e.material_of(GLASS) })),
        ("that undone", |e| e.undo()),
        ("the environment behind again", |e| e.background = Background::Environment),
    ]);
    // None when it was translated.
    let mut edited = Edited::new(document());
    edited.see(&[GLASS], false);
    edited.background = Background::Color(Spectrum { r: 0.7, g: 0.2, b: 0.1 });
    walk(&mut edited, &[
        ("frosted glass imported", |e| {
            e.import(MaterialDefinition::new("Frosted", MaterialType::Glass, Material { transmission_weight: 1.0, specular_roughness: 0.4, ..Material::plastic(Spectrum::ONE, 0.0) }), 0.3, -0.3, 1.2)
        }),
        ("the clear glass shown", |e| e.see(&[GLASS], true)),
        ("a picture behind that lights nothing", |e| {
            e.background = Background::Environment;
            Arc::make_mut(&mut e.environment).set_camera_image(one_colour(0.05, 0.3, 0.1));
        }),
        ("and one with the lamps", |e| Arc::make_mut(&mut e.environment).set_glass_image(one_colour(0.9, 0.1, 0.6))),
        ("a photograph behind", |e| e.background = Background::Backplate { image: Arc::new(photograph()) }),
    ]);
}

/// A photograph behind is laid over the picture, so where glass shows it is by
/// the camera's lens; and a camera whose rays run side by side looks the same
/// way all over. Another lens is only the camera's to the view, which
/// translates nothing for it.
#[test]
fn what_glass_shows_behind_it_follows_the_lens() {
    if let Err(why) = tequila_render_cycles::available() {
        eprintln!("skipped: {why}");
        return;
    }
    let mut edited = Edited::new(document());
    edited.background = Background::Backplate { image: Arc::new(photograph()) };
    let scene = edited.scene();
    let (mut live, mut whole) = (Live::new(), Live::new());
    let mut before = live.translated(&scene);
    let mut wrong = Vec::new();
    use tequila_render_core::camera::Projection;
    for (what, projection) in [
        ("a wider lens", Projection::Perspective { focal_length_mm: 35.0 }),
        ("a shifted one", Projection::Shift { focal_length_mm: 35.0, shift_x: -0.1, shift_y: 0.05 }),
        ("rays side by side", Projection::Orthographic { scale: 2.6 }),
    ] {
        let mut view = view();
        view.camera.projection = projection;
        whole.view = view;
        let after = whole.translated(&scene);
        live.session.begin_edit();
        translate::set_camera(&mut live.session, &scene, &view).expect("the camera moves");
        // As the camera alone leaves it, to know that the lens matters.
        let without = live.picture();
        live.session.begin_edit();
        live.held.keep_backdrop(&mut live.session, &scene, &mut live.images, &view).expect("the backdrop follows");
        let in_place = live.picture();
        let ((missed, _), (off, _), (changed, _)) = (apart(&without, &after), apart(&in_place, &after), apart(&before, &after));
        eprintln!("{what}: the picture changed by {changed:.2e}, {missed:.2e} off by the camera alone, and in place {off:.2e} off");
        // The glass is small in the picture, and what it shows of a photograph
        // moves by little.
        assert!(missed > 1e-5, "{what}: the lens changes nothing in the glass, so this proves nothing ({missed:.2e})");
        if off > missed * 0.05 {
            wrong.push(format!("{what}: {off:.2e} off"));
        }
        before = in_place;
    }
    assert!(wrong.is_empty(), "through another lens the picture is not the translated one: {wrong:#?}");
}

/// A part hidden or deleted while something new comes in is there again once
/// shown. What is new has the scene's ray-tracing structure built again, and
/// a Mac's, built without the part and then refitted, never had it back: it
/// stayed out of the picture (`native/cycles/metal-shown-again.patch`).
#[test]
fn a_part_hidden_as_something_new_came_in_is_there_once_shown() {
    if let Err(why) = tequila_render_cycles::available() {
        eprintln!("skipped: {why}");
        return;
    }
    let mut edited = Edited::new(document());
    walk(&mut edited, &[
        ("the mirror hidden", |e| e.see(&[MIRROR], false)),
        ("a softbox added", |e| e.lamp(LightShape::Area { width: 1.0, height: 0.6, disc: false, two_sided: false }, 900.0, |_| {})),
        ("the mirror shown", |e| e.see(&[MIRROR], true)),
        ("the body deleted", |e| {
            let body = e.parts[BODY];
            e.run(Command::DeleteNodes { nodes: vec![body] })
        }),
        ("a part imported", |e| e.import(MaterialDefinition::new("White", MaterialType::Plastic, Material::plastic(Spectrum::ONE * 0.8, 0.4)), 0.3, -0.3, 1.2)),
        ("that undone, and the delete", |e| {
            e.undo();
            e.undo();
        }),
    ]);
}

/// Suns, which Cycles chooses among with the environment: in place they come
/// after it, and in a translation before, so the grain is another.
#[test]
fn a_sun_changed_in_place_gives_the_picture_a_translation_does_in_another_grain() {
    if let Err(why) = tequila_render_cycles::available() {
        eprintln!("skipped: {why}");
        return;
    }
    let mut edited = Edited::new(document());
    walk(&mut edited, &[
        ("a sun", |e| e.lamp(LightShape::Sun { angle_degrees: 10.0 }, 3.0, |_| {})),
        ("it brighter and wider", |e| e.change_lamp(0, |s| (s.shape, s.intensity) = (LightShape::Sun { angle_degrees: 30.0 }, Intensity::Lux(9.0)))),
        ("the environment dimmed under it", |e| Arc::make_mut(&mut e.environment).set_intensity(0.3)),
        ("it a softbox instead", |e| e.change_lamp(0, |s| (s.shape, s.intensity) = (LightSettings::default().shape, Intensity::Lumens(300.0)))),
        ("that undone", |e| e.undo()),
        ("it deleted", |e| {
            let sun = e.lamps()[0];
            e.run(Command::DeleteNodes { nodes: vec![sun] })
        }),
    ]);
}

/// While an environment is turned Cycles samples it by a quick map
/// (`Held::sample_environment`): the same picture in another grain, and once
/// it is still the picture it always was.
#[test]
fn an_environment_sampled_quickly_gives_the_same_picture_and_its_own_when_still() {
    if let Err(why) = tequila_render_cycles::available() {
        eprintln!("skipped: {why}");
        return;
    }
    let mut edited = Edited::new(document());
    let (mut live, mut whole) = (Live::new(), Live::new());
    let mut old = edited.scene();
    let most = 1e-5 + apart(&live.translated(&old), &whole.translated(&old)).0 * 2.0;
    // Turned on in steps, as a slider is, and let go of.
    for turn in [0.4, 0.8] {
        Arc::make_mut(&mut edited.environment).set_rotation_y(turn);
        let new = edited.scene();
        let plan = live.held.plan(&old, &new).expect("the environment changes in place");
        live.session.begin_edit();
        assert_eq!(live.held.rearrange(&mut live.session, &old, &new, &plan, &mut live.images, &view()), Ok(true));
        live.held.sample_environment(&mut live.session, plan.changes_the_environment(), true).expect("sampled quickly");
        let quick = live.picture();
        let after = whole.translated(&new);
        let (off, _) = apart(&quick, &after);
        assert!(off > most, "the map is Cycles' own while the environment turns, which is slow ({off:.2e})");
        only_grain(&mut live, &mut whole, &quick, &after, true).expect("the same picture");
        old = new;
    }
    let after = whole.translated(&old);
    live.session.begin_edit();
    live.held.sample_environment(&mut live.session, false, false).expect("sampled as it was");
    let (off, _) = apart(&live.picture(), &after);
    assert!(off <= most, "still again, the environment is not sampled as it was: {off:.2e} off");
}

/// The light glass and metal throw on the floor, laid over it as the view
/// goes: another light, with an edit and without, a part that throws some
/// where none did, what is behind the floor, and a floor fitted anew, which
/// is at another height.
#[test]
fn the_light_on_the_floor_follows_edits_in_place() {
    if let Err(why) = tequila_render_cycles::available() {
        eprintln!("skipped: {why}");
        return;
    }
    let sessions = || (Live::with_light(false), Live::with_light(true));
    let mut edited = Edited::new(document());
    walk_in(sessions(), &mut edited, &[
        ("the glass hidden", |e| e.see(&[GLASS], false)),
        ("another light", |_| {}),
        ("a colour behind", |e| e.background = Background::Color(Spectrum { r: 0.7, g: 0.2, b: 0.1 })),
        ("the glass shown, with its light", |e| e.see(&[GLASS], true)),
        ("the far part hidden, and the floor smaller", |e| e.see(&[FAR], false)),
        ("the far part shown, with its light", |e| e.see(&[FAR], true)),
        ("the body in the glass's glass", |e| e.run(Command::AssignMaterial { nodes: vec![e.parts[BODY]], material: e.material_of(GLASS) })),
        ("that undone, with its light", |e| e.undo()),
        ("a softbox", |e| e.lamp(LightShape::Area { width: 1.0, height: 0.6, disc: false, two_sided: false }, 900.0, |_| {})),
        ("the environment behind again, with its light", |e| e.background = Background::Environment),
        ("the environment dimmed", |e| Arc::make_mut(&mut e.environment).set_intensity(0.5)),
    ]);
    // No glass and no metal when it was translated: the first comes later.
    let mut edited = Edited::new(document());
    edited.see(&[GLASS, MIRROR], false);
    walk_in(sessions(), &mut edited, &[
        ("the mirror shown", |e| e.see(&[MIRROR], true)),
        ("frosted glass imported, with its light", |e| {
            e.import(MaterialDefinition::new("Frosted", MaterialType::Glass, Material { transmission_weight: 1.0, specular_roughness: 0.4, ..Material::plastic(Spectrum::ONE, 0.0) }), 0.3, -0.3, 1.2)
        }),
        ("the mirror deleted", |e| {
            let mirror = e.parts[MIRROR];
            e.run(Command::DeleteNodes { nodes: vec![mirror] })
        }),
    ]);
}

/// Where light falls on the floor it is still the floor that is picked, and
/// what follows it there when it changes its number and its height.
#[test]
fn the_floor_under_the_light_on_it_is_the_floor() {
    if let Err(why) = tequila_render_cycles::available() {
        eprintln!("skipped: {why}");
        return;
    }
    let mut edited = Edited::new(document());
    let old = edited.scene();
    let (mut live, mut dark) = (Live::with_light(false), Live::with_light(false));
    dark.thrown = None;
    let (with, without) = (live.translated(&old), dark.translated(&old));
    assert!(apart(&with, &without).0 > 1e-3, "no light is to be seen, so this proves nothing");
    assert_eq!(apart(&with, &without).1, 0, "the light on the floor is picked for something else");
    // Two parts gone: the floor is another by its place in the scene, and
    // smaller, and so less far below what stands on it.
    edited.see(&[FAR, BODY], false);
    let new = edited.scene();
    let after = live.rearranged(&old, &new, None).expect("in place");
    let bare = dark.translated(&new);
    assert!(apart(&after, &bare).0 > 1e-3, "the light is left below the floor");
    assert_eq!(apart(&after, &bare).1, 0, "the light on the floor is picked for something else");
}

/// The same over a walk of edits in no order anyone thought of, several of
/// them often in one step, as they are when Cycles is busy: whatever came
/// before, the picture is the translated scene's. `TEQUILA_WALK` sets how
/// many steps, and `TEQUILA_WALK_SEED` which.
#[test]
fn a_walk_of_edits_in_place_stays_the_scene_it_should_be() {
    any_walk(Live::new, Live::new);
}

/// And with light thrown on the floor.
#[test]
fn a_walk_of_edits_in_place_keeps_the_light_on_the_floor() {
    any_walk(|| Live::with_light(false), || Live::with_light(true));
}

fn any_walk(live: fn() -> Live, whole: fn() -> Live) {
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
    let (mut live, mut whole) = (live(), whole());
    let mut old = edited.scene();
    let (first, again) = (live.translated(&old), whole.translated(&old));
    // Cycles picks lights in the order it was given them, so a glowing part
    // made again is drawn with other noise: that one is left as it is.
    let most = 1e-5 + apart(&first, &again).0 * 2.0;
    let glowing = edited.parts[LAMP];
    let (mut in_place, mut translated, mut unchanged, mut grain) = (0, 0, 0, 0);
    for step in 0..steps {
        let mut said = Vec::new();
        for _ in 0..1 + any(3) {
            let parts: Vec<NodeId> = edited.document.tree.iter().filter(|n| n.mesh().is_some() && n.id != glowing).map(|n| n.id).collect();
            let materials: Vec<_> = parts.iter().filter_map(|id| edited.document.tree.get(*id)?.material).collect();
            let part = parts.get(any(parts.len().max(1))).copied();
            let place = |any: &mut dyn FnMut(usize) -> usize| (any(400) as f32 / 100.0 - 1.5, any(250) as f32 / 100.0 - 1.0);
            let lamps = edited.lamps();
            match (any(14), part) {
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
                (9, _) if lamps.len() < 4 => {
                    let shape = match any(4) {
                        0 => LightShape::Point { radius: 0.1 },
                        1 => LightShape::Spot { inner_degrees: 15.0, outer_degrees: 45.0, falloff: 1.0 },
                        2 => LightShape::Sun { angle_degrees: 10.0 },
                        _ => LightShape::Area { width: 0.8, height: 0.5, disc: any(2) == 0, two_sided: any(3) == 0 },
                    };
                    edited.lamp(shape, if matches!(shape, LightShape::Sun { .. }) { 3.0 } else { 200.0 }, |_| {});
                    said.push("lamp");
                }
                (10 | 11, _) if !lamps.is_empty() => {
                    let lamp = any(lamps.len());
                    match any(6) {
                        0 => edited.change_lamp(lamp, |s| s.color = Spectrum { r: 1.0, g: 0.5, b: 0.2 }),
                        1 => edited.change_lamp(lamp, |s| (s.edge_falloff, s.fade) = (0.6 - s.edge_falloff, 0.4)),
                        2 => edited.change_lamp(lamp, |s| s.visibility.camera = !s.visibility.camera),
                        3 => edited.change_lamp(lamp, |s| s.visibility.shadow = !s.visibility.shadow),
                        4 => edited.change_lamp(lamp, |s| s.enabled = !s.enabled),
                        _ => {
                            let (x, z) = place(&mut any);
                            edited.move_lamp(lamp, vec3(x, 1.8, z))
                        }
                    }
                    said.push("change lamp");
                }
                (12, _) if !lamps.is_empty() => {
                    edited.run(Command::DeleteNodes { nodes: vec![lamps[any(lamps.len())]] });
                    said.push("delete lamp");
                }
                (13, _) => {
                    match any(3) {
                        0 => Arc::make_mut(&mut edited.environment).set_rotation_y(any(6) as f32),
                        1 => Arc::make_mut(&mut edited.environment).set_intensity(0.4 + any(3) as f32 * 0.4),
                        _ => edited.background = if edited.background.is_environment() { Background::Color(Spectrum { r: 0.3, g: 0.1, b: 0.5 }) } else { Background::Environment },
                    }
                    said.push("environment");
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
        let picture = if translate::only_moved(&old, &new) && live.held.keeps_floor_line(&new) {
            unchanged += 1;
            live.session.begin_edit();
            translate::move_objects(&mut live.session, &new, &live.held.objects).expect("moved");
            live.picture()
        } else if let Some(picture) = live.rearranged(&old, &new, None) {
            in_place += 1;
            picture
        } else {
            translated += 1;
            live.translated(&new)
        };
        let (off, objects) = apart(&picture, &after);
        assert!(objects <= WIDTH * HEIGHT / 1000, "step {step}, {said:?}: {objects} pixels of another object");
        if off > most {
            grain += 1;
            if let Err(why) = only_grain(&mut live, &mut whole, &picture, &after, !new.lights.lights().is_empty()) {
                panic!("step {step}, {said:?}: {off:.2e} off the translated scene, and {why}");
            }
        }
        old = new;
    }
    eprintln!("on {}: {in_place} steps in place, {unchanged} only moved, {translated} translated whole; {grain} in another grain", device());
    assert!(in_place > translated, "most steps translated the whole scene, so this proves little");
}
