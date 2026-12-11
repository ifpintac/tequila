//! An imported model, updated from a newer version of its file (`docs/03`
//! §2.3), end to end through the importer: the keys and the source file it
//! records are what the update matches by.

use tequila_import::step::{Tessellation, TESSELLATION};
use tequila_import::{build_read, import, read_file, read_file_with, reload_quality, ImportOptions};
use tequila_materials::material_type::MaterialType;
use tequila_scene::command::ImportPayload;
use tequila_scene::material::MaterialDefinition;
use tequila_scene::reimport::{import_roots, plan, source_file, SOURCE_FILE};
use tequila_scene::tree::MaterialKey;
use tequila_scene::{Command, CommandBus, SceneDocument};

fn obj(parts: &[(&str, f32)]) -> String {
    let mut text = String::new();
    let mut base = 1;
    for (name, size) in parts {
        text.push_str(&format!(
            "o {name}\nv 0 0 0\nv {size} 0 0\nv 0 {size} 0\nv 0 0 {size}\nf {} {} {}\nf {} {} {}\n",
            base,
            base + 1,
            base + 2,
            base,
            base + 2,
            base + 3
        ));
        base += 4;
    }
    text
}

#[test]
fn a_model_updated_from_its_file_keeps_its_materials() {
    let directory = std::env::temp_dir().join(format!("tequila-reimport-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let file = directory.join("bracket.obj");
    std::fs::write(&file, obj(&[("Housing", 1.0), ("Screw", 0.1), ("Clip", 0.2)])).unwrap();

    let mut document = SceneDocument::new();
    let mut bus = CommandBus::new();
    let (command, _) = import(&document, None, &file, &ImportOptions::default()).expect("imports");
    bus.apply(&mut document, command).unwrap();

    let housing = document.tree.iter().find(|n| n.name == "Housing").expect("a housing").id;
    assert!(document.tree.iter().all(|n| n.path_key.is_some()), "a node has no key");
    let roots = import_roots(&document, housing);
    let recorded = source_file(&document, &roots).expect("the file is recorded");
    assert!(recorded.ends_with("bracket.obj"), "{recorded}");
    assert!(roots.iter().all(|&r| document.tree.get(r).unwrap().metadata.contains_key(SOURCE_FILE)));

    // The user's own material on the housing.
    let own = MaterialKey(document.materials.next_key());
    bus.apply(
        &mut document,
        Command::Import {
            payload: Box::new(ImportPayload {
                meshes: Vec::new(),
                textures: Vec::new(),
                nodes: Vec::new(),
                roots: Vec::new(),
                materials: vec![(own, MaterialDefinition::new("Anodised", MaterialType::Metal, MaterialType::Metal.defaults()))],
            }),
        },
    )
    .unwrap();
    bus.apply(&mut document, Command::AssignMaterial { nodes: vec![housing], material: own }).unwrap();

    // The next revision, saved over the same file: a bigger housing, no
    // clip, a new lid.
    std::fs::write(&file, obj(&[("Housing", 2.0), ("Screw", 0.1), ("Lid", 1.0)])).unwrap();
    let parent = document.tree.get(roots[0]).unwrap().parent;
    let options = ImportOptions { place_on_ground: false, ..ImportOptions::default() };
    let (Command::Import { payload }, _) = build_read(&document, parent, read_file(std::path::Path::new(&recorded)).unwrap(), &options).unwrap() else {
        panic!("an import");
    };
    let (update, report) = plan(&document, &roots, *payload);
    assert_eq!(report.added, vec!["Lid".to_string()]);
    assert_eq!(report.removed.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>(), vec!["Clip"]);
    bus.apply(&mut document, update).unwrap();

    let after = document.tree.get(housing).expect("the housing kept its id");
    assert_eq!(after.material, Some(own), "the housing lost its material");
    let mesh = document.geometry.get(after.mesh().unwrap()).unwrap();
    let widest = mesh.positions.iter().map(|p| p.x).fold(0.0f32, f32::max);
    assert!(widest > 1.5, "the housing kept its old shape ({widest})");
    assert!(document.tree.iter().any(|n| n.name == "Lid" && n.visible));
    assert!(document.tree.iter().any(|n| n.name == "Clip" && !n.visible));
    let _ = std::fs::remove_dir_all(&directory);
}

/// A CAD model updated from its file is divided as it was, not at the
/// default (`reload_quality`, which the window, the application's channel
/// and a headless session all read the file at): a preset and tolerances of
/// one's own alike. The parts keep their ids and materials, and undo puts
/// the old mesh back. What is asked for wins.
#[test]
fn a_reload_divides_a_cad_model_as_it_was() {
    let directory = std::env::temp_dir().join(format!("tequila-reload-quality-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let file = directory.join("fixture.step");
    std::fs::write(&file, include_bytes!("data/two_bodies.step")).unwrap();
    let options = ImportOptions { place_on_ground: false, ..ImportOptions::default() };

    for saved in [Tessellation::Ultra, Tessellation::custom(2.0e-4, 15f64.to_radians())] {
        let mut document = SceneDocument::new();
        let mut bus = CommandBus::new();
        let (command, _) = build_read(&document, None, read_file_with(&file, saved).unwrap(), &options).unwrap();
        bus.apply(&mut document, command).unwrap();
        let pin = document.tree.iter().find(|n| n.name == "Pin").expect("a pin").id;
        let gold = MaterialKey(document.materials.next_key());
        let material = MaterialDefinition::new("Gold", MaterialType::Metal, MaterialType::Metal.defaults());
        let payload = ImportPayload { meshes: Vec::new(), textures: Vec::new(), nodes: Vec::new(), roots: Vec::new(), materials: vec![(gold, material)] };
        bus.apply(&mut document, Command::Import { payload: Box::new(payload) }).unwrap();
        bus.apply(&mut document, Command::AssignMaterial { nodes: vec![pin], material: gold }).unwrap();

        let roots = import_roots(&document, pin);
        assert_eq!(reload_quality(&document, &roots, Some(Tessellation::Draft)), Tessellation::Draft);
        let quality = reload_quality(&document, &roots, None);
        assert_eq!(quality.name(), saved.name());

        let mesh = document.tree.get(pin).unwrap().mesh().unwrap();
        let triangles = document.geometry.get(mesh).unwrap().indices.len();
        let nodes: Vec<_> = document.tree.iter().map(|n| n.id).collect();
        let (Command::Import { payload }, _) = build_read(&document, None, read_file_with(&file, quality).unwrap(), &options).unwrap() else {
            panic!("an import");
        };
        let (update, report) = plan(&document, &roots, *payload);
        bus.apply(&mut document, update).unwrap();
        assert!(report.added.is_empty() && report.removed.is_empty(), "{report:?}");
        assert_eq!(document.tree.iter().map(|n| n.id).collect::<Vec<_>>(), nodes);
        let after = document.tree.get(pin).unwrap();
        assert_eq!(after.material, Some(gold));
        assert_eq!(document.geometry.get(after.mesh().unwrap()).unwrap().indices.len(), triangles);
        assert_eq!(document.tree.get(roots[0]).unwrap().metadata.get(TESSELLATION), Some(&saved.name()));

        bus.undo(&mut document).unwrap();
        assert_eq!(document.tree.get(pin).unwrap().mesh(), Some(mesh));
        assert_eq!(document.tree.get(pin).unwrap().material, Some(gold));
    }
    let _ = std::fs::remove_dir_all(&directory);
}

/// A model saved before the tessellation was recorded reloads at Medium.
/// Of several top nodes - here one file imported twice - the finest shown
/// decides.
#[test]
fn a_reload_without_one_saved_tessellation() {
    let directory = std::env::temp_dir().join(format!("tequila-reload-unsaved-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let file = directory.join("fixture.step");
    std::fs::write(&file, include_bytes!("data/two_bodies.step")).unwrap();
    let mut document = SceneDocument::new();
    let mut bus = CommandBus::new();
    let mut add = |document: &mut SceneDocument, quality: Option<Tessellation>| {
        let mut model = read_file_with(&file, quality.unwrap_or(Tessellation::Draft)).unwrap();
        if quality.is_none() {
            model.scene.tessellation = None;
        }
        let (command, _) = build_read(document, None, model, &ImportOptions::default()).unwrap();
        bus.apply(document, command).unwrap();
        *document.tree.roots().last().unwrap()
    };

    let old = add(&mut document, None);
    assert!(!document.tree.get(old).unwrap().metadata.contains_key(TESSELLATION));
    assert_eq!(reload_quality(&document, &[old], None), Tessellation::Medium);

    let draft = add(&mut document, Some(Tessellation::Draft));
    let ultra = add(&mut document, Some(Tessellation::Ultra));
    let roots = import_roots(&document, draft);
    assert_eq!(roots, vec![old, draft, ultra]);
    assert_eq!(reload_quality(&document, &roots, None), Tessellation::Ultra);
    bus.apply(&mut document, Command::SetVisibility { states: vec![(ultra, false)] }).unwrap();
    assert_eq!(reload_quality(&document, &roots, None), Tessellation::Draft);
    let _ = std::fs::remove_dir_all(&directory);
}

/// A real revision series, for looking at: TEQUILA_REIMPORT_EVAL is
/// `old|new`, two versions of one model. Prints what matched.
#[test]
#[ignore = "an evaluation on files outside the repository; run by hand"]
fn eval_update_between_two_revisions() {
    let Ok(pair) = std::env::var("TEQUILA_REIMPORT_EVAL") else { return };
    let (old, new) = pair.split_once('|').expect("old|new");
    let mut document = SceneDocument::new();
    let mut bus = CommandBus::new();
    let (command, report) = import(&document, None, std::path::Path::new(old), &ImportOptions::default()).expect("imports");
    bus.apply(&mut document, command).unwrap();
    println!("imported {} nodes from {old}", report.nodes);
    let part = document.tree.iter().find(|n| n.mesh().is_some()).expect("a part").id;
    let roots = import_roots(&document, part);
    let parent = document.tree.get(roots[0]).unwrap().parent;
    let options = ImportOptions { place_on_ground: false, ..ImportOptions::default() };
    let started = std::time::Instant::now();
    let (Command::Import { payload }, _) = build_read(&document, parent, read_file(std::path::Path::new(new)).unwrap(), &options).unwrap() else {
        panic!("an import");
    };
    let (update, report) = plan(&document, &roots, *payload);
    bus.apply(&mut document, update).unwrap();
    println!("updated from {new} in {:.2}s", started.elapsed().as_secs_f64());
    println!("matched {}, added {:?}, removed {:?}", report.matched, report.added, report.removed.iter().map(|(_, n)| n).collect::<Vec<_>>());
    for node in document.tree.iter() {
        println!("  {} {:?} visible={}", node.name, node.path_key, node.visible);
    }
}
