//! The save/reopen half of M1's exit criterion:
//!
//! > import a multi-part glTF assembly, reorganize it, save, reopen, and get a
//! > byte-identical document
//!
//! "Byte-identical" is taken literally: the bytes of a second save must equal
//! the bytes of the first. That is a stronger claim than "the document is
//! equal", and it is the useful one — it means a saved project in version
//! control does not churn, and it catches every source of nondeterminism at
//! once (map iteration order, timestamps, float formatting) that document
//! equality would let through.

use tequila_core::math::{vec3, Transform};
use tequila_core::units::LengthUnit;
use tequila_format::{read, write, FormatError, Preserved};
use tequila_import::{build, read_format, ImportOptions};
use tequila_scene::command::Command;
use tequila_scene::tree::NodeId;
use tequila_scene::units::ConversionMode;
use tequila_scene::{CommandBus, SceneDocument};

/// Positions and indices for a triangle, base64 in a data URI.
fn assembly_gltf() -> String {
    let mut buffer = Vec::new();
    for v in [[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
        for c in v {
            buffer.extend_from_slice(&c.to_le_bytes());
        }
    }
    let index_offset = buffer.len();
    for i in [0u16, 1, 2] {
        buffer.extend_from_slice(&i.to_le_bytes());
    }
    let total = buffer.len();

    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::new();
    for chunk in buffer.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        for i in 0..4 {
            if i <= chunk.len() {
                encoded.push(TABLE[((n >> (18 - i * 6)) & 0x3f) as usize] as char);
            } else {
                encoded.push('=');
            }
        }
    }

    format!(
        r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],
"nodes":[
  {{"name":"Assembly","children":[1,2,3]}},
  {{"name":"Housing","mesh":0,"translation":[0.0,0.0,0.0],
    "extras":{{"PartNumber":"HS-4410","Material":"ABS"}}}},
  {{"name":"Screw A","mesh":0,"translation":[10.0,0.0,0.0],
    "rotation":[0.0,0.3826834,0.0,0.9238795]}},
  {{"name":"Screw B","mesh":0,"translation":[20.0,0.0,0.0],"scale":[2.0,1.0,0.5]}}],
"meshes":[{{"name":"Body","primitives":[{{"attributes":{{"POSITION":0}},"indices":1,"material":0}}]}}],
"materials":[{{"name":"Anodized","pbrMetallicRoughness":{{
  "baseColorFactor":[0.2,0.4,0.8,1.0],"metallicFactor":1.0,"roughnessFactor":0.3}}}}],
"accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"}},
             {{"bufferView":1,"componentType":5123,"count":3,"type":"SCALAR"}}],
"bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":{index_offset}}},
               {{"buffer":0,"byteOffset":{index_offset},"byteLength":{}}}],
"buffers":[{{"byteLength":{total},"uri":"data:application/octet-stream;base64,{encoded}"}}]}}"#,
        total - index_offset
    )
}

/// Import the assembly, then reorganize it the way a user would: group the
/// fasteners, rename, hide something, lock something, unlink a material,
/// change units.
fn imported_and_reorganized() -> SceneDocument {
    let mut document = SceneDocument::new();
    let mut bus = CommandBus::new();

    let scene = read_format(assembly_gltf().as_bytes(), "gltf", "assembly", &|_| None)
        .expect("the assembly reads");
    let (command, report) =
        build(&document, None, scene, &ImportOptions::default(), None).expect("the assembly builds");
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    bus.apply(&mut document, command).unwrap();

    let by_name = |document: &SceneDocument, name: &str| -> NodeId {
        document
            .tree
            .iter()
            .find(|n| n.name == name)
            .unwrap_or_else(|| panic!("no node named `{name}`"))
            .id
    };

    let (a, b) = (by_name(&document, "Screw A"), by_name(&document, "Screw B"));
    bus.apply(
        &mut document,
        Command::Group {
            nodes: vec![a, b],
            name: "Fasteners".into(),
        },
    )
    .unwrap();

    let housing = by_name(&document, "Housing");
    // A pattern: its settings on the group, and copies under the ids it
    // gave them, all to come back as they were.
    let fasteners = by_name(&document, "Fasteners");
    let pattern = tequila_scene::pattern::Pattern {
        kind: tequila_scene::pattern::PatternKind::Circle { centre: vec3(0.0, 0.0, 0.0), axis: vec3(0.0, 1.0, 0.0), angle: 1.5 },
        count: 3,
        source: a,
        copies: Vec::new(),
    }
    .with_ids(&document, Some(fasteners));
    for command in [
        Command::SetPattern { group: fasteners, pattern: Some(Box::new(pattern)) },
        Command::Rename {
            node: housing,
            name: "Housing, upper".into(),
        },
        Command::set_visibility(b, false),
        Command::set_locked(a, true),
        Command::set_transform(housing, Transform::translation(vec3(1.5, -2.25, 0.125))),
        Command::SetMetadata {
            node: b,
            key: "Torque_Nm".into(),
            value: Some("1.2".into()),
        },
        // §04 §5 requires pivots to persist. A pivot that survived every
        // other check but not the file would be the one failure the word
        // "persist" rules out.
        Command::set_pivot(housing, Some(vec3(0.4, -0.2, 0.75))),
        Command::UnlinkMaterial { node: housing },
        Command::SetUnits {
            unit: LengthUnit::Millimetre,
            mode: ConversionMode::KeepSceneSize,
        },
    ] {
        bus.apply(&mut document, command).unwrap();
    }
    // A backdrop given a curve of its own: its dimensions are saved with it.
    let (payload, backdrop) = tequila_scene::shapes::add(&document, tequila_scene::shapes::Shape::Backdrop, None);
    bus.apply(&mut document, Command::Import { payload: Box::new(payload) }).unwrap();
    let mut spec = document.tree.get(backdrop).unwrap().shape.unwrap();
    spec.set(tequila_scene::shapes::Dimension::Radius, 0.05);
    let (keys, _, _) = tequila_scene::command::reserve_keys(&document, 1, 0, 0);
    bus.apply(&mut document, Command::SetShape { node: backdrop, shape: spec, mesh: keys[0] }).unwrap();

    document.validate().unwrap();
    document
}

/// The exit criterion, stated directly.
#[test]
fn a_reorganized_assembly_saves_and_reopens_byte_identically() {
    let document = imported_and_reorganized();

    let first = write(&document, &Preserved::default());
    let reopened = read(&first).expect("the file we just wrote must read");
    let second = write(&reopened.document, &reopened.preserved);

    assert_eq!(
        first.len(),
        second.len(),
        "the second save is a different size"
    );
    assert!(
        first == second,
        "the second save differs from the first at byte {}",
        first
            .iter()
            .zip(&second)
            .position(|(a, b)| a != b)
            .unwrap_or(0)
    );
    assert!(reopened.notes.is_empty(), "{:?}", reopened.notes);
}

/// And the scene itself must survive, not merely the bytes. A writer and
/// reader that both dropped the same field would pass the test above.
#[test]
fn every_part_of_the_scene_survives_the_round_trip() {
    let document = imported_and_reorganized();
    let reopened = read(&write(&document, &Preserved::default()))
        .unwrap()
        .document;

    if let Some(difference) = reopened.difference_from(&document) {
        panic!("the reopened document differs: {difference}");
    }

    // Spot-check the things a lazy serializer loses, by name rather than by
    // trusting the comparison above.
    let node = |name: &str| {
        reopened
            .tree
            .iter()
            .find(|n| n.name == name)
            .unwrap_or_else(|| panic!("no node named `{name}`"))
    };
    assert!(!node("Screw B").visible, "visibility was lost");
    assert!(node("Screw A").locked, "the lock was lost");
    assert_eq!(
        node("Screw B")
            .metadata
            .get("Torque_Nm")
            .map(|s| s.as_str()),
        Some("1.2"),
        "metadata was lost"
    );
    assert_eq!(
        node("Housing, upper")
            .metadata
            .get("PartNumber")
            .map(|s| s.as_str()),
        Some("HS-4410"),
        "imported CAD metadata was lost"
    );
    assert_eq!(
        node("Housing, upper").pivot,
        Some(vec3(0.4, -0.2, 0.75)),
        "the custom pivot did not survive the file"
    );
    assert_eq!(reopened.units.unit, LengthUnit::Millimetre);
    assert_eq!(
        reopened
            .tree
            .get(node("Fasteners").id)
            .unwrap()
            .children
            .len(),
        4,
        "the two screws and the pattern's two copies"
    );
    let pattern = node("Fasteners").pattern.as_ref().expect("the pattern did not survive the file");
    assert_eq!((pattern.count, pattern.source, pattern.copies.len()), (3, node("Screw A").id, 2));

    // A non-uniform scale composed with a rotation is exactly the transform a
    // TRS decomposition would round off.
    let scaled = node("Screw B");
    assert_eq!(
        scaled.transform,
        document
            .tree
            .iter()
            .find(|n| n.name == "Screw B")
            .unwrap()
            .transform,
        "the transform did not survive exactly"
    );
}

/// §2.3: an ID is never reused. The watermarks are not derivable from the
/// content — the highest node may have been deleted — so they must be written.
#[test]
fn the_id_allocators_survive_so_ids_are_not_reissued() {
    let mut document = imported_and_reorganized();
    let mut bus = CommandBus::new();

    // Delete the highest-numbered node, so the watermark is now above anything
    // the file contains.
    let last = document.tree.iter().map(|n| n.id).max().unwrap();
    bus.apply(&mut document, Command::DeleteNodes { nodes: vec![last] })
        .unwrap();
    let watermark = document.tree.next_id();
    assert!(watermark > last.0);

    let mut reopened = read(&write(&document, &Preserved::default()))
        .unwrap()
        .document;
    assert_eq!(
        reopened.tree.next_id(),
        watermark,
        "the node allocator was rewound by a save and reopen"
    );

    // Which is the point: the next node added is not the one just deleted.
    let mut bus = CommandBus::new();
    bus.apply(
        &mut reopened,
        Command::AddGroup {
            parent: None,
            name: "New".into(),
        },
    )
    .unwrap();
    let added = reopened.tree.iter().find(|n| n.name == "New").unwrap().id;
    assert_ne!(added, last, "a deleted ID was reissued after a reopen");
}

/// §4.4: "Newer minor: load, warn about ignored unknown fields, **preserve
/// them on save**." This is what stops an older build silently deleting a
/// newer build's work.
#[test]
fn unknown_fields_from_a_newer_build_survive_a_load_and_save() {
    let document = imported_and_reorganized();
    let original = write(&document, &Preserved::default());

    // Rewrite the archive as a newer minor version would: a bumped version, a
    // new top-level field, a new field on a node, and a whole new member.
    let newer = rewrite_as_newer(&original);

    let loaded = read(&newer).expect("a newer minor version must load");
    assert!(!loaded.preserved.is_empty());
    assert!(
        loaded.notes.iter().any(|n| n.contains("preserved")),
        "the user was not told: {:?}",
        loaded.notes
    );

    // Save it back and confirm the newer build's data is still there.
    let saved = write(&loaded.document, &loaded.preserved);
    let text = String::from_utf8_lossy(&saved);
    assert!(text.contains("depth_of_field"), "a scene field was dropped");
    assert!(text.contains("surface_finish"), "a node field was dropped");
    assert!(text.contains("animation.json"), "a member was dropped");

    // And the whole thing still round-trips byte-identically from there.
    let reloaded = read(&saved).unwrap();
    assert_eq!(saved, write(&reloaded.document, &reloaded.preserved));
}

/// Splice fields into a written archive the way a newer build would have
/// written them.
fn rewrite_as_newer(bytes: &[u8]) -> Vec<u8> {
    use tequila_format::json;
    use tequila_format::json_write;
    use tequila_format::zip::{ZipArchive, ZipWriter};

    let archive = ZipArchive::read(bytes).unwrap();
    let mut scene = json::parse(archive.get("scene.json").unwrap()).unwrap();

    let json::Value::Object(map) = &mut scene else {
        panic!("scene.json is an object")
    };
    map.insert("format_version".into(), json::Value::String("1.7.0".into()));
    map.insert("depth_of_field".into(), json::Value::Number(2.8));
    if let Some(json::Value::Array(nodes)) = map.get_mut("tree") {
        if let Some(json::Value::Object(node)) = nodes.first_mut() {
            node.insert(
                "surface_finish".into(),
                json::Value::String("bead blast".into()),
            );
        }
    }

    let mut out = ZipWriter::new();
    for name in archive.names() {
        if name == "scene.json" {
            out.add(name.clone(), json_write::to_string(&scene).into_bytes());
        } else {
            out.add(name.clone(), archive.get(name).unwrap().to_vec());
        }
    }
    out.add("animation.json", br#"{"tracks":[]}"#.to_vec());
    out.finish()
}

/// §4.4: "Newer major: refuse with a clear message."
#[test]
fn a_newer_major_version_is_refused_by_name() {
    let document = imported_and_reorganized();
    let bytes = write(&document, &Preserved::default());
    let bumped = with_version(&bytes, "2.0.0");

    match read(&bumped) {
        Err(FormatError::TooNew { file, supported }) => {
            assert_eq!(file, "2.0.0");
            assert_eq!(supported, "1.0.0");
        }
        other => panic!("expected a refusal, got {:?}", other.map(|l| l.notes)),
    }
}

/// An older major version runs the migration hook and says so.
#[test]
fn an_older_major_version_logs_its_migration() {
    let document = imported_and_reorganized();
    let bytes = write(&document, &Preserved::default());
    let loaded = read(&with_version(&bytes, "0.9.0")).expect("an older file must load");
    assert!(
        loaded
            .notes
            .iter()
            .any(|n| n.contains("migrated from format 0.9.0")),
        "{:?}",
        loaded.notes
    );
}

fn with_version(bytes: &[u8], version: &str) -> Vec<u8> {
    use tequila_format::json;
    use tequila_format::json_write;
    use tequila_format::zip::{ZipArchive, ZipWriter};

    let archive = ZipArchive::read(bytes).unwrap();
    let mut scene = json::parse(archive.get("scene.json").unwrap()).unwrap();
    let json::Value::Object(map) = &mut scene else {
        panic!()
    };
    map.insert(
        "format_version".into(),
        json::Value::String(version.to_string()),
    );

    let mut out = ZipWriter::new();
    for name in archive.names() {
        if name == "scene.json" {
            out.add(name.clone(), json_write::to_string(&scene).into_bytes());
        } else {
            out.add(name.clone(), archive.get(name).unwrap().to_vec());
        }
    }
    out.finish()
}

/// §4.2: "Reject-with-explanation beats silently misparsing." A scene whose
/// cross-references do not hold together must not load as a broken document.
#[test]
fn an_inconsistent_scene_is_refused_rather_than_half_loaded() {
    let document = imported_and_reorganized();
    let bytes = write(&document, &Preserved::default());

    let broken = mutate_scene(&bytes, &|map| {
        // A node claiming a mesh that is not in the archive.
        if let Some(tequila_format::json::Value::Array(nodes)) = map.get_mut("tree") {
            for node in nodes.iter_mut() {
                if let tequila_format::json::Value::Object(fields) = node {
                    if fields.get("kind").and_then(|v| v.as_str()) == Some("Part") {
                        fields.insert(
                            "mesh".into(),
                            tequila_format::json::Value::String("m_deadbeef".into()),
                        );
                        break;
                    }
                }
            }
        }
    });
    let error = read(&broken).unwrap_err();
    assert!(
        error.to_string().contains("missing mesh"),
        "unhelpful message: {error}"
    );

    // A parent/child disagreement, which would make a walk down and a walk up
    // see different scenes.
    let broken = mutate_scene(&bytes, &|map| {
        if let Some(tequila_format::json::Value::Array(nodes)) = map.get_mut("tree") {
            if let Some(tequila_format::json::Value::Object(fields)) = nodes.get_mut(1) {
                fields.insert(
                    "children".into(),
                    tequila_format::json::Value::Array(vec![
                        tequila_format::json::Value::Number(999.0),
                    ]),
                );
            }
        }
    });
    let error = read(&broken).unwrap_err();
    assert!(
        error.to_string().contains("999"),
        "unhelpful message: {error}"
    );
}

fn mutate_scene(
    bytes: &[u8],
    edit: &dyn Fn(&mut std::collections::BTreeMap<String, tequila_format::json::Value>),
) -> Vec<u8> {
    use tequila_format::json;
    use tequila_format::json_write;
    use tequila_format::zip::{ZipArchive, ZipWriter};

    let archive = ZipArchive::read(bytes).unwrap();
    let mut scene = json::parse(archive.get("scene.json").unwrap()).unwrap();
    let json::Value::Object(map) = &mut scene else {
        panic!()
    };
    edit(map);

    let mut out = ZipWriter::new();
    for name in archive.names() {
        if name == "scene.json" {
            out.add(name.clone(), json_write::to_string(&scene).into_bytes());
        } else {
            out.add(name.clone(), archive.get(name).unwrap().to_vec());
        }
    }
    out.finish()
}

/// The archive members are the ones §4.1 lists, in the places it puts them.
#[test]
fn the_archive_has_the_layout_the_specification_describes() {
    use tequila_format::zip::ZipArchive;

    let document = imported_and_reorganized();
    let archive = ZipArchive::read(&write(&document, &Preserved::default())).unwrap();

    assert!(archive.contains("manifest.json"));
    assert!(archive.contains("scene.json"));
    assert!(
        archive
            .names()
            .iter()
            .any(|n| n.starts_with("geometry/") && n.ends_with(".fsmesh")),
        "geometry is not split out: {:?}",
        archive.names()
    );
    assert!(
        archive
            .names()
            .iter()
            .any(|n| n.starts_with("materials/") && n.ends_with(".json")),
        "materials are not split out: {:?}",
        archive.names()
    );

    // scene.json must stay human-readable and diffable, which is §4.1's whole
    // reason for the split.
    let scene = String::from_utf8(archive.get("scene.json").unwrap().to_vec()).unwrap();
    assert!(scene.contains("\n  \""), "scene.json is not pretty-printed");
    assert!(scene.contains("\"Housing, upper\""));
}

/// A damaged file must be reported, never partially loaded.
#[test]
fn a_damaged_file_is_refused() {
    let document = imported_and_reorganized();
    let bytes = write(&document, &Preserved::default());

    // Every single-byte truncation.
    for cut in [0, 1, 32, bytes.len() / 2, bytes.len() - 1] {
        assert!(read(&bytes[..cut]).is_err(), "truncating to {cut} loaded");
    }

    // A flipped bit anywhere in a member is caught by the archive checksum.
    let mut damaged = bytes.clone();
    let at = damaged.len() / 3;
    damaged[at] ^= 0xff;
    assert!(read(&damaged).is_err(), "a corrupted file loaded");
}

/// An empty document is a real case — File > New, then Save — and its round
/// trip must hold too.
#[test]
fn an_empty_document_round_trips() {
    let document = SceneDocument::new();
    let first = write(&document, &Preserved::default());
    let reopened = read(&first).unwrap();

    assert!(reopened.document.difference_from(&document).is_none());
    assert_eq!(first, write(&reopened.document, &reopened.preserved));
}

/// Every environment parameter survives a save and a reopen, with a value that
/// is not its default.
///
/// Both the writer and the reader are driven by `EnvParam::ALL`, so a new
/// control is meant to be carried automatically — and two doc comments in the
/// codebase said so, each naming a test that checked it. Neither test existed.
/// A claim about what is safe, with a named test behind it that was never
/// written, is worse than no claim: it is the reason nobody looked.
///
/// The non-default value matters. A round trip that wrote nothing, read
/// nothing, and left the field at its default would pass against defaults and
/// silently drop every setting a user had changed — which is precisely the
/// failure this is for.
#[test]
fn every_environment_parameter_survives_a_round_trip() {
    use tequila_scene::command::{EnvParam, EnvValue};
    use tequila_scene::document::BackgroundMode;

    let mut document = SceneDocument::new();

    // A value distinguishable from the default, per parameter kind.
    let changed = |param: EnvParam, current: &EnvValue| -> EnvValue {
        match current {
            EnvValue::Scalar(v) => {
                // Inside the parameter's own range, so it is not clamped back.
                let (low, high) = param.ui().range;
                let candidate = if *v == low { high } else { low };
                EnvValue::Scalar(if candidate == *v { v + 0.25 } else { candidate })
            }
            EnvValue::Flag(v) => EnvValue::Flag(!v),
            EnvValue::Color(c) => EnvValue::Color(tequila_core::spectrum::spectrum(
                (c.r + 0.3).fract(),
                (c.g + 0.5).fract(),
                (c.b + 0.7).fract(),
            )),
            EnvValue::Mode(m) => EnvValue::Mode(if *m == BackgroundMode::Color {
                BackgroundMode::Backplate
            } else {
                BackgroundMode::Color
            }),
            EnvValue::Path(_) => EnvValue::Path(Some("assets/somewhere/thing.hdr".to_string())),
            // Another of its options.
            EnvValue::Choice(c) => EnvValue::Choice(
                param.choices().iter().map(|(key, _)| *key).find(|key| key != c).expect("a choice of one"),
            ),
        }
    };

    let mut expected = Vec::new();
    for param in EnvParam::ALL {
        let before = param.read(&document.environment);
        let after = changed(param, &before);
        param.write(&mut document.environment, &after);
        expected.push((param, after));
    }

    let reopened = read(&write(&document, &Preserved::default()))
        .expect("the file we just wrote must read");

    for (param, wanted) in expected {
        let got = param.read(&reopened.document.environment);
        assert_eq!(
            got,
            wanted,
            "`{}` did not survive the round trip",
            param.key()
        );
    }
}

/// Variants, model sets and Studios survive a save and a reopen, every
/// optional part of a Studio included — both "show every set" and "leave
/// the set alone", which are different answers.
#[test]
fn studios_survive_a_round_trip() {
    use tequila_scene::studio::{ModelSet, ModelSets, MultiMaterial, Studio};
    let mut document = SceneDocument::new();
    document.multi_materials = vec![MultiMaterial {
        id: 3,
        name: "Colourways".into(),
        variants: vec![tequila_scene::MaterialKey(1), tequila_scene::MaterialKey(2)],
        active: 1,
        parts: vec![NodeId(4), NodeId(9)],
    }];
    document.model_sets = ModelSets {
        sets: vec![
            ModelSet {
                name: "Chassis A".into(),
                nodes: vec![NodeId(2)],
                always_visible: false,
            },
            ModelSet {
                name: "Stage".into(),
                nodes: vec![NodeId(7), NodeId(8)],
                always_visible: true,
            },
        ],
        active: Some(0),
    };
    let mut full = Studio::capture("Hero", &document);
    full.environment.as_mut().unwrap().rotation = 1.5;
    let mut all_sets = Studio {
        name: "Every set".into(),
        camera: None,
        environment: None,
        image_style: None,
        model_set: Some(None),
        variants: Vec::new(),
        // A view: lights switched by name and by layer, the product turned,
        // and the name its image takes.
        lights: vec![
            tequila_scene::studio::LightOverride { target: tequila_scene::studio::LightTarget::Name("Strip L".into()), enabled: false },
            tequila_scene::studio::LightOverride { target: tequila_scene::studio::LightTarget::Layer(2), enabled: true },
        ],
        product_yaw: Some(3.141593),
        filename_suffix: Some("Rear".into()),
    };
    let untouched = Studio {
        model_set: None,
        name: "Leaves the set".into(),
        ..all_sets.clone()
    };
    all_sets.variants = vec![(3, 0)];
    document.studios = vec![full, all_sets, untouched];

    document.product_turn = tequila_scene::studio::ProductTurn { yaw: -0.942478, pivot: [0.01, -0.02] };
    // Each Studio's picture, and one of a Studio since deleted.
    for (index, studio) in document.studios.iter().enumerate() {
        document.studio_pictures.insert(studio.picture_key(), std::sync::Arc::new(format!("picture {index}").into_bytes()));
    }
    document.studio_pictures.insert(0x1234, std::sync::Arc::new(b"gone".to_vec()));

    let bytes = write(&document, &Preserved::default());
    let reopened = read(&bytes).expect("the file we just wrote must read");
    assert_eq!(reopened.document.multi_materials, document.multi_materials);
    assert_eq!(reopened.document.model_sets, document.model_sets);
    assert_eq!(reopened.document.studios, document.studios);
    assert_eq!(reopened.document.product_turn, document.product_turn);
    // Opened again, each Studio finds its own picture under the key it has
    // now; the deleted Studio's was not kept.
    for (index, studio) in reopened.document.studios.iter().enumerate() {
        let picture = reopened.document.studio_pictures.get(studio.picture_key()).map(|p| p.as_slice());
        assert_eq!(picture, Some(format!("picture {index}").as_bytes()), "{} lost its picture", studio.name);
    }
    assert_eq!(reopened.document.studio_pictures.len(), 3, "a deleted Studio's picture was kept");
    assert!(reopened.notes.is_empty(), "the pictures were taken for a newer build's: {:?}", reopened.notes);
    let archive = tequila_format::zip::ZipArchive::read(&bytes).unwrap();
    let mut members: Vec<&str> = archive.names().iter().map(String::as_str).filter(|n| n.starts_with("studios/")).collect();
    members.sort();
    assert_eq!(members.len(), 3);
    assert!(members.iter().all(|m| m.len() == "studios/".len() + 16 + ".png".len()), "{members:?}");
    // And saved again, the same bytes.
    assert_eq!(write(&reopened.document, &reopened.preserved), bytes);
}

/// The configurator survives a save and a reopen: every kind of option, a
/// swatch given and one left to the variant, both kinds of rule, the
/// layout and the configuration on show.
#[test]
fn a_configurator_survives_a_round_trip() {
    use tequila_scene::configurator::{Choice, ConfigOption, Configurator, Drives, Placement, Rule, RuleKind, Style};
    let mut document = SceneDocument::new();
    let choice = |label: &str, target, swatch| Choice { label: label.into(), target, swatch };
    document.configurator = Configurator {
        title: "Kettle K2".into(),
        subtitle: "Choose your finish".into(),
        placement: Placement::Left,
        options: vec![
            ConfigOption {
                id: 3,
                name: "Body".into(),
                drives: Drives::Material { multi_material: 8 },
                choices: vec![choice("Red", 0, Some([0.6, 0.05, 0.04])), choice("Cream", 1, None)],
                style: Style::Swatches,
            },
            ConfigOption { id: 5, name: "Base".into(), drives: Drives::ModelSet, choices: vec![choice("Cord", 0, None), choice("Cordless", 1, None)], style: Style::List },
            ConfigOption { id: 6, name: "View".into(), drives: Drives::Studio, choices: vec![choice("Hero", 2, None)], style: Style::Buttons },
        ],
        rules: vec![
            Rule { option: 3, choice: 1, kind: RuleKind::Excludes, other: 5, other_choice: 0 },
            Rule { option: 5, choice: 1, kind: RuleKind::Requires, other: 6, other_choice: 0 },
        ],
        current: vec![1, 1, 0],
    };
    let reopened = read(&write(&document, &Preserved::default())).expect("the file we just wrote must read");
    assert_eq!(reopened.document.configurator, document.configurator);
}

/// Render layers survive a save and a reopen, a switched-off one included.
#[test]
fn render_layers_survive_a_round_trip() {
    use tequila_scene::render::RenderLayer;
    let mut document = SceneDocument::new();
    document.render.layers = vec![
        RenderLayer {
            name: "Body".into(),
            nodes: vec![NodeId(2), NodeId(5)],
            enabled: true,
        },
        RenderLayer {
            name: "Buttons".into(),
            nodes: vec![NodeId(9)],
            enabled: false,
        },
    ];
    let reopened = read(&write(&document, &Preserved::default())).expect("the file we just wrote must read");
    assert_eq!(reopened.document.render.layers, document.render.layers);
}

/// The finer Cycles controls survive a save and a reopen - the lighting's
/// Light Paths and the render's direct clamp, pixel filter and adaptive
/// threshold - and a project that sets none of them writes no Light Paths
/// at all, so it is the same bytes it always was.
#[test]
fn the_finer_cycles_controls_survive_a_round_trip() {
    use tequila_render_core::settings::{CyclesTransport, IntegratorConfig, LightingSettings, PixelFilter, PixelFilterKind};
    let plain = SceneDocument::new();
    let text = write(&plain, &Preserved::default());
    assert!(!String::from_utf8_lossy(&text).contains("\"cycles\""), "Light Paths written for a project that sets none");

    let mut document = SceneDocument::new();
    let mut custom = IntegratorConfig { max_bounces: 16, max_transmission_bounces: 12, ..IntegratorConfig::product() };
    custom.cycles = CyclesTransport {
        diffuse_bounces: Some(4),
        glossy_bounces: Some(8),
        transparent_bounces: Some(16),
        volume_bounces: Some(0),
        filter_glossy: Some(0.5),
        caustics_reflective: Some(false),
        caustics_refractive: Some(true),
    };
    document.lighting = LightingSettings { preset: None, custom };
    document.render.clamp_direct = Some(0.0);
    document.render.clamp_indirect = Some(10.0);
    document.render.pixel_filter = Some(PixelFilter { kind: PixelFilterKind::BlackmanHarris, width: 1.5 });
    document.render.adaptive_threshold = Some(0.01);
    let reopened = read(&write(&document, &Preserved::default())).expect("the file we just wrote must read");
    assert_eq!(reopened.document.lighting.custom.cycles, document.lighting.custom.cycles);
    assert_eq!(reopened.document.render, document.render);
}

/// Manifold caustics survive a save and a reopen; and a project with the
/// photons every project had before there was a choice writes no method at
/// all, so it is the same bytes it always was and reads back as photons.
#[test]
fn the_caustics_method_survives_a_round_trip() {
    use tequila_render_core::settings::{CausticsMethod, IntegratorConfig, LightingSettings};
    let mut document = SceneDocument::new();
    document.lighting = LightingSettings { preset: None, custom: IntegratorConfig { caustics: true, ..IntegratorConfig::product() } };
    let text = write(&document, &Preserved::default());
    assert!(!String::from_utf8_lossy(&text).contains("caustics_method"), "a method written for photons");
    let reopened = read(&text).expect("the file we just wrote must read");
    assert_eq!(reopened.document.lighting.custom.caustics_method, CausticsMethod::Photons);

    document.lighting.custom.caustics_method = CausticsMethod::Manifold;
    let reopened = read(&write(&document, &Preserved::default())).expect("the file we just wrote must read");
    assert!(reopened.document.lighting.custom.manifold_caustics(), "manifold caustics came back as {:?}", reopened.document.lighting.custom.caustics_method);
}

/// Measurements survive a save and a reopen, ends on parts and in the
/// world alike, hidden ones included.
#[test]
fn measurements_survive_a_round_trip() {
    use tequila_scene::measure::{Anchor, Measurement};
    let mut document = SceneDocument::new();
    document.measurements = vec![
        Measurement::new(
            Anchor {
                node: Some(NodeId(3)),
                point: vec3(0.125, -2.5, 7.0),
            },
            Anchor {
                node: None,
                point: vec3(1.0, 2.0, 3.0),
            },
        ),
        Measurement {
            visible: false,
            ..Measurement::new(
                Anchor {
                    node: None,
                    point: vec3(0.0, 0.0, 0.0),
                },
                Anchor {
                    node: Some(NodeId(1)),
                    point: vec3(-1.0, 0.0, 0.5),
                },
            )
        },
    ];
    let reopened = read(&write(&document, &Preserved::default())).expect("the file we just wrote must read");
    assert_eq!(reopened.document.measurements, document.measurements);

    // And none written for none, so an older project's bytes are unchanged.
    let empty = write(&SceneDocument::new(), &Preserved::default());
    let archive = tequila_format::zip::ZipArchive::read(&empty).unwrap();
    let scene = String::from_utf8_lossy(archive.get("scene.json").unwrap()).into_owned();
    assert!(!scene.contains("measurements"));
}

/// A cutaway node survives a save and a reopen: its shape, its switch, its
/// cap colour, and its placement.
#[test]
fn a_cutaway_survives_a_round_trip() {
    use tequila_scene::cutaway::{CapStyle, CutShape, CutawaySettings};
    let mut document = SceneDocument::new();
    let mut bus = tequila_scene::CommandBus::new();
    let settings = CutawaySettings {
        shape: CutShape::Cylinder,
        cap: CapStyle::Color(tequila_core::spectrum::Spectrum { r: 0.7, g: 0.1, b: 0.2 }),
        enabled: false,
    };
    bus.apply(
        &mut document,
        tequila_scene::Command::AddCutaway {
            parent: None,
            name: "Bore".into(),
            settings: Box::new(settings.clone()),
            transform: Transform::translation(vec3(0.5, 1.0, -2.0)),
        },
    )
    .unwrap();

    let reopened = read(&write(&document, &Preserved::default())).expect("the file we just wrote must read");
    assert!(
        reopened.document.difference_from(&document).is_none(),
        "{:?}",
        reopened.document.difference_from(&document)
    );
    // Read as ours, not as a newer build's field kept for it.
    assert!(reopened.notes.is_empty(), "{:?}", reopened.notes);
    let node = reopened
        .document
        .tree
        .iter()
        .find(|n| n.name == "Bore")
        .expect("the cutaway came back");
    assert_eq!(
        node.kind,
        tequila_scene::tree::NodeKind::Cutaway {
            settings: Box::new(settings)
        }
    );
}

/// All three kinds of pin survive a save and a reopen, each with the fields
/// that only it has: an image pin's picture, a gradient's stops and shape,
/// and the blend and lighting switches that make a backdrop a backdrop.
#[test]
fn every_kind_of_pin_survives_a_round_trip() {
    use tequila_core::spectrum::Spectrum;
    use tequila_render_core::pins::{direction_from, GradientStop, Pin, PinKind};

    let mut document = SceneDocument::new();
    let mut linear = Pin::backdrop_gradient(Spectrum::splat(0.05), Spectrum::splat(0.6));
    linear.kind = PinKind::Gradient {
        stops: vec![
            GradientStop {
                t: 0.2,
                color: Spectrum { r: 0.1, g: 0.2, b: 0.3 },
            },
            GradientStop {
                t: 0.5,
                color: Spectrum { r: 0.9, g: 0.8, b: 0.7 },
            },
            GradientStop {
                t: 0.95,
                color: Spectrum::splat(0.4),
            },
        ],
        radial: false,
    };
    document.environment.pins = vec![
        tequila_render_core::pins::softbox("Key", 40.0, 30.0, 0.8, 0.5, 12.0),
        Pin::image("Window", "assets/window.exr", direction_from(1.0, 0.3), 0.7),
        Pin::backdrop_gradient(Spectrum::splat(0.02), Spectrum { r: 0.3, g: 0.35, b: 0.4 }),
        linear,
    ];

    let reopened = read(&write(&document, &Preserved::default())).expect("the file we just wrote must read");
    assert_eq!(reopened.document.environment.pins, document.environment.pins);
}

/// Every procedural survives a save and a reopen, with parameters that are not
/// its defaults.
///
/// The non-default values are the point. A writer and a reader that both
/// dropped the parameters would pass a defaults-only test and silently reset
/// every procedural a person had tuned — which is the same failure the
/// environment round-trip guards against, in a place that had no guard at all.
#[test]
fn every_procedural_survives_a_round_trip() {
    use tequila_materials::material_type::Param;
    use tequila_texture::noise::{Basis, Fractal, Metric};
    use tequila_texture::procedural::{Axis, CellOutput, HoleShape, Procedural, WeavePattern};

    let tuned = [
        Procedural::Noise {
            fractal: Fractal {
                octaves: 7,
                lacunarity: 2.7,
                gain: 0.37,
                basis: Basis::Value,
            },
            frequency: 13.5,
        },
        Procedural::Cellular {
            metric: Metric::Chebyshev,
            output: CellOutput::Edges,
            frequency: 21.0,
        },
        Procedural::Scratches {
            frequency: 11.0,
            width: 0.11,
            density: 0.42,
            spread: 0.17,
        },
        Procedural::Brushed {
            frequency: 95.0,
            stretch: 23.0,
        },
        // Every field off its default, including the axis and the whole
        // fractal block — a writer that dropped the fractal would still round
        // -trip a marble whose fractal happened to be the default one.
        Procedural::Marble {
            axis: Axis::Z,
            frequency: 7.25,
            distortion: 4.5,
            fractal: Fractal {
                octaves: 6,
                lacunarity: 2.3,
                gain: 0.61,
                basis: Basis::Value,
            },
        },
        Procedural::Wood {
            axis: Axis::X,
            frequency: 14.0,
            distortion: 0.82,
            grain: 0.55,
            fractal: Fractal {
                octaves: 2,
                lacunarity: 3.1,
                gain: 0.44,
                basis: Basis::Value,
            },
        },
        Procedural::WoodAdvanced {
            axis: Axis::Z,
            frequency: 11.0,
            distortion: 0.44,
            grain: 0.15,
            fractal: Fractal {
                octaves: 4,
                lacunarity: 2.3,
                gain: 0.61,
                basis: Basis::Perlin,
            },
            ring_variation: 0.72,
            latewood: 0.21,
            contrast: 0.37,
            flecks: 0.63,
            knots: 0.18,
            board_width: 0.42,
        },
        Procedural::NoiseTexture {
            basis: Basis::Value,
            frequency: 17.0,
            contrast: 2.5,
            bias: -0.15,
        },
        Procedural::Ridged {
            fractal: Fractal {
                octaves: 3,
                lacunarity: 2.2,
                gain: 0.7,
                basis: Basis::Value,
            },
            frequency: 5.5,
        },
        Procedural::Granite {
            frequency: 12.5,
            speckle: 0.33,
            fine: 0.61,
        },
        Procedural::Leather {
            frequency: 31.0,
            crack_width: 0.07,
            wrinkle: 0.45,
        },
        Procedural::Spots {
            frequency: 6.5,
            coverage: 0.72,
            variance: 0.55,
            softness: 0.31,
        },
        Procedural::Camouflage {
            frequency: 2.25,
            layers: 3,
        },
        Procedural::Contour {
            axis: Axis::Z,
            frequency: 7.0,
            width: 0.18,
            softness: 0.12,
            distortion: 1.4,
        },
        Procedural::BrushedRadial {
            axis: Axis::X,
            frequency: 150.0,
            stretch: 35.0,
        },
        Procedural::Weave {
            pattern: WeavePattern::Satin,
            frequency: 55.0,
            width: 0.7,
            variance: 0.4,
        },
        Procedural::Mesh {
            shape: HoleShape::Hex,
            frequency: 14.0,
            size: 0.45,
            softness: 0.2,
        },
        Procedural::WearScratches(tequila_texture::wear::Scratches {
            frequency: 33.0,
            density: 0.71,
            length: 0.55,
            length_variation: 0.25,
            width: 0.0071,
            taper: 0.35,
            fade: 0.45,
            bend: 0.6,
            wobble: 0.15,
            direction: tequila_texture::wear::ScratchDirection::Swirl,
            spread: 0.12,
            depth_variation: 0.3,
            layers: 3,
        }),
        Procedural::Dust(tequila_texture::wear::Dust { frequency: 17.0, amount: 0.65, patchiness: 0.8, specks: 0.3, speck_frequency: 1300.0, up_bias: 0.4 }),
        Procedural::Fingerprints(tequila_texture::wear::Fingerprints { frequency: 31.0, prints: 0.8, smears: 0.55, ridges: 0.35, softness: 0.65 }),
        Procedural::Scuffs(tequila_texture::wear::Scuffs { frequency: 9.0, coverage: 0.62, stretch: 0.85, streaks: 0.2, softness: 0.3 }),
        Procedural::EdgeWear(tequila_texture::wear::EdgeWear { radius: 0.0035, amount: 0.7, breakup: 0.25, frequency: 410.0, softness: 0.55 }),
    ];
    // One of every kind, so a kind added without a writer and reader fails
    // here rather than resetting to noise the first time a file is reopened.
    let kinds: std::collections::BTreeSet<&str> = tuned.iter().map(|p| p.key()).collect();
    assert_eq!(kinds.len(), Procedural::catalog().len(), "a procedural kind is missing from this test");

    for procedural in tuned {
        let mut document = SceneDocument::new();
        let mut bus = CommandBus::new();
        let key = document
            .materials
            .insert(tequila_scene::material::MaterialDefinition::new(
                "Tuned",
                tequila_materials::material_type::MaterialType::Metal,
                Default::default(),
            ));
        bus.apply(
            &mut document,
            Command::SetParameterProcedural {
                material: key,
                param: Param::SpecularRoughness,
                procedural: Some(Box::new(procedural)),
                seed: 4242,
            },
        )
        .expect("attach");

        let reopened = read(&write(&document, &Preserved::default()))
            .expect("the file we just wrote must read");
        let graph = &reopened
            .document
            .materials
            .get(key)
            .expect("the material survives")
            .graph;

        let (read_back, seed) =
            tequila_scene::command::procedural_of(graph, Param::SpecularRoughness)
                .unwrap_or_else(|| panic!("{} lost its procedural", procedural.label()));
        assert_eq!(
            read_back,
            procedural,
            "{} came back changed",
            procedural.label()
        );
        assert_eq!(seed, 4242, "{} lost its seed", procedural.label());
    }
}

/// A wear pattern written by a version that had fewer of its settings - or
/// none, only its kind - reads with each missing setting at the pattern's
/// own default, rather than failing or turning to noise.
#[test]
fn a_wear_pattern_missing_settings_reads_with_their_defaults() {
    use tequila_texture::procedural::Procedural;
    use tequila_texture::wear::{Dust, EdgeWear, ScratchDirection, Scratches, Scuffs, Fingerprints};
    let read = |text: &str| tequila_format::procedural_from_json(&tequila_format::json::parse(text.as_bytes()).expect("json")).expect("a procedural");
    assert_eq!(read(r#"{"kind": "wear_scratches"}"#), Procedural::WearScratches(Scratches::default()));
    assert_eq!(
        read(r#"{"kind": "wear_scratches", "frequency": 12, "direction": "y"}"#),
        Procedural::WearScratches(Scratches { frequency: 12.0, direction: ScratchDirection::AlongY, ..Scratches::default() })
    );
    // A direction this version does not know is the default one.
    assert_eq!(read(r#"{"kind": "wear_scratches", "direction": "sideways"}"#), Procedural::WearScratches(Scratches::default()));
    assert_eq!(read(r#"{"kind": "dust", "amount": 0.9}"#), Procedural::Dust(Dust { amount: 0.9, ..Dust::default() }));
    assert_eq!(read(r#"{"kind": "fingerprints"}"#), Procedural::Fingerprints(Fingerprints::default()));
    assert_eq!(read(r#"{"kind": "scuffs"}"#), Procedural::Scuffs(Scuffs::default()));
    assert_eq!(read(r#"{"kind": "edge_wear"}"#), Procedural::EdgeWear(EdgeWear::default()));
}

/// A procedural on a *colour* parameter gets a ramp between the two, and both
/// survive a round trip.
///
/// The ramp is inserted on the user's behalf rather than asked for, so it is
/// exactly the kind of machinery that can go missing without anybody noticing
/// until a saved wood material reopens as a grey field.
#[test]
fn a_colour_procedural_keeps_its_ramp() {
    use tequila_materials::material_type::Param;
    use tequila_texture::gradient::Gradient;
    use tequila_texture::procedural::Procedural;

    let mut document = SceneDocument::new();
    let mut bus = CommandBus::new();
    let key = document
        .materials
        .insert(tequila_scene::material::MaterialDefinition::new(
            "Grained",
            tequila_materials::material_type::MaterialType::Plastic,
            Default::default(),
        ));

    bus.apply(
        &mut document,
        Command::SetParameterProcedural {
            material: key,
            param: Param::BaseColor,
            procedural: Some(Box::new(Procedural::default())),
            seed: 17,
        },
    )
    .expect("attach");

    // A ramp appeared, unasked for, because a colour needs one.
    let graph = &document.materials.get(key).unwrap().graph;
    assert!(
        tequila_scene::command::gradient_of(graph, Param::BaseColor).is_some(),
        "a colour parameter got a procedural with no ramp to read it through"
    );
    // And the procedural is still findable *through* it.
    assert!(
        tequila_scene::command::procedural_of(graph, Param::BaseColor).is_some(),
        "the ramp hid the procedural behind it"
    );

    let wood = Gradient::presets()
        .into_iter()
        .find(|(name, _)| *name == "Wood")
        .map(|(_, g)| g)
        .expect("the Wood preset");
    bus.apply(
        &mut document,
        Command::SetParameterGradient {
            material: key,
            param: Param::BaseColor,
            gradient: Box::new(wood.clone()),
        },
    )
    .expect("set the ramp");

    let reopened =
        read(&write(&document, &Preserved::default())).expect("the file we just wrote must read");
    let graph = &reopened.document.materials.get(key).unwrap().graph;
    assert_eq!(
        tequila_scene::command::gradient_of(graph, Param::BaseColor),
        Some(wood),
        "the ramp did not survive the round trip"
    );

    // A scalar parameter gets no ramp: one number is the whole answer there,
    // and a ramp would be a control with nothing to do.
    bus.apply(
        &mut document,
        Command::SetParameterProcedural {
            material: key,
            param: Param::SpecularRoughness,
            procedural: Some(Box::new(Procedural::default())),
            seed: 17,
        },
    )
    .expect("attach");
    let graph = &document.materials.get(key).unwrap().graph;
    assert!(
        tequila_scene::command::gradient_of(graph, Param::SpecularRoughness).is_none(),
        "a roughness was given a colour ramp"
    );
}

/// A CAD source kept with the project is saved while a model names it and
/// read back as it was; one no model names any more is left out.
#[test]
fn kept_cad_sources_survive_a_round_trip_while_named() {
    use tequila_scene::document::{Sources, BREP};
    let mut document = SceneDocument::new();
    let named = b"ISO-10303-21; named".to_vec();
    let orphan = b"ISO-10303-21; orphan".to_vec();
    let (named_id, orphan_id) = (Sources::id_of(&named), Sources::id_of(&orphan));
    document.sources.insert(named_id.clone(), std::sync::Arc::new(named.clone()));
    document.sources.insert(orphan_id.clone(), std::sync::Arc::new(orphan));
    let mut bus = tequila_scene::CommandBus::new();
    bus.apply(&mut document, tequila_scene::Command::AddGroup { parent: None, name: "Model".into() }).unwrap();
    let group = document.tree.roots()[0];
    bus.apply(&mut document, tequila_scene::Command::SetMetadata { node: group, key: BREP.into(), value: Some(named_id.clone()) }).unwrap();

    // An IGES file, kept as one.
    let iges = format!("{:<72}S{:>7}\n", "IGES source", 1).into_bytes();
    let iges_id = Sources::id_of(&iges);
    document.sources.insert(iges_id.clone(), std::sync::Arc::new(iges.clone()));
    bus.apply(&mut document, tequila_scene::Command::AddGroup { parent: None, name: "Surfaces".into() }).unwrap();
    let second = document.tree.roots()[1];
    bus.apply(&mut document, tequila_scene::Command::SetMetadata { node: second, key: BREP.into(), value: Some(iges_id.clone()) }).unwrap();

    // A Rhino file, kept as one.
    let rhino = b"3D Geometry File Format       70 and the rest".to_vec();
    let rhino_id = Sources::id_of(&rhino);
    document.sources.insert(rhino_id.clone(), std::sync::Arc::new(rhino.clone()));
    bus.apply(&mut document, tequila_scene::Command::AddGroup { parent: None, name: "Rhino".into() }).unwrap();
    let third = document.tree.roots()[2];
    bus.apply(&mut document, tequila_scene::Command::SetMetadata { node: third, key: BREP.into(), value: Some(rhino_id.clone()) }).unwrap();
    let written = write(&document, &Preserved::default());
    let members = tequila_format::zip::ZipArchive::read(&written).unwrap();
    assert!(members.names().iter().any(|n| *n == format!("sources/{rhino_id}.3dm")), "named for what it is");

    let reopened = read(&written).expect("the file we just wrote must read");
    assert_eq!(reopened.document.sources.get(&named_id).map(|b| b.as_slice()), Some(named.as_slice()));
    assert_eq!(reopened.document.sources.get(&iges_id).map(|b| b.as_slice()), Some(iges.as_slice()));
    assert_eq!(reopened.document.sources.get(&rhino_id).map(|b| b.as_slice()), Some(rhino.as_slice()));
    assert!(reopened.document.sources.get(&orphan_id).is_none(), "a source no model names was kept");
    assert!(reopened.preserved.is_empty(), "the source came back as an unknown member");
}

/// A model of three parts as a CAD import leaves it: the housing on two
/// layers (one with a comma in its name) and a part number, the pin on a
/// switched-off layer and hidden, the screw on none.
fn with_cad_layers(metadata_layer: Option<&str>) -> SceneDocument {
    use tequila_scene::command::{reserve_keys, ImportPayload};
    use tequila_scene::tree::{NodeKind, SceneNode};
    let mut document = SceneDocument::new();
    let mesh = tequila_scene::Mesh::new(vec![vec3(0.0, 0.0, 0.0), vec3(1.0, 0.0, 0.0), vec3(0.0, 1.0, 0.0)], vec![0, 1, 2]);
    let (meshes, _, ids) = reserve_keys(&document, 1, 0, 4);
    let mut root = SceneNode::new(ids[0], "Model", NodeKind::Group);
    root.children = ids[1..].to_vec();
    let mut nodes = vec![root];
    for (index, name, layers) in [(1, "Housing", vec!["Outer", "Shell, inner"]), (2, "Pin", vec!["Construction"]), (3, "Screw", vec![])] {
        let mut node = SceneNode::new(ids[index], name, NodeKind::Part { mesh: meshes[0] });
        node.parent = Some(ids[0]);
        node.layers = layers.into_iter().map(String::from).collect();
        node.visible = name != "Pin";
        if name == "Housing" {
            node.metadata.insert("Part number".into(), "PN-1042".into());
        }
        if let (Some(value), "Screw") = (metadata_layer, name) {
            node.metadata.insert("Layer".into(), value.into());
        }
        nodes.push(node);
    }
    let payload = ImportPayload { meshes: vec![(meshes[0], mesh.into())], textures: Vec::new(), materials: Vec::new(), nodes, roots: vec![ids[0]] };
    CommandBus::new().apply(&mut document, Command::Import { payload: Box::new(payload) }).unwrap();
    document
}

/// A part's CAD layers and metadata survive a save and a reopen, in their
/// order and with their commas, and the second save is the first's bytes.
/// A part on no layer writes none, so a project without layers is the file
/// it always was.
#[test]
fn cad_layers_and_metadata_survive_a_round_trip() {
    let document = with_cad_layers(None);
    let first = write(&document, &Preserved::default());
    let reopened = read(&first).expect("the file we just wrote must read");
    let layers = |document: &SceneDocument, name: &str| document.tree.iter().find(|n| n.name == name).unwrap().layers.clone();
    assert_eq!(layers(&reopened.document, "Housing"), ["Outer", "Shell, inner"]);
    assert_eq!(layers(&reopened.document, "Pin"), ["Construction"]);
    assert!(layers(&reopened.document, "Screw").is_empty());
    let housing = reopened.document.tree.iter().find(|n| n.name == "Housing").unwrap();
    assert_eq!(housing.metadata.get("Part number").map(String::as_str), Some("PN-1042"));
    assert_eq!(reopened.document.difference_from(&document), None);
    assert!(reopened.preserved.is_empty() && reopened.notes.is_empty(), "{:?}", reopened.notes);
    assert!(write(&reopened.document, &reopened.preserved) == first, "the second save differs");

    let shown: Vec<(String, tequila_scene::layers::Shown)> =
        tequila_scene::layers::layers(&reopened.document).into_iter().map(|l| (l.name.clone(), l.shown())).collect();
    use tequila_scene::layers::Shown;
    assert_eq!(shown, [("Outer".into(), Shown::All), ("Shell, inner".into(), Shown::All), ("Construction".into(), Shown::None)]);

    let scene = tequila_format::json::parse(tequila_format::zip::ZipArchive::read(&first).unwrap().get("scene.json").unwrap()).unwrap();
    let written: Vec<bool> = scene.get("tree").unwrap().as_array().iter().map(|n| n.get("layers").is_some()).collect();
    assert_eq!(written, [false, true, true, false], "only the parts on a layer write one");
}

/// A project saved before layers had their own field kept them as the
/// metadata field `Layer`, joined with commas: it opens with them as
/// layers, where the Layers list shows them and a search still finds them.
#[test]
fn a_project_that_kept_its_layers_as_metadata_opens_with_them_as_layers() {
    let old = with_cad_layers(Some("Hardware, Fasteners"));
    let reopened = read(&write(&old, &Preserved::default())).expect("reads");
    let screw = reopened.document.tree.iter().find(|n| n.name == "Screw").unwrap();
    assert_eq!(screw.layers, ["Hardware", "Fasteners"]);
    assert!(!screw.metadata.contains_key("Layer"), "{:?}", screw.metadata);
    let query = tequila_scene::metadata::Query::parse("Layer = Fasteners").unwrap();
    assert_eq!(tequila_scene::metadata::find(&reopened.document, &query), [screw.id]);
}

/// A part's rays set back to the default after a reopen stay the default:
/// kept as a field the reader did not know, the old rays came back.
#[test]
fn rays_set_back_to_the_default_stay_so_through_a_save() {
    let document = with_cad_layers(None);
    let screw = document.tree.iter().find(|n| n.name == "Screw").unwrap().id;
    let mut document = document;
    let mut bus = CommandBus::new();
    let glossless = tequila_scene::tree::Rays { glossy: false, ..Default::default() };
    bus.apply(&mut document, Command::set_rays(screw, glossless)).unwrap();
    let mut reopened = read(&write(&document, &Preserved::default())).unwrap();
    assert_eq!(reopened.document.tree.get(screw).unwrap().rays, glossless);
    bus.apply(&mut reopened.document, Command::set_rays(screw, Default::default())).unwrap();
    let again = read(&write(&reopened.document, &reopened.preserved)).unwrap();
    assert!(again.document.tree.get(screw).unwrap().rays.is_default());
}

/// A part's UV guides survive a save and a reopen, in their order, through
/// the command that lays them down; the second save is the first's bytes.
/// A part without guides writes none, so a project nobody laid one down in
/// is the file it always was. Undone, the part has none again.
#[test]
fn uv_guides_survive_a_round_trip() {
    use tequila_scene::guides::{GuideAxis, UvGuide};
    let mut document = with_cad_layers(None);
    let housing = document.tree.iter().find(|n| n.name == "Housing").unwrap().id;
    let model = document.tree.iter().find(|n| n.name == "Model").unwrap().id;
    let before = write(&document, &Preserved::default());
    let guides = vec![UvGuide::new(GuideAxis::U, 0.25), UvGuide::new(GuideAxis::V, 0.625), UvGuide::new(GuideAxis::U, -0.125)];
    let mut bus = CommandBus::new();
    bus.apply(&mut document, Command::SetUvGuides { node: housing, guides: guides.clone() }).unwrap();
    assert!(
        bus.apply(&mut document, Command::SetUvGuides { node: model, guides: guides.clone() }).is_err(),
        "a group has no UV layout to put guides on"
    );
    assert!(bus
        .apply(&mut document, Command::SetUvGuides { node: housing, guides: vec![UvGuide::new(GuideAxis::V, f32::INFINITY)] })
        .is_err());

    let first = write(&document, &Preserved::default());
    let reopened = read(&first).expect("the file we just wrote must read");
    assert_eq!(reopened.document.tree.get(housing).unwrap().uv_guides, guides);
    assert_eq!(reopened.document.difference_from(&document), None);
    assert!(reopened.preserved.is_empty() && reopened.notes.is_empty(), "{:?}", reopened.notes);
    assert!(write(&reopened.document, &reopened.preserved) == first, "the second save differs");

    let scene = tequila_format::json::parse(tequila_format::zip::ZipArchive::read(&first).unwrap().get("scene.json").unwrap()).unwrap();
    let written: Vec<bool> = scene.get("tree").unwrap().as_array().iter().map(|n| n.get("uv_guides").is_some()).collect();
    assert_eq!(written, [false, true, false, false], "only the part with guides writes them");
    let entries = scene.get("tree").unwrap().as_array()[1].get("uv_guides").unwrap().as_array().to_vec();
    let entry = |i: usize, axis: &str| entries[i].get(axis).and_then(|v| v.as_f32());
    assert_eq!((entry(0, "u"), entry(1, "v"), entry(2, "u")), (Some(0.25), Some(0.625), Some(-0.125)), "each guide is its axis and its place");

    bus.undo(&mut document).unwrap();
    assert!(document.tree.get(housing).unwrap().uv_guides.is_empty());
    assert!(write(&document, &Preserved::default()) == before, "with the guides undone, the file is as it was");

    // A guide that is not one axis and a place is refused by name.
    let text = String::from_utf8_lossy(tequila_format::zip::ZipArchive::read(&first).unwrap().get("scene.json").unwrap()).into_owned();
    assert!(text.contains("\"u\": 0.25"), "{text}");
    let bad = text.replacen("\"u\": 0.25", "\"w\": 0.25", 1);
    let archive = tequila_format::zip::ZipArchive::read(&first).unwrap();
    let mut out = tequila_format::zip::ZipWriter::new();
    for name in archive.names() {
        let bytes = if name == "scene.json" { bad.clone().into_bytes() } else { archive.get(name).unwrap().to_vec() };
        out.add(name.clone(), bytes);
    }
    let error = read(&out.finish()).err().expect("an unknown axis is refused");
    assert!(error.to_string().contains("UV guide"), "{error}");
}

/// A part's UV pins survive a save and a reopen, set by set, through the
/// command that puts them down; the second save is the first's bytes, and
/// a part without pins writes none. The layout's own edits carry them -
/// a set copied takes its pins, a set deleted takes them away, an unwrap
/// numbers the vertices anew and the pins go with them - and undo puts
/// each back.
#[test]
fn uv_pins_survive_a_round_trip_and_follow_their_sets() {
    use tequila_scene::command::{reserve_keys, ImportPayload};
    use tequila_scene::tree::{NodeKind, SceneNode};
    use tequila_scene::uv::UvPins;
    let mut document = SceneDocument::new();
    let mut mesh = tequila_scene::Mesh::new(vec![vec3(0.0, 0.0, 0.0), vec3(1.0, 0.0, 0.0), vec3(1.0, 1.0, 0.0), vec3(0.0, 1.0, 0.0)], vec![0, 1, 2, 0, 2, 3]);
    let square = vec![tequila_core::math::vec2(0.0, 1.0), tequila_core::math::vec2(1.0, 1.0), tequila_core::math::vec2(1.0, 0.0), tequila_core::math::vec2(0.0, 0.0)];
    mesh.uv_sets = vec![square.clone(), square.iter().map(|p| *p * 0.5).collect()];
    let (meshes, _, ids) = reserve_keys(&document, 1, 0, 1);
    let node = SceneNode::new(ids[0], "Panel", NodeKind::Part { mesh: meshes[0] });
    let payload = ImportPayload { meshes: vec![(meshes[0], mesh.into())], textures: Vec::new(), materials: Vec::new(), nodes: vec![node], roots: vec![ids[0]] };
    let mut bus = CommandBus::new();
    bus.apply(&mut document, Command::Import { payload: Box::new(payload) }).unwrap();
    let panel = ids[0];
    let before = write(&document, &Preserved::default());
    bus.apply(&mut document, Command::SetUvPins { node: panel, set: 1, vertices: vec![2, 0, 2] }).unwrap();
    bus.apply(&mut document, Command::SetUvPins { node: panel, set: 0, vertices: vec![3] }).unwrap();
    assert!(bus.apply(&mut document, Command::SetUvPins { node: panel, set: 2, vertices: vec![0] }).is_err(), "no third set");
    assert!(bus.apply(&mut document, Command::SetUvPins { node: panel, set: 0, vertices: vec![9] }).is_err(), "no such vertex");
    let pins = |document: &SceneDocument| document.tree.get(panel).unwrap().uv_pins.clone();
    assert_eq!(pins(&document), UvPins::from([(0, vec![3]), (1, vec![0, 2])]), "in order, once each");

    let first = write(&document, &Preserved::default());
    let reopened = read(&first).expect("the file we just wrote must read");
    assert_eq!(pins(&reopened.document), pins(&document));
    assert_eq!(reopened.document.difference_from(&document), None);
    assert!(reopened.preserved.is_empty() && reopened.notes.is_empty(), "{:?}", reopened.notes);
    assert!(write(&reopened.document, &reopened.preserved) == first, "the second save differs");
    let text = String::from_utf8_lossy(tequila_format::zip::ZipArchive::read(&first).unwrap().get("scene.json").unwrap()).into_owned();
    assert!(text.contains("\"uv_pins\""), "{text}");

    // Undone, the part has none, and the file is as it was.
    let pinned = pins(&document);
    bus.undo(&mut document).unwrap();
    bus.undo(&mut document).unwrap();
    assert!(pins(&document).is_empty());
    assert!(write(&document, &Preserved::default()) == before, "with the pins undone, the file is as it was");
    bus.apply(&mut document, Command::SetUvPins { node: panel, set: 1, vertices: vec![0, 2] }).unwrap();
    bus.apply(&mut document, Command::SetUvPins { node: panel, set: 0, vertices: vec![3] }).unwrap();
    assert_eq!(pins(&document), pinned);

    // The sets' edits carry the pins, and undo puts them back.
    bus.apply(&mut document, Command::CopyUvSet { node: panel, from: 1, to: 0 }).unwrap();
    assert_eq!(pins(&document), UvPins::from([(0, vec![0, 2]), (1, vec![3]), (2, vec![0, 2])]));
    bus.undo(&mut document).unwrap();
    assert_eq!(pins(&document), pinned);
    bus.apply(&mut document, Command::DeleteUvSet { node: panel, set: 1 }).unwrap();
    assert_eq!(pins(&document), UvPins::from([(0, vec![3])]));
    bus.undo(&mut document).unwrap();
    assert_eq!(pins(&document), pinned);
    bus.apply(&mut document, Command::UnwrapUvs { node: panel, options: Default::default() }).unwrap();
    let unwrapped = pins(&document);
    assert_eq!(unwrapped.keys().copied().collect::<Vec<_>>(), vec![1, 2], "the sets it had moved up one, their pins with them");
    let mesh = document.geometry.get(document.tree.get(panel).unwrap().mesh().unwrap()).unwrap();
    for &v in &unwrapped[&1] {
        assert_eq!(mesh.uv_sets[1][v as usize], square[3], "the pin sits where it sat");
    }
    bus.undo(&mut document).unwrap();
    assert_eq!(pins(&document), pinned);
}

/// A project named in Chinese, Japanese, Korean, Hindi and Spanish, in a
/// folder named so, saves and opens with everything as it was: its name,
/// its parts' and materials' names in all five, a picture beside it found by
/// its relative path and one elsewhere by its absolute path.
#[test]
fn a_project_named_in_any_language_saves_and_opens_from_a_folder_named_so() {
    let folder = std::env::temp_dir().join(format!("tequila-测试 日本語 한국어 हिन्दी Español-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    let pictures = folder.join("眼镜 メガネ.textures");
    let elsewhere = folder.join("가죽 चमड़ा").join("cuero marrón.png");
    std::fs::create_dir_all(&pictures).unwrap();
    std::fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
    std::fs::write(pictures.join("皮革 レザー.png"), b"png").unwrap();
    std::fs::write(&elsewhere, b"png").unwrap();

    let mut document = imported_and_reorganized();
    document.meta.name = "眼镜 メガネ 안경 चश्मा Gafas".into();
    let names = ["左镜片", "フレーム 枠", "왼쪽 다리", "दाहिनी डंडी · Patilla de cañón"];
    let mut bus = CommandBus::new();
    // Not Screw A: the fixture locks it, and a locked part keeps its name.
    let nodes: Vec<NodeId> = ["Assembly", "Housing, upper", "Fasteners", "Screw B"]
        .iter()
        .map(|name| document.tree.iter().find(|n| n.name == *name).unwrap_or_else(|| panic!("no node `{name}`")).id)
        .collect();
    for (node, name) in nodes.iter().zip(names) {
        bus.apply(&mut document, Command::Rename { node: *node, name: name.into() }).unwrap();
    }
    let material = document.materials.iter().next().map(|(key, _)| key).unwrap();
    bus.apply(&mut document, Command::RenameMaterial { material, name: "フレーム素材 皮革 가죽".into() }).unwrap();
    let beside = document.textures.intern(tequila_scene::textures::TextureSource::new(
        "眼镜 メガネ.textures/皮革 レザー.png",
        tequila_texture::texture::MapRole::Color,
    ));
    let away = document.textures.intern(tequila_scene::textures::TextureSource::new(elsewhere.clone(), tequila_texture::texture::MapRole::Data));

    let project = folder.join("眼镜 メガネ 안경 चश्मा Gafas.tequila");
    tequila_format::save(&project, &document, &Preserved::default()).unwrap();
    let opened = tequila_format::load(&project).unwrap().document;
    assert_eq!(opened.meta.name, document.meta.name);
    for (node, name) in nodes.iter().zip(names) {
        assert_eq!(opened.tree.get(*node).unwrap().name, name);
    }
    assert_eq!(opened.materials.get(material).unwrap().name, "フレーム素材 皮革 가죽");
    assert_eq!(opened.textures.get(beside).unwrap().path, pictures.join("皮革 レザー.png"));
    assert!(opened.textures.get(beside).unwrap().path.is_file());
    assert_eq!(opened.textures.get(away).unwrap().path, elsewhere);
    // And again, byte for byte.
    assert!(write(&opened, &Preserved::default()) == write(&tequila_format::load(&project).unwrap().document, &Preserved::default()));
    let _ = std::fs::remove_dir_all(&folder);
}

/// A texture saved with a path relative to the project is found beside the
/// project when it is opened, wherever that is: a shipped sample keeps its
/// pictures in a folder beside it.
#[test]
fn a_relative_texture_path_is_found_beside_the_project() {
    let mut document = SceneDocument::new();
    let id = document.textures.intern(tequila_scene::textures::TextureSource::new(
        "Sample.textures/screen.png",
        tequila_texture::texture::MapRole::Color,
    ));
    let folder = std::env::temp_dir().join("tequila-relative-textures");
    std::fs::create_dir_all(&folder).unwrap();
    let project = folder.join("Sample.tequila");
    std::fs::write(&project, write(&document, &Preserved::default())).unwrap();

    let opened = tequila_format::load(&project).unwrap();
    let path = &opened.document.textures.get(id).unwrap().path;
    assert_eq!(path, &folder.join("Sample.textures").join("screen.png"));

    // An absolute path is left as it was.
    let absolute = folder.join("elsewhere.png");
    let mut document = SceneDocument::new();
    let id = document
        .textures
        .intern(tequila_scene::textures::TextureSource::new(absolute.clone(), tequila_texture::texture::MapRole::Color));
    std::fs::write(&project, write(&document, &Preserved::default())).unwrap();
    assert_eq!(tequila_format::load(&project).unwrap().document.textures.get(id).unwrap().path, absolute);
    let _ = std::fs::remove_dir_all(&folder);
}

/// An exploded view is saved with its moves and keys, and a product saved
/// while apart opens apart and still goes back together exactly: the
/// amount shown and the moves it was shown with are saved with it. Saved
/// twice, the bytes are the same.
#[test]
fn an_exploded_view_and_a_product_saved_apart_reopen_as_they_were() {
    use tequila_scene::animation::{parts_to_explode, plan_moves, Animation, Direction};
    let mut document = tequila_scene::demo::small_assembly();
    let assembled: Vec<_> = document.tree.iter().map(|n| (n.id, n.transform)).collect();
    let moves = plan_moves(&document, &parts_to_explode(&document, &[]), Direction::Outward, 0.5);
    let mut animation = Animation::exploded(48, 24.0, moves, true);
    animation.keys = vec![tequila_scene::animation::TurnKey { frame: 0, product_yaw: 0.0 }, tequila_scene::animation::TurnKey { frame: 48, product_yaw: 1.0 }];
    let mut bus = CommandBus::new();
    bus.apply(&mut document, Command::SetAnimation { animation: Some(Box::new(animation)) }).unwrap();
    bus.apply(&mut document, Command::ExplodeProduct { amount: 0.6 }).unwrap();

    let bytes = write(&document, &Preserved::default());
    let reopened = read(&bytes).expect("the file we just wrote must read");
    assert_eq!(reopened.document.animation, document.animation);
    assert_eq!(reopened.document.exploded, document.exploded);
    let again = write(&reopened.document, &reopened.preserved);
    assert!(again == bytes, "a second save of an exploded product changed the bytes");

    let mut reopened = reopened.document;
    CommandBus::new().apply(&mut reopened, Command::ExplodeProduct { amount: 0.0 }).unwrap();
    for ((id, before), node) in assembled.iter().zip(reopened.tree.iter()) {
        assert_eq!(*id, node.id);
        let (a, b) = (before.matrix.transform_point(tequila_core::math::Vec3::ZERO), node.transform.matrix.transform_point(tequila_core::math::Vec3::ZERO));
        assert!((a - b).length() < 1e-6, "{} did not go back after reopening: {a:?} against {b:?}", node.name);
    }
    assert!(reopened.exploded.is_together());
    let together = write(&reopened, &Preserved::default());
    assert!(!String::from_utf8_lossy(&together).contains("\"exploded\""), "a product back together still writes how far apart it was");
}

/// An animation taken away stays away: the file it was opened from had one,
/// and saving again must not bring it back as a field this build did not
/// know.
#[test]
fn an_animation_taken_away_is_not_saved_again() {
    let mut document = tequila_scene::demo::small_assembly();
    let mut bus = CommandBus::new();
    bus.apply(&mut document, Command::SetAnimation { animation: Some(Box::new(tequila_scene::animation::Animation::turntable(36, 24.0, 360.0))) }).unwrap();
    let reopened = read(&write(&document, &Preserved::default())).unwrap();
    assert!(reopened.preserved.is_empty(), "known fields were kept as unknown: {:?}", reopened.preserved.summary());
    let mut document = reopened.document;
    bus.apply(&mut document, Command::SetAnimation { animation: None }).unwrap();
    let saved = read(&write(&document, &reopened.preserved)).unwrap();
    assert_eq!(saved.document.animation, None, "the removed turntable came back");
}
