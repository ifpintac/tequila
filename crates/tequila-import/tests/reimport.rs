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
#[test]
fn a_reload_of_a_model_that_records_no_tessellation_takes_medium() {
    let mut model = tequila_import::read_cad(include_bytes!("data/two_bodies.step"), "Fixture", None, Tessellation::Draft).unwrap();
    model.scene.tessellation = None;
    let mut document = SceneDocument::new();
    let mut bus = CommandBus::new();
    let (command, _) = build_read(&document, None, model, &ImportOptions::default()).unwrap();
    bus.apply(&mut document, command).unwrap();
    let root = document.tree.roots()[0];
    assert!(!document.tree.get(root).unwrap().metadata.contains_key(TESSELLATION));
    assert_eq!(reload_quality(&document, &[root], None), Tessellation::Medium);
}

/// One file imported twice side by side: the copies share their path keys, so
/// an update gives only the later one new triangles, whichever was clicked.
/// It is read at that copy's tessellation - not a finer one beside it, and
/// the same while that copy is hidden.
#[test]
fn a_reload_of_two_copies_reads_at_the_updated_ones_tessellation() {
    let directory = std::env::temp_dir().join(format!("tequila-reload-copies-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let file = directory.join("fixture.step");
    std::fs::write(&file, include_bytes!("data/two_bodies.step")).unwrap();
    let options = ImportOptions { place_on_ground: false, ..ImportOptions::default() };
    let (draft, ultra) = (Tessellation::Draft, Tessellation::Ultra);

    for (earlier, later, hidden) in [(ultra, draft, false), (draft, ultra, false), (ultra, draft, true), (draft, ultra, true)] {
        let mut document = SceneDocument::new();
        let mut bus = CommandBus::new();
        let copies = [earlier, later].map(|quality| {
            let (command, _) = build_read(&document, None, read_file_with(&file, quality).unwrap(), &options).unwrap();
            bus.apply(&mut document, command).unwrap();
            *document.tree.roots().last().unwrap()
        });
        if hidden {
            bus.apply(&mut document, Command::SetVisibility { states: vec![(copies[1], false)] }).unwrap();
        }
        let pins = copies.map(|root| {
            document.tree.descendants_and_self(root).into_iter().find(|&n| document.tree.get(n).unwrap().name == "Pin").expect("a pin")
        });
        let mesh = |document: &SceneDocument, pin| document.tree.get(pin).unwrap().mesh().unwrap();
        let triangles = |document: &SceneDocument, pin| document.geometry.get(mesh(document, pin)).unwrap().indices.len();
        let before = pins.map(|pin| (mesh(&document, pin), triangles(&document, pin)));

        let roots = import_roots(&document, pins[0]);
        assert_eq!(roots, copies);
        assert_eq!(roots, import_roots(&document, pins[1]));
        let quality = reload_quality(&document, &roots, None);
        assert_eq!(quality, later, "{earlier:?} then {later:?}, hidden {hidden}");

        let (Command::Import { payload }, _) = build_read(&document, None, read_file_with(&file, quality).unwrap(), &options).unwrap() else {
            panic!("an import");
        };
        let (update, _) = plan(&document, &roots, *payload);
        bus.apply(&mut document, update).unwrap();
        assert_eq!(mesh(&document, pins[0]), before[0].0, "the earlier copy was divided again");
        assert_ne!(mesh(&document, pins[1]), before[1].0, "the later copy was not");
        assert_eq!(triangles(&document, pins[1]), before[1].1);
        assert_eq!(document.tree.get(copies[1]).unwrap().metadata.get(TESSELLATION), Some(&later.name()));
    }
    let _ = std::fs::remove_dir_all(&directory);
}

/// A file with several top nodes, one of which a revision drops: the hidden
/// node still records what it was divided at before, and does not decide.
#[test]
fn a_dropped_top_nodes_tessellation_does_not_decide_a_reload() {
    let options = ImportOptions { place_on_ground: false, ..ImportOptions::default() };
    // The fixture's two bodies as top nodes of their own, the second under
    // `name`.
    let read = |name: &str, quality| {
        let path = std::path::PathBuf::from("two_tops.step");
        let mut model = tequila_import::read_cad(include_bytes!("data/two_bodies.step"), "Fixture", Some(path), quality).unwrap();
        let group = model.scene.roots[0];
        let tops: Vec<usize> = (0..model.scene.nodes.len()).filter(|&i| model.scene.nodes[i].parent == Some(group)).collect();
        for &top in &tops {
            model.scene.nodes[top].parent = None;
        }
        model.scene.nodes.iter_mut().find(|n| n.name == "Pin").expect("a pin").name = name.to_string();
        model.scene.roots = tops;
        model
    };
    let mut document = SceneDocument::new();
    let mut bus = CommandBus::new();
    let (command, _) = build_read(&document, None, read("Dropped", Tessellation::Ultra), &options).unwrap();
    bus.apply(&mut document, command).unwrap();
    let first = document.tree.iter().find(|n| n.name == "Box").expect("a box").id;
    let roots = import_roots(&document, first);
    assert_eq!(roots.len(), 2, "two top nodes of one file");

    let (Command::Import { payload }, _) = build_read(&document, None, read("Gained", Tessellation::Draft), &options).unwrap() else {
        panic!("an import");
    };
    let (update, report) = plan(&document, &roots, *payload);
    assert_eq!(report.removed.len(), 1, "{report:?}");
    bus.apply(&mut document, update).unwrap();
    let roots = import_roots(&document, first);
    assert_eq!(roots.len(), 3);
    assert_eq!(reload_quality(&document, &roots, None), Tessellation::Draft);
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
