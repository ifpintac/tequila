//! Parts hidden and shown in a running Cycles session (`translate::Held`)
//! against the same scene translated whole: the same picture each time, with
//! what a part leaves elsewhere - its shadow on the floor, its reflection in
//! another part, the light it gave - gone with it and back with it.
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
        self.held = translate::Held::of(scene, made.objects, made.shaders);
        self.picture()
    }

    /// `new` reached from `old` in place, and its picture; `None` where it
    /// has to be translated.
    fn rearranged(&mut self, old: &SceneSnapshot, new: &SceneSnapshot) -> Option<FrameBuffers> {
        let plan = self.held.plan(old, new)?;
        self.session.begin_edit();
        let done = self.held.rearrange(&mut self.session, old, new, &plan, &mut self.images, true, lighting().shadow_glass());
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
        self.bus.apply(&mut self.document, command).expect("a part hidden or shown");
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

    let (mut live, mut whole) = (Live::new(), Live::new());
    let mut old = edited.scene();
    let first = live.translated(&old);
    let again = whole.translated(&old);
    // What two sessions differ by anyway, on a card whose sums are not in
    // the same order twice.
    let (noise, _) = apart(&first, &again);
    eprintln!("on {}: two translations of one scene differ by {noise:.2e}", device());
    let most = 1e-5 + noise * 2.0;

    type Step = (&'static str, fn(&mut Edited));
    let steps: [Step; 13] = [
        ("the mirror hidden", |e| e.see(&[MIRROR], false)),
        ("the glowing part hidden", |e| e.see(&[LAMP], false)),
        ("the glass hidden", |e| e.see(&[GLASS], false)),
        ("that undone", |e| assert!(e.bus.undo(&mut e.document).expect("undone").is_some())),
        ("the far part hidden, the floor fitted again", |e| e.see(&[FAR], false)),
        ("the body hidden, its plastic worn by nothing", |e| e.see(&[BODY], false)),
        ("the glowing part shown", |e| e.see(&[LAMP], true)),
        ("the body and the far part shown", |e| e.see(&[BODY, FAR], true)),
        ("that undone", |e| assert!(e.bus.undo(&mut e.document).expect("undone").is_some())),
        ("and done again", |e| assert!(e.bus.redo(&mut e.document).expect("done again").is_some())),
        ("the glass hidden and the mirror still", |e| e.see(&[GLASS], false)),
        ("both shown", |e| e.see(&[GLASS, MIRROR], true)),
        ("all but the body hidden", |e| e.see(&[MIRROR, LAMP, GLASS, FAR], false)),
    ];
    for (what, step) in steps {
        step(&mut edited);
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
