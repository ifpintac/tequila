//! Geometry import.
//!
//! `docs/03-SCENE-AND-IO.md` §6.1 defines an eight-step post-process pipeline,
//! and [`process`] runs it in that order. The steps are not independent —
//! welding must precede normal generation so there is something to smooth
//! across, normals must precede tangents which are built against them, and
//! instancing must come last so it compares finished meshes — so the order is
//! part of the specification rather than an implementation detail.
//!
//! # Deviation from §6.1: no Assimp
//!
//! §6.1 names Assimp and lists eight formats. OBJ, STL, PLY, 3MF and
//! glTF/GLB are implemented directly, for the same reason the HDR and EXR
//! readers in `tequila-texture` are written out: each is a few hundred lines,
//! and a C++ build dependency to reach them is a poor trade.
//!
//! **FBX is read through ufbx** (`fbx`). It was once out of scope: Autodesk's
//! format has no published specification, and the choice looked like their
//! SDK or a reverse-engineered reader. ufbx is the open one - a single C
//! file, MIT or public domain, that reads binary and ASCII FBX and does the
//! undocumented transform rules right - so FBX came onto the roadmap
//! (`docs/05` M1 note 2, November 5) and the refusal by name went. There is
//! still no Autodesk SDK anywhere in the build.
//!
//! 3DS and Collada remain M8's business, alongside the CAD kernels.
//!
//! Rhino's `.3dm` is read by [`rhino`], Tequila's own reader of the
//! openNURBS archive, whose format McNeel publishes as open source.

pub mod axf;
mod bip;
pub mod blend;
pub mod bip_scene;
pub mod fbx;
pub mod gltf;
pub mod hdf5;
pub mod ifc;
pub mod iges;
pub mod keyshot;
pub mod materialx;
pub mod obj;
mod occt;
mod part21;
mod planar;
pub mod ply;
pub mod raw;
pub mod rhino;
pub mod step;
pub mod usd;
pub mod stl;
pub mod substance;
pub mod texture_set;
pub mod three_mf;
pub mod watch;

use tequila_core::math::{Mat4, Transform, Vec3};
use tequila_core::units::LengthUnit;
use tequila_scene::command::{reserve_keys, reserve_texture_ids, Command, ImportPayload};
use tequila_scene::geometry::Mesh;
use tequila_scene::tree::{MaterialKey, NodeId, NodeKind, SceneNode};
use tequila_scene::SceneDocument;
use raw::RawScene;
use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportError {
    /// The file could not be read from disk.
    Io(String),
    /// The extension is not one this crate reads.
    UnknownFormat(String),
    /// The format is recognized but this file uses a part of it that is not
    /// implemented. Distinct from `Malformed` because the file is fine and the
    /// reader is not, which is a different thing to tell the user.
    Unsupported(String),
    /// The file is recognized but its contents do not hold together. §4.2 asks
    /// for "reject-with-explanation" over silent misparsing, so these carry
    /// what was wrong and where.
    Malformed(String),
    /// A file the import depends on — an external buffer, say — is absent.
    Missing(String),
    /// The person cancelled it (`watch::Watch::cancel`).
    Cancelled,
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ImportError::Io(m) => write!(f, "{m}"),
            ImportError::UnknownFormat(m) => write!(f, "unsupported file type: {m}"),
            ImportError::Unsupported(m) => write!(f, "not implemented: {m}"),
            ImportError::Malformed(m) => write!(f, "the file is malformed: {m}"),
            ImportError::Missing(m) => write!(f, "{m}"),
            ImportError::Cancelled => write!(f, "the import was cancelled"),
        }
    }
}

impl std::error::Error for ImportError {}

/// Import settings, as the import dialog will present them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImportOptions {
    /// §6.1 point 3: default 30°, user-adjustable per import. Only ever
    /// applied to meshes that arrive *without* normals.
    pub smoothing_angle: f32,
    /// §6.1 point 2. Off only for diagnosing a suspect file.
    pub join_identical_vertices: bool,
    /// §6.1 point 4.
    pub generate_tangents: bool,
    /// §6.1 point 6 / §6.4.
    pub detect_instances: bool,
    /// What the file's units are. `None` asks the format, and falls back to
    /// the bounding-box guess of §3.4 when the format says nothing.
    pub source_unit: Option<LengthUnit>,
    /// Set the model on the floor: move it up or down so its lowest point is
    /// at height zero, where the ground is.
    ///
    /// On by default because most files are not authored standing on the
    /// floor — a glTF from a scanning app or a store is centred on its own
    /// origin — and a model half below the ground renders cut in half, with
    /// nothing in the Solid view to say why, since the Solid view does not
    /// draw the ground. Off for a file that has to land where it was
    /// modelled: one part of an assembly imported beside the rest.
    pub place_on_ground: bool,
    /// Which way up the file was drawn, to stand it Y up as Tequila is: a
    /// STEP, STL or OBJ does not say, and one drawn Z up arrived lying on
    /// its back, to be turned or exported again turned.
    pub up_axis: UpAxis,
}

/// Which way up a model's file was drawn (`ImportOptions::up_axis`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UpAxis {
    /// As the importer reads it: glTF, USD and FBX say, and the rest are
    /// taken as Y up.
    #[default]
    AsFile,
    Y,
    Z,
    X,
    NegativeY,
    NegativeZ,
    NegativeX,
}

impl UpAxis {
    pub const ALL: [UpAxis; 7] = [UpAxis::AsFile, UpAxis::Y, UpAxis::Z, UpAxis::X, UpAxis::NegativeY, UpAxis::NegativeZ, UpAxis::NegativeX];

    pub fn label(self) -> &'static str {
        match self {
            UpAxis::AsFile => "As the file says",
            UpAxis::Y => "Y up",
            UpAxis::Z => "Z up",
            UpAxis::X => "X up",
            UpAxis::NegativeY => "−Y up (upside down)",
            UpAxis::NegativeZ => "−Z up",
            UpAxis::NegativeX => "−X up",
        }
    }

    /// Its name in the settings and a script: `file`, `y`, `z`, `x`,
    /// `-y`, `-z`, `-x`.
    pub fn key(self) -> &'static str {
        match self {
            UpAxis::AsFile => "file",
            UpAxis::Y => "y",
            UpAxis::Z => "z",
            UpAxis::X => "x",
            UpAxis::NegativeY => "-y",
            UpAxis::NegativeZ => "-z",
            UpAxis::NegativeX => "-x",
        }
    }

    pub fn from_key(key: &str) -> Option<UpAxis> {
        UpAxis::ALL.into_iter().find(|a| a.key() == key.trim())
    }

    /// The turn that brings the file's up to +Y, about the origin; none
    /// for a model already Y up. Z up turns with its front, -Y, toward +Z,
    /// the way the default camera looks at a product.
    pub fn turn(self) -> Option<tequila_core::math::Mat4> {
        use std::f32::consts::{FRAC_PI_2, PI};
        use tequila_core::math::Mat4;
        match self {
            UpAxis::AsFile | UpAxis::Y => None,
            UpAxis::Z => Some(Mat4::rotation(Vec3::X, -FRAC_PI_2)),
            UpAxis::X => Some(Mat4::rotation(Vec3::Z, FRAC_PI_2)),
            UpAxis::NegativeY => Some(Mat4::rotation(Vec3::X, PI)),
            UpAxis::NegativeZ => Some(Mat4::rotation(Vec3::X, FRAC_PI_2)),
            UpAxis::NegativeX => Some(Mat4::rotation(Vec3::Z, -FRAC_PI_2)),
        }
    }

    /// A box `size` across (width, height, depth) as it stands once this
    /// axis is turned up: a quarter turn swaps two of its sides.
    pub fn turned(self, size: Vec3) -> Vec3 {
        match self.turn() {
            None => size,
            Some(turn) => {
                let v = turn.transform_vector(size);
                Vec3 { x: v.x.abs(), y: v.y.abs(), z: v.z.abs() }
            }
        }
    }
}

impl Default for ImportOptions {
    fn default() -> Self {
        ImportOptions {
            smoothing_angle: 30f32.to_radians(),
            join_identical_vertices: true,
            generate_tangents: true,
            detect_instances: true,
            source_unit: None,
            place_on_ground: true,
            up_axis: UpAxis::AsFile,
        }
    }
}

/// What an import did, for the import summary and for tests.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImportReport {
    pub nodes: usize,
    pub meshes_read: usize,
    /// After instancing. The difference from `meshes_read` is the win.
    pub meshes_kept: usize,
    pub instances_detected: usize,
    pub vertices_welded: usize,
    pub triangles_dropped: usize,
    pub meshes_given_normals: usize,
    pub meshes_given_tangents: usize,
    pub triangles: usize,
    /// Image maps carried in from the file.
    pub textures: usize,
    /// The unit the geometry was interpreted as.
    pub source_unit: LengthUnit,
    /// True when that unit came from a bounding-box guess rather than from the
    /// file, so the UI knows to ask (§3.4).
    pub unit_was_guessed: bool,
    pub warnings: Vec<String>,
    /// How far the model was moved up to stand on the ground, in its own
    /// units; negative for down. Zero when it already stood there or
    /// [`ImportOptions::place_on_ground`] was off.
    pub lifted: f32,
    /// What a scene file holds beside its model - cameras, lighting, the
    /// look, variants - given the document's keys. `None` for a format that
    /// holds only a model.
    pub setup: Option<Box<SceneSetup>>,
}

/// A scene file's setup (`raw::RawSetup`), in metres, moved with its model,
/// its nodes and materials given the document's keys.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SceneSetup {
    pub cameras: Vec<tequila_scene::lighting::SavedCamera>,
    pub active_camera: Option<usize>,
    pub environment: Option<tequila_scene::document::EnvironmentSettings>,
    pub studios: Vec<tequila_scene::studio::Studio>,
    pub image_style: Option<tequila_color::ImageStyle>,
    pub render: Option<tequila_scene::render::RenderSettings>,
    /// Their ids are given when they are added to a document.
    pub multi_materials: Vec<tequila_scene::studio::MultiMaterial>,
    pub model_sets: Vec<tequila_scene::studio::ModelSet>,
    pub active_model_set: Option<usize>,
    /// How the file lights the model itself, for the person to choose
    /// (`SceneLighting`). `None` for a file with no lighting to offer.
    pub lighting: Option<Box<SceneLighting>>,
}

/// A file's own lighting - a Blender scene's lights, world and exposure -
/// in metres, beside the model it came with.
///
/// Not put in with the model: a model is usually lit with Tequila's
/// studios, and a Blender scene's lamps are where its author set them for
/// Blender. So it is offered once the model is in, and [`SceneLighting::commands`]
/// is what choosing it does: the lights in a group of their own under the
/// model, the world as the environment with Tequila's ground off (a Blender
/// scene's floor is part of it), the file's display transform and exposure
/// on the look. Undo takes it back as one step.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SceneLighting {
    /// Placed relative to `model`.
    pub lights: Vec<raw::RawLight>,
    pub environment: Option<tequila_scene::document::EnvironmentSettings>,
    pub look: Option<(tequila_color::DisplayTransform, f32)>,
    /// The model's top node, which the lights hang under so they move with
    /// it.
    pub model: Option<NodeId>,
}

impl SceneLighting {
    /// What the offer says the file has: "7 lights and its world".
    pub fn summary(&self) -> String {
        let lights = match self.lights.len() {
            0 => None,
            1 => Some("1 light".to_string()),
            n => Some(format!("{n} lights")),
        };
        let world = self.environment.as_ref().map(|e| if e.image.is_some() { "an HDRI world" } else { "its world" });
        match (lights, world) {
            (Some(l), Some(w)) => format!("{l} and {w}"),
            (Some(l), None) => l,
            (None, Some(w)) => w.to_string(),
            (None, None) => "no lighting".to_string(),
        }
    }

    /// Light `document` as the file does: its lights added under the
    /// model, its world as the environment in place of Tequila's studio,
    /// its display transform and exposure on the look.
    pub fn commands(&self, document: &SceneDocument) -> Vec<Command> {
        use tequila_scene::command::{EnvParam, EnvValue, EnvironmentParameter};
        let mut out = Vec::new();
        let model = self.model.filter(|m| document.tree.get(*m).is_some());
        if !self.lights.is_empty() {
            let (_, _, ids) = reserve_keys(document, 0, 0, self.lights.len() + 1);
            let mut group = SceneNode::new(ids[0], "Blender lights", NodeKind::Group);
            group.parent = model;
            let mut nodes = vec![group];
            for (light, &id) in self.lights.iter().zip(&ids[1..]) {
                let mut node = SceneNode::new(id, light.name.clone(), NodeKind::Light { settings: Box::new(light.settings.clone()) });
                node.parent = Some(ids[0]);
                node.transform = light.transform;
                node.visible = !light.hidden;
                node.metadata = light.metadata.clone();
                nodes.push(node);
            }
            out.push(Command::Import { payload: Box::new(ImportPayload { meshes: Vec::new(), textures: Vec::new(), materials: Vec::new(), nodes, roots: vec![ids[0]] }) });
        }
        if let Some(e) = &self.environment {
            let set = |param: EnvParam, value: EnvValue| Command::SetEnvironmentParameter { parameter: EnvironmentParameter::new(param, value) };
            if document.environment.sky.is_some() {
                out.push(Command::SetSky { sky: Box::new(None) });
            }
            out.push(set(EnvParam::Image, EnvValue::Path(e.image.clone())));
            out.push(set(EnvParam::Rotation, EnvValue::Scalar(e.rotation)));
            out.push(set(EnvParam::Brightness, EnvValue::Scalar(e.brightness)));
            out.push(set(EnvParam::Contrast, EnvValue::Scalar(1.0)));
            out.push(Command::SetEnvironmentPins { pins: e.pins.clone() });
            if document.environment.background != e.background {
                out.push(set(EnvParam::Background, EnvValue::Mode(e.background)));
            }
            // Blender has no ground of its own: its scene's floor is in the
            // model, where Tequila's ground, at the same height, would lie
            // over it - a white sweep rendered as a dark floor.
            if document.environment.ground.enabled {
                out.push(set(EnvParam::GroundEnabled, EnvValue::Flag(false)));
            }
        }
        if let Some((display, exposure)) = self.look {
            let style = tequila_color::ImageStyle { exposure, ..document.image_style.through(display) };
            if style != document.image_style {
                out.push(Command::SetImageStyle { style: Box::new(style) });
            }
        }
        out
    }
}

impl SceneSetup {
    /// What importing the scene into another adds beside its model: its
    /// variants, its model sets and its cameras. The rest - its lighting,
    /// its look, its Studios - is the scene's staging, which an import into
    /// another scene leaves as that scene has it; opening the scene takes
    /// all of it ([`SceneSetup::apply`]).
    pub fn commands(&self, document: &SceneDocument) -> Vec<Command> {
        let mut out = Vec::new();
        if !self.multi_materials.is_empty() {
            let mut list = document.multi_materials.clone();
            let mut next = list.iter().map(|m| m.id).max().map_or(1, |m| m + 1);
            for multi in &self.multi_materials {
                list.push(tequila_scene::studio::MultiMaterial { id: next, ..multi.clone() });
                next += 1;
            }
            out.push(Command::SetMultiMaterials { multi_materials: list });
        }
        if !self.model_sets.is_empty() {
            let mut sets = document.model_sets.clone();
            sets.sets.extend(self.model_sets.iter().cloned());
            out.push(Command::SetModelSets { model_sets: Box::new(sets) });
        }
        for camera in &self.cameras {
            out.push(Command::AddCamera { camera: Box::new(camera.clone()) });
        }
        out
    }

    /// All of it onto a document made from the scene: its cameras with the
    /// one it was saved looking through active, its environment, look,
    /// render settings, Studios, variants and model sets.
    pub fn apply(&self, document: &mut SceneDocument) {
        document.multi_materials = self.multi_materials.iter().enumerate().map(|(i, m)| tequila_scene::studio::MultiMaterial { id: i as u64 + 1, ..m.clone() }).collect();
        if !self.model_sets.is_empty() {
            document.model_sets = tequila_scene::studio::ModelSets { sets: self.model_sets.clone(), active: self.active_model_set.filter(|&a| a < self.model_sets.len()) };
        }
        if !self.cameras.is_empty() {
            document.cameras = tequila_scene::lighting::CameraStore::from_cameras(self.cameras.clone());
            if let Some(active) = self.active_camera {
                document.cameras.select(active);
            }
        }
        if let Some(environment) = &self.environment {
            document.environment = environment.clone();
        }
        if let Some(style) = self.image_style {
            document.image_style = style;
        }
        if let Some(render) = &self.render {
            document.render = render.clone();
        }
        document.studios = self.studios.clone();
    }
}

/// Open a scene file - a KeyShot `.ksp` or `.bip` - as a document of its
/// own: its model where the file put it, on the file's own floor, and its
/// whole setup (`SceneSetup::apply`). The file's faces are divided at
/// `quality`.
pub fn open_scene(path: &Path, quality: step::Tessellation) -> Result<(SceneDocument, ImportReport), ImportError> {
    let model = read_file_with(path, quality)?;
    let mut document = SceneDocument::new();
    // Where the file stood it: a scene's cameras are composed around it.
    let options = ImportOptions { place_on_ground: false, ..Default::default() };
    let (command, report) = build_read(&document, None, model, &options)?;
    let mut bus = tequila_scene::CommandBus::new();
    bus.apply(&mut document, command).map_err(|e| ImportError::Malformed(format!("the scene did not build: {e}")))?;
    if let Some(setup) = &report.setup {
        setup.apply(&mut document);
    }
    if !report.unit_was_guessed && report.source_unit != LengthUnit::Unspecified {
        document.units = tequila_scene::SceneUnits::new(report.source_unit);
    }
    Ok((document, report))
}

/// The extensions of the model files [`read_file`] imports, lower case:
/// what the application's Import dialog offers and what dropping a file on
/// its window takes as a model. KeyShot scenes, which open as scenes of
/// their own, are [`is_scene_file`]'s.
pub const MODEL_EXTENSIONS: &[&str] = &[
    "obj", "stl", "ply", "3mf", "fbx", "gltf", "glb", "step", "stp", "igs", "iges", "3dm", "usda", "usd", "usdc", "usdz", "ifc", "blend",
];

/// Whether a file opens as a scene of its own ([`open_scene`]) rather than
/// as a project: a KeyShot scene, by its extension.
pub fn is_scene_file(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("ksp") || e.eq_ignore_ascii_case("bip"))
}

/// Read a file and build the `Command::Import` that adds it to `document`.
///
/// The document is **not** modified: the importer produces a command, and the
/// command bus applies it. That is what makes an import undoable, journalled
/// and scriptable without the importer knowing about any of those.
/// Where a model was read from, for the companion files that belong with it.
///
/// A bare directory would do for resolving a texture URI, which is all this
/// used to be. Extracting an embedded image needs the model's name as well, so
/// that two models sharing a folder do not write over each other's images.
#[derive(Clone, Copy, Debug)]
pub struct Origin<'a> {
    /// The folder the model itself is in.
    pub directory: &'a std::path::Path,
    /// Its filename without the extension.
    pub stem: &'a str,
}

impl Origin<'_> {
    /// The folder extracted images go into: `<model>.textures`, beside the
    /// model.
    ///
    /// Beside the model rather than in a hidden cache, because these are real
    /// files the saved project will point at. A cache that got cleared would
    /// take the textures out of a project that had been working, silently,
    /// which is the failure this codebase keeps finding and removing.
    pub fn extraction_directory(&self) -> std::path::PathBuf {
        self.directory.join(format!("{}.textures", self.stem))
    }
}

pub fn import(
    document: &SceneDocument,
    parent: Option<NodeId>,
    path: &Path,
    options: &ImportOptions,
) -> Result<(Command, ImportReport), ImportError> {
    build_read(document, parent, read_file(path)?, options)
}

/// A model file read and turned into a [`RawScene`], not yet built into a
/// document: the half of [`import`] that needs no document, and so the half
/// that can run on another thread. A large STEP file spends seconds here.
pub struct ReadModel {
    pub scene: RawScene,
    /// The file's name without its extension.
    pub name: String,
    /// Where the file is, which is what its textures are relative to.
    pub directory: Option<std::path::PathBuf>,
    /// The file itself, recorded on the model's top nodes so it can be
    /// reloaded when it changes (`tequila_scene::reimport`).
    pub path: Option<std::path::PathBuf>,
    /// A CAD file's own bytes and their id, to keep with the project
    /// (`tequila_scene::document::Sources`) and name on the model's top
    /// nodes.
    pub brep: Option<(String, std::sync::Arc<Vec<u8>>)>,
}

/// The largest CAD file kept with a project. A bigger one is still read;
/// re-dividing it then needs the file where it was.
pub const MOST_KEPT: usize = 64 * 1024 * 1024;

/// Read a STEP file's bytes at `quality`: what re-dividing a model from its
/// kept source does. `path` is where it came from, if known.
pub fn read_cad(bytes: &[u8], name: &str, path: Option<std::path::PathBuf>, quality: step::Tessellation) -> Result<ReadModel, ImportError> {
    let scene = if bip_scene::looks_like(bytes) {
        bip_scene::read(bytes, name, bip_scene::Pictures::Folder(path.as_deref().and_then(|p| p.parent())), quality)?
    } else if bip_scene::is_package(bytes) {
        bip_scene::read_package(bytes, name, quality)?
    } else if iges::looks_like(bytes) {
        iges::read_with(bytes, name, quality)?
    } else if rhino::looks_like(bytes) {
        rhino::read_with(bytes, name, quality)?
    } else {
        step::read_with(bytes, name, quality)?
    };
    Ok(ReadModel { scene, name: name.to_string(), directory: path.as_ref().and_then(|p| p.parent().map(|d| d.to_path_buf())), path, brep: None })
}

/// The tessellation to read a file at when updating the model under `roots`
/// from it: the one `asked` for, else the one recorded
/// ([`step::TESSELLATION`]) on the top node the update gives new geometry
/// ([`tequila_scene::reimport::matchable_roots`]), so that a reload keeps its
/// detail. A model that records none, or none that reads, takes the default.
pub fn reload_quality(document: &SceneDocument, roots: &[NodeId], asked: Option<step::Tessellation>) -> step::Tessellation {
    // Of a file's several top nodes, the finest of those shown: one the file
    // has dropped is hidden and still records what it was divided at before.
    let matched = tequila_scene::reimport::matchable_roots(document, roots);
    let finest = |hidden_too: bool| {
        matched
            .iter()
            .filter_map(|&root| document.tree.get(root))
            .filter(|node| node.visible || hidden_too)
            .filter_map(|node| step::Tessellation::from_label(node.metadata.get(step::TESSELLATION)?))
            .max_by(|a, b| a.detail().total_cmp(&b.detail()))
    };
    asked.or_else(|| finest(false)).or_else(|| finest(true)).unwrap_or_default()
}

/// Read a model file: the first half of [`import`].
pub fn read_file(path: &Path) -> Result<ReadModel, ImportError> {
    read_file_with(path, step::Tessellation::default())
}

/// Whether a file with this extension (lower case) holds exact surfaces
/// that are divided into triangles as it is read, at a
/// [`step::Tessellation`]: STEP, IGES, Rhino and KeyShot's scenes. The rest
/// are triangles already. A Rhino file of saved meshes only is not divided
/// all the same, which only reading it tells.
pub fn divides_surfaces(extension: &str) -> bool {
    matches!(extension, "step" | "stp" | "igs" | "iges" | "3dm" | "bip" | "ksp")
}

/// Whether a file with this extension can be kept with the project for
/// dividing again ([`ReadModel::brep`]): STEP, IGES and Rhino, up to
/// [`MOST_KEPT`]. A KeyShot scene's surfaces are its own format's, read
/// from the scene file itself again.
pub fn keeps_source(extension: &str) -> bool {
    matches!(extension, "step" | "stp" | "igs" | "iges" | "3dm")
}

/// [`read_file`], dividing a CAD file's surfaces at `quality`.
///
/// Under a [`watch::Watch`] it says it is reading, and a cancel ends it in
/// [`ImportError::Cancelled`] as soon as the reader looks (OpenCASCADE's
/// helper at once), or once it has read.
pub fn read_file_with(path: &Path, quality: step::Tessellation) -> Result<ReadModel, ImportError> {
    watch::stage(watch::Stage::Reading);
    let model = read_file_unwatched(path, quality)?;
    if watch::stopped() {
        return Err(ImportError::Cancelled);
    }
    Ok(model)
}

fn read_file_unwatched(path: &Path, quality: step::Tessellation) -> Result<ReadModel, ImportError> {
    let bytes = std::fs::read(path)
        .map_err(|e| ImportError::Io(format!("{} could not be read: {e}", path.display())))?;
    let name = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Imported".to_string());

    // Sibling files — an OBJ's .mtl, a glTF's .bin — resolve relative to the
    // model. Restricted to the model's own directory: a file from a stranger
    // must not be able to name `../../.ssh/id_rsa` and have the importer read
    // it.
    let directory = path.parent().map(|p| p.to_path_buf());
    let sibling = move |relative: &str| -> Option<Vec<u8>> {
        let directory = directory.as_ref()?;
        let candidate = directory.join(relative);
        let canonical = candidate.canonicalize().ok()?;
        let root = directory.canonicalize().ok()?;
        if !canonical.starts_with(&root) {
            return None;
        }
        std::fs::read(canonical).ok()
    };

    let extension = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let mut cad = matches!(extension.as_str(), "step" | "stp" | "igs" | "iges");
    let scene = match extension.as_str() {
        "step" | "stp" => step::read_with(&bytes, &name, quality)?,
        "igs" | "iges" => iges::read_with(&bytes, &name, quality)?,
        // Read by Blender, from where it is: its pictures are named from
        // there.
        "blend" => blend::read_file(path, &name)?,
        // Kept to divide again only when something in it was divided: a
        // file of saved meshes has nothing a quality would change.
        "3dm" => {
            let scene = rhino::read_with(&bytes, &name, quality)?;
            cad = scene.tessellation.is_some();
            scene
        }
        // A scene's pictures stay where they are beside it; a package's
        // are written out beside the package, as a glTF's are.
        "bip" => bip_scene::read(&bytes, &name, bip_scene::Pictures::Folder(path.parent()), quality)?,
        "ksp" => bip_scene::read_package(&bytes, &name, quality)?,
        _ => read_format(&bytes, &extension, &name, &sibling)?,
    };
    let file = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let brep = (cad && bytes.len() <= MOST_KEPT).then(|| (tequila_scene::document::Sources::id_of(&bytes), std::sync::Arc::new(bytes)));
    Ok(ReadModel { scene, name, directory: path.parent().map(|p| p.to_path_buf()), path: Some(file), brep })
}

/// Build a read model into an import command: the second half of
/// [`import`], against the document it will be applied to.
pub fn build_read(
    document: &SceneDocument,
    parent: Option<NodeId>,
    model: ReadModel,
    options: &ImportOptions,
) -> Result<(Command, ImportReport), ImportError> {
    model.prepare(options)?.finish(document, parent, options)
}

/// A model read and processed - welded, its normals made, its repeated
/// shapes found, brought into metres - and not yet given the document's
/// keys: all of an import that does not depend on the document, so it can be
/// done off the window's thread. On a five-million-triangle model that was
/// three and a half seconds of a frozen window. [`Prepared::finish`] makes
/// it the import command.
pub struct Prepared {
    scene: RawScene,
    processed: Processed,
    report: ImportReport,
    directory: Option<std::path::PathBuf>,
    name: String,
    /// The CAD file's own bytes and their id, as [`ReadModel::brep`].
    pub brep: Option<(String, std::sync::Arc<Vec<u8>>)>,
}

impl Prepared {
    /// The meshes the import will add, in the order its command lists them:
    /// for converting them for the renderer off the window's thread too.
    pub fn meshes(&self) -> &[Mesh] {
        &self.processed.0
    }

    /// The file's name without its extension.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The import command, against the document it will be applied to.
    pub fn finish(self, document: &SceneDocument, parent: Option<NodeId>, options: &ImportOptions) -> Result<(Command, ImportReport), ImportError> {
        let Prepared { scene, processed, report, directory, name, .. } = self;
        let origin = directory.as_deref().map(|directory| Origin { directory, stem: &name });
        finish_build(document, parent, scene, processed, report, options, origin)
    }
}

/// What a model read is, for the import dialog to show before it goes in:
/// its size, so a wrong unit or the wrong way up shows before importing,
/// and what it holds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Preview {
    /// The size of what it shows, in the file's own numbers, standing as
    /// the reader stands it, before any up axis is applied.
    pub size: Vec3,
    /// The unit the file states, if it states one.
    pub stated_unit: Option<LengthUnit>,
    /// The importer's guess from its size (§3.4), for a file that states
    /// none.
    pub guessed_unit: LengthUnit,
    pub parts: usize,
    pub triangles: usize,
    /// Its exact surfaces were divided at a quality: a CAD model.
    pub divided: bool,
    /// Its CAD source can be kept with the project, to divide it again.
    pub source_kept: bool,
    /// It brings cameras and lighting of its own, which an up axis would
    /// no longer match, so none is applied.
    pub has_setup: bool,
}

impl Preview {
    /// Its size in metres read in `unit` (`None`: as the import reads it),
    /// stood up `up`.
    pub fn metres(&self, unit: Option<LengthUnit>, up: UpAxis) -> Vec3 {
        let unit = unit.or(self.stated_unit).unwrap_or(self.guessed_unit);
        let size = self.size * unit.to_metres() as f32;
        if self.has_setup { size } else { up.turned(size) }
    }
}

impl ReadModel {
    /// What the import dialog shows of it.
    pub fn preview(&self) -> Preview {
        let scene = &self.scene;
        let bounds = scene.bounds();
        let extent = scene
            .meshes
            .iter()
            .map(|m| {
                let mut b = tequila_core::math::Aabb::EMPTY;
                m.positions.iter().for_each(|&p| b.extend_point(p));
                if b.is_empty() { 0.0 } else { b.diagonal().length() }
            })
            .fold(0.0f32, f32::max);
        Preview {
            size: if bounds.is_empty() { Vec3::ZERO } else { bounds.diagonal() },
            stated_unit: scene.source_unit.filter(|u| *u != LengthUnit::Unspecified),
            guessed_unit: guess_from_extent(extent),
            parts: scene.nodes.iter().filter(|n| n.mesh.is_some()).count(),
            triangles: scene.meshes.iter().map(|m| m.indices.len() / 3).sum(),
            divided: scene.tessellation.is_some(),
            source_kept: self.brep.is_some(),
            has_setup: scene.setup.is_some(),
        }
    }

    /// The first half of building an import, which needs no document: see
    /// [`Prepared`].
    pub fn prepare(self, options: &ImportOptions) -> Result<Prepared, ImportError> {
        watch::stage(watch::Stage::Preparing);
        let model = self;
        let mut scene = model.scene;
        if let Some(file) = &model.path {
            for &root in &scene.roots {
                if let Some(node) = scene.nodes.get_mut(root) {
                    node.metadata.insert(
                        tequila_scene::reimport::SOURCE_FILE.to_string(),
                        file.display().to_string(),
                    );
                }
            }
        }
        // How a CAD model was divided, and the source it was divided from, on
        // its top nodes: what dividing it again reads.
        let tessellation = scene.tessellation.clone();
        for &root in &scene.roots.clone() {
            if let Some(node) = scene.nodes.get_mut(root) {
                if let Some(quality) = &tessellation {
                    node.metadata.insert(step::TESSELLATION.to_string(), quality.clone());
                }
                if let Some((id, _)) = &model.brep {
                    node.metadata.insert(tequila_scene::document::BREP.to_string(), id.clone());
                }
            }
        }
        let (scene, processed, report) = prepare_scene(scene, options)?;
        Ok(Prepared { scene, processed, report, directory: model.directory, name: model.name, brep: model.brep })
    }
}

/// A packed picture's file name, reduced to what is safe to write beside the
/// model: letters and digits in any script, `-`, `_` and `.`, anything else
/// `_`. Two pictures called 皮革.png and 金属.png stay two files: when only
/// ASCII letters were kept, both were `__.png` and one material wore the
/// other's picture.
pub(crate) fn plain_file_name(name: &str) -> String {
    name.chars().map(|c| if tequila_format::library::keeps_in_file_name(c) || matches!(c, '-' | '_' | '.') { c } else { '_' }).collect()
}

/// Write an image the model carried inside itself out beside the model.
///
/// `docs/file-format.md` §3.1: the document stores where a texture came from
/// and never its pixels. An embedded image has no "where" until one is made
/// for it, so this makes one. The alternative — teaching the document to hold
/// pixels — would put a scene's worth of decoded 4K images into the save file,
/// which §3.1 rules out in as many words.
///
/// The name is already reduced to safe characters by the reader, so it cannot
/// climb out of the folder; the same rule the `sibling` resolver applies to a
/// model naming its own companion files.
///
/// Returns the path to record whether or not the write succeeded: a path that
/// does not resolve renders as the fallback, which is the same as any other
/// missing map, and the warning says what happened.
fn extract(
    name: &str,
    bytes: &[u8],
    origin: Option<Origin<'_>>,
    warnings: &mut Vec<String>,
) -> std::path::PathBuf {
    let Some(origin) = origin else {
        warnings.push(format!(
            "{name} is stored inside the model and there is nowhere to put it, \
             because the model was read from memory rather than from a file; \
             that map will not appear"
        ));
        return std::path::PathBuf::from(name);
    };

    // Beside the model first. A model opened from somewhere read-only — a
    // mounted image, a network share — still deserves its textures, so the
    // temporary directory is the fallback rather than the failure.
    let beside = origin.extraction_directory();
    let mut directory = beside.clone();
    if std::fs::create_dir_all(&directory).is_err() {
        directory = std::env::temp_dir().join(format!("tequila-{}.textures", origin.stem));
        if std::fs::create_dir_all(&directory).is_err() {
            warnings.push(format!(
                "{name} is stored inside the model and could not be written \
                 out, to {} or to a temporary folder; that map will not appear",
                beside.display()
            ));
            return beside.join(name);
        }
        warnings.push(format!(
            "{} is not writable, so the model's own images were put in {} \
             instead; moving the project will leave them behind",
            beside.display(),
            directory.display()
        ));
    }

    let path = directory.join(name);
    if let Err(e) = std::fs::write(&path, bytes) {
        warnings.push(format!(
            "{name} is stored inside the model and could not be written to {}: \
             {e}; that map will not appear",
            path.display()
        ));
    }
    path
}

/// Read bytes whose format is named by `extension`, without touching the
/// filesystem. `sibling` resolves companion files.
pub fn read_format(
    bytes: &[u8],
    extension: &str,
    name: &str,
    sibling: &dyn Fn(&str) -> Option<Vec<u8>>,
) -> Result<RawScene, ImportError> {
    match extension {
        "obj" => obj::read(bytes, name, sibling),
        "stl" => stl::read(bytes, name),
        "ply" => ply::read(bytes, name),
        "3mf" => three_mf::read(bytes, name),
        "fbx" => fbx::read(bytes, name),
        "gltf" | "glb" => gltf::read(bytes, name, sibling),
        "usda" | "usd" | "usdc" => usd::read(bytes, name),
        "usdz" => usd::read_package(bytes, name),
        "step" | "stp" => step::read(bytes, name),
        "igs" | "iges" => iges::read(bytes, name),
        "ifc" => ifc::read(bytes, name),
        "3dm" => rhino::read(bytes, name),
        "blend" => blend::read(bytes, name),
        "bip" => bip_scene::read(bytes, name, bip_scene::Pictures::Sibling(sibling), step::Tessellation::default()),
        "ksp" => bip_scene::read_package(bytes, name, step::Tessellation::default()),
        other => Err(ImportError::UnknownFormat(format!(".{other}"))),
    }
}

/// Run the post-process pipeline and turn the result into a command.
pub fn build(
    document: &SceneDocument,
    parent: Option<NodeId>,
    scene: RawScene,
    options: &ImportOptions,
    // Where the file came from, which is what a texture URI is relative to.
    // `None` when the caller has only bytes, in which case a texture is found
    // only if its URI is already absolute.
    origin: Option<Origin<'_>>,
) -> Result<(Command, ImportReport), ImportError> {
    let (scene, processed, report) = prepare_scene(scene, options)?;
    finish_build(document, parent, scene, processed, report, options, origin)
}

/// The half of [`build`] that needs no document.
fn prepare_scene(mut scene: RawScene, options: &ImportOptions) -> Result<(RawScene, Processed, ImportReport), ImportError> {
    scene.validate().map_err(ImportError::Malformed)?;
    show_vertex_colours(&mut scene);
    let mut report = ImportReport {
        meshes_read: scene.meshes.len(),
        warnings: std::mem::take(&mut scene.warnings),
        ..Default::default()
    };

    // §3.4: a unit the file states, or the user chose, is honoured by
    // converting the geometry into metres, which is what a document stores
    // whatever unit it shows. Presets' depths and radii, the camera's focal
    // length and the Material tab's millimetres all assume it, so a part a
    // CAD package exported in millimetres, kept as its numbers, rendered a
    // thousand times its size: milk as solid as plastic, and a bump of half
    // a millimetre invisible. A guessed unit is not applied here; the
    // application puts the guess to the user.
    if let Some(unit) = options.source_unit.or(scene.source_unit) {
        if unit != LengthUnit::Unspecified {
            rescale(&mut scene, unit.to_metres());
        }
    }
    let processed = process(&scene, options, &mut report)?;
    resolve_units(&scene, &processed.0, options, &mut report);
    Ok((scene, processed, report))
}

/// Colours painted on the vertices, shown: the base colour of every material
/// a coloured mesh wears is multiplied by them, as glTF's COLOR_0 asks. A
/// mesh without colours reads white there, so a material it shares is
/// unchanged on it. A coloured mesh with no material is given one.
///
/// Without this the colours were imported and nothing showed them: a ZBrush
/// polypaint, a scan's colours and a glTF's painted vertices all rendered as
/// a plain finish, and only a Vertex Color node added by hand brought them
/// back.
fn show_vertex_colours(scene: &mut RawScene) {
    use tequila_materials::graph::{Node, NodeKind, Socket, Value};
    use tequila_materials::material_type::{MaterialType, Param};

    let mut own: Option<usize> = None;
    let mut shown = std::collections::BTreeSet::new();
    for i in 0..scene.meshes.len() {
        let mesh = &scene.meshes[i];
        if mesh.colors.is_empty() || mesh.colors.len() != mesh.positions.len() {
            continue;
        }
        let material = match mesh.material.filter(|&m| m < scene.materials.len()) {
            Some(material) => material,
            None => *own.get_or_insert_with(|| {
                scene.materials.push(tequila_scene::material::MaterialDefinition::new(
                    "Vertex colours",
                    MaterialType::Plastic,
                    tequila_materials::openpbr::Material::plastic(tequila_core::spectrum::Spectrum::ONE, 0.45),
                ));
                scene.materials.len() - 1
            }),
        };
        scene.meshes[i].material = Some(material);
        if !shown.insert(material) {
            continue;
        }
        let graph = &mut scene.materials[material].graph;
        // A material that reads them already - a Blender material with a
        // Color Attribute node - shows them its own way.
        if graph.nodes().any(|(_, n)| matches!(n.kind, NodeKind::VertexColor)) {
            continue;
        }
        let output = graph.output();
        let colours = graph.add_node(Node::new(NodeKind::VertexColor));
        // Whatever gave the base colour before - a picture, or the colour
        // itself - times the vertices'.
        let driver = graph
            .links()
            .iter()
            .find(|l| l.to == output && l.to_socket == Socket::Param(Param::BaseColor))
            .map(|l| (l.from, l.from_socket));
        let base = graph.material().base_color;
        let by = match driver {
            Some(driver) => Some(driver),
            None if (base.max_component() - base.min_component()).abs() < 1e-4 && base.max_component() > 0.999 => None,
            None => Some((graph.add_node(Node::new(NodeKind::Constant(Value::Color(base)))), 0)),
        };
        match by {
            None => graph.connect(colours, output, Socket::Param(Param::BaseColor)),
            Some((from, socket)) => {
                let product = graph.add_node(Node::new(NodeKind::Multiply));
                graph.connect(colours, product, Socket::Input(0));
                graph.connect_output(from, socket, product, Socket::Input(1));
                graph.connect(product, output, Socket::Param(Param::BaseColor));
            }
        }
    }
}

/// The half of [`build`] that gives the import the document's keys.
fn finish_build(
    document: &SceneDocument,
    parent: Option<NodeId>,
    scene: RawScene,
    (meshes, remap, offsets): Processed,
    mut report: ImportReport,
    options: &ImportOptions,
    origin: Option<Origin<'_>>,
) -> Result<(Command, ImportReport), ImportError> {

    // Reserve the keys the command will use. Everything below refers to nodes
    // by their eventual `NodeId`, which is why this happens before the nodes
    // are built rather than after.
    let extra_nodes = 0;
    let (mesh_keys, material_keys, node_ids) = reserve_keys(
        document,
        meshes.len(),
        scene.materials.len(),
        scene.nodes.len() + extra_nodes,
    );

    // Each node's place in the file, which is what an update of the model
    // matches it by (`docs/03` §2.3).
    let path_keys = tequila_scene::reimport::keys_of(
        &scene.nodes.iter().map(|n| (n.name.clone(), n.parent)).collect::<Vec<_>>(),
    );

    let mut nodes = Vec::with_capacity(scene.nodes.len());
    for (i, source) in scene.nodes.iter().enumerate() {
        let id = node_ids[i];
        let mut node = SceneNode::new(id, source.name.clone(), NodeKind::Group);
        node.path_key = Some(path_keys[i].clone());
        node.parent = source.parent.map(|p| node_ids[p]).or(parent);
        node.transform = source.transform;
        node.metadata = source.metadata.clone();
        node.layers = source.layers.clone();
        if source.hidden {
            node.visible = false;
        }

        if let Some(raw_mesh) = source.mesh {
            let kept = remap[raw_mesh];
            node.kind = NodeKind::Part {
                mesh: mesh_keys[kept],
            };
            // An instance of an already-imported shape sits at a different
            // place in its own local space, and the difference moves into the
            // node's transform (§6.4).
            let offset = offsets[raw_mesh];
            if offset != Vec3::ZERO {
                let shifted = source.transform.matrix * Mat4::translation(offset);
                node.transform = Transform::from_matrix(shifted).unwrap_or(source.transform);
            }
            node.material = scene.meshes[raw_mesh]
                .material
                .map(|m| material_keys[m])
                .or(node.material);
        }
        nodes.push(node);
    }

    // Children must be listed on their parents, since `reinsert` restores a
    // subtree by its stored links.
    let mut children: BTreeMap<NodeId, Vec<NodeId>> = BTreeMap::new();
    for (i, source) in scene.nodes.iter().enumerate() {
        if let Some(p) = source.parent {
            children.entry(node_ids[p]).or_default().push(node_ids[i]);
        }
    }
    for node in &mut nodes {
        if let Some(list) = children.remove(&node.id) {
            node.children = list;
        }
    }

    // Stood the way it was drawn, before it is set on the floor. A file
    // with its own cameras and lighting is turned with them or not at all:
    // not, and said so.
    if let Some(turn) = options.up_axis.turn().and_then(Transform::from_matrix) {
        if scene.setup.is_some() {
            report.warnings.push(format!("{} was not applied: the file brings its own cameras and lighting, which would no longer match", options.up_axis.label()));
        } else {
            for &root in &scene.roots {
                nodes[root].transform = turn * nodes[root].transform;
            }
        }
    }

    // On the floor. Only for a model imported at the top of the tree: under
    // a parent, it is being placed relative to something else on purpose.
    if options.place_on_ground && parent.is_none() {
        let index_of: BTreeMap<NodeId, usize> = nodes.iter().enumerate().map(|(i, n)| (n.id, i)).collect();
        let world = |mut i: usize| {
            let mut transform = nodes[i].transform;
            while let Some(p) = nodes[i].parent.and_then(|p| index_of.get(&p).copied()) {
                transform = nodes[p].transform * transform;
                i = p;
            }
            transform
        };
        let kept_at: std::collections::HashMap<_, usize> = mesh_keys.iter().enumerate().map(|(i, &k)| (k, i)).collect();
        // What is shown stands on the floor: a hidden variant beside it,
        // larger or lower, must not lift the model off it. Only when
        // something is shown at all.
        let shown = |mut i: usize| loop {
            if !nodes[i].visible {
                return false;
            }
            match nodes[i].parent.and_then(|p| index_of.get(&p).copied()) {
                Some(p) => i = p,
                None => return true,
            }
        };
        let any_shown = (0..nodes.len()).any(|i| matches!(nodes[i].kind, NodeKind::Part { .. }) && shown(i));
        let mut lowest = f32::INFINITY;
        for (i, node) in nodes.iter().enumerate() {
            let NodeKind::Part { mesh } = node.kind else { continue };
            if any_shown && !shown(i) {
                continue;
            }
            let Some(&kept) = kept_at.get(&mesh) else { continue };
            let world = world(i);
            // The box's lowest corner is the part's lowest point only when
            // the part is square to the floor. Turned any other way the box
            // of the box sits lower than anything in it - a ball under a 45°
            // turn by a seventh of its size - and the model floated above the
            // floor, its shadow apart from it. The lowest vertex, then.
            let row = world.matrix.m[1];
            let square = [row[0], row[1], row[2]].iter().filter(|v| v.abs() > 1e-6).count() <= 1;
            let low = if square {
                let bounds = meshes[kept].bounds().transformed(&world);
                if bounds.is_empty() { f32::INFINITY } else { bounds.min.y }
            } else {
                meshes[kept].positions.iter().map(|p| row[0] * p.x + row[1] * p.y + row[2] * p.z + row[3]).fold(f32::INFINITY, f32::min)
            };
            lowest = lowest.min(low);
        }
        if lowest.is_finite() && lowest != 0.0 {
            let lift = Transform::translation(Vec3 {
                x: 0.0,
                y: -lowest,
                z: 0.0,
            });
            for &root in &scene.roots {
                nodes[root].transform = lift * nodes[root].transform;
            }
            report.lifted = -lowest;
        }
    }

    report.nodes = nodes.len();
    report.meshes_kept = meshes.len();
    report.triangles = meshes.iter().map(|m| m.triangle_count()).sum();

    // The scene's setup, with the document's keys, its cameras moved with
    // the model.
    if let Some(raw) = &scene.setup {
        let mut raw = (**raw).clone();
        raw.lift(report.lifted);
        let parts = |list: &[usize]| list.iter().filter_map(|&i| node_ids.get(i).copied()).collect::<Vec<_>>();
        report.setup = Some(Box::new(SceneSetup {
            cameras: raw.cameras,
            active_camera: raw.active_camera,
            environment: raw.environment,
            studios: raw.studios,
            image_style: raw.image_style,
            render: raw.render,
            multi_materials: raw
                .multi_materials
                .iter()
                .map(|m| tequila_scene::studio::MultiMaterial {
                    id: 0,
                    name: m.name.clone(),
                    variants: m.variants.iter().filter_map(|&v| material_keys.get(v).copied()).collect(),
                    active: m.active,
                    parts: parts(&m.parts),
                })
                .collect(),
            model_sets: raw.model_sets.iter().map(|s| tequila_scene::studio::ModelSet { name: s.name.clone(), nodes: parts(&s.nodes), always_visible: false }).collect(),
            active_model_set: raw.active_model_set,
            lighting: raw.lighting.map(|l| {
                Box::new(SceneLighting { lights: l.lights, environment: l.environment, look: l.look, model: scene.roots.first().and_then(|&r| node_ids.get(r).copied()) })
            }),
        }));
    }

    // Texture ids, and the materials renumbered onto them.
    //
    // The reader numbered its images from zero because it is not allowed to
    // look at the document; the document's own ids are reserved here and the
    // graphs rewritten to match.
    let texture_ids = reserve_texture_ids(document, scene.textures.len());
    let mut materials = scene.materials.clone();
    if !texture_ids.is_empty() {
        for material in &mut materials {
            let ids = &texture_ids;
            material.graph.remap_textures(&|local| {
                ids.get(local.0 as usize).copied().unwrap_or(local)
            });
        }
    }

    let textures: Vec<_> = texture_ids
        .iter()
        .copied()
        .zip(scene.textures.iter())
        .map(|(id, raw)| {
            let relative = crate::gltf::percent_decode(&raw.uri);
            if let Some(bytes) = &raw.embedded {
                let path = extract(&relative, bytes, origin, &mut report.warnings);
                return (
                    id,
                    tequila_scene::textures::TextureSource::new(path, raw.role),
                );
            }
            let mut path = match origin {
                Some(origin) => origin.directory.join(&relative),
                None => std::path::PathBuf::from(&relative),
            };
            // Where else the file named it: an FBX's absolute path, for a
            // model moved away from its pictures on the machine that made it.
            if !path.exists() {
                if let Some(other) = raw.elsewhere.as_deref().map(|p| match origin {
                    Some(origin) => origin.directory.join(p),
                    None => std::path::PathBuf::from(p),
                }) {
                    if other.exists() {
                        path = other;
                    }
                }
            }
            // A map named by where it was on the author's machine
            // (`C:\Users\artist\tex\wood.jpg`), or in a folder that did not
            // come with the model, is usually sent beside the model.
            if !path.exists() {
                let file = relative.rsplit(['/', '\\']).next().unwrap_or(&relative);
                if let Some(beside) = origin.map(|origin| origin.directory.join(file)).filter(|p| p.exists()) {
                    path = beside;
                }
            }
            if !path.exists() {
                report.warnings.push(format!(
                    "{relative} is referenced by the model and not beside it; \
                     that map will not appear"
                ));
            } else if !tequila_texture::image::Image::is_decodable(&path) {
                // Existing but undecodable was the quieter of the two
                // failures, and the worse one. The map is listed in the
                // panel, the graph refers to it, the file is right there
                // — and the render comes out flat, because the decode
                // fails later and the node falls back to the parameter's
                // own colour. Nothing along that chain has anywhere to
                // put a complaint, so the complaint belongs here.
                let formats = tequila_texture::image::Image::DECODABLE.join(", ");
                report.warnings.push(format!(
                    "{relative} is in a format this renderer cannot read \
                     ({formats} only); that map will not appear"
                ));
            }
            (id, tequila_scene::textures::TextureSource::new(path, raw.role))
        })
        .collect();
    report.textures = textures.len();

    let payload = ImportPayload {
        meshes: mesh_keys.iter().copied().zip(meshes.into_iter().map(std::sync::Arc::new)).collect(),
        textures,
        materials: material_keys
            .iter()
            .copied()
            .zip(materials)
            .collect::<Vec<(MaterialKey, _)>>(),
        roots: scene.roots.iter().map(|&r| node_ids[r]).collect(),
        nodes,
    };
    Ok((
        Command::Import {
            payload: Box::new(payload),
        },
        report,
    ))
}

/// The meshes the import keeps, a map from each raw mesh to the kept mesh that
/// stands in for it, and the translation each raw mesh's node must absorb to
/// use that stand-in (§6.4).
type Processed = (Vec<Mesh>, Vec<usize>, Vec<Vec3>);

/// The §6.1 pipeline, steps 1-6.
///
/// Step 1, triangulation, happens in the readers: OBJ fans its polygons, PLY
/// fans or clips its own, ufbx divides an FBX's, and the other formats are
/// triangles already, so nothing arrives here untriangulated. Step 7, unit
/// conversion, is [`resolve_units`]; step 8, material mapping, belongs to
/// each reader because it is format-specific.
fn process(
    scene: &RawScene,
    options: &ImportOptions,
    report: &mut ImportReport,
) -> Result<Processed, ImportError> {
    let mut processed = Vec::with_capacity(scene.meshes.len());
    // Counted for the import dialog's bar, and stopped between meshes on
    // its Cancel.
    let watch = watch::current();

    for (i, raw) in scene.meshes.iter().enumerate() {
        if let Some(watch) = &watch {
            if watch.is_cancelled() {
                return Err(ImportError::Cancelled);
            }
            watch.count(i, scene.meshes.len());
        }
        let mut mesh = Mesh::new(raw.positions.clone(), raw.indices.clone());
        mesh.normals = raw.normals.clone();
        if !raw.uvs.is_empty() {
            mesh.uv_sets = vec![raw.uvs.clone()];
        }
        if raw.colors.len() == raw.positions.len() {
            mesh.colors = raw.colors.clone();
        }
        mesh.edge_lines = raw.edge_lines.clone();

        // Step 5 runs early as well as late: welding and normal generation
        // both index into the buffers, and a bad index there is a panic rather
        // than an error.
        let dropped = mesh
            .validate_and_clean()
            .map_err(|e| ImportError::Malformed(format!("mesh {i} (`{}`): {e}", raw.name)))?;
        report.triangles_dropped += dropped;

        // Step 2.
        if options.join_identical_vertices {
            report.vertices_welded += mesh.join_identical_vertices();
        }

        // Step 3 — only when absent, which §6.1 is emphatic about.
        if mesh.normals.is_empty() {
            mesh.generate_normals(options.smoothing_angle);
            report.meshes_given_normals += 1;
        }

        // Step 4.
        if options.generate_tangents && mesh.generate_tangents() {
            report.meshes_given_tangents += 1;
        }

        mesh.recompute_bounds();
        processed.push(mesh);
    }

    // Step 6: instancing.
    let mut kept: Vec<Mesh> = Vec::new();
    let mut remap = vec![0usize; processed.len()];
    let mut offsets = vec![Vec3::ZERO; processed.len()];
    let mut by_hash: BTreeMap<u64, Vec<usize>> = BTreeMap::new();

    for (i, mesh) in processed.into_iter().enumerate() {
        if !options.detect_instances {
            remap[i] = kept.len();
            kept.push(mesh);
            continue;
        }
        let hash = mesh.content_hash();
        let candidates = by_hash.entry(hash).or_default();
        // §6.4: "Guard against false positives by comparing full buffers on
        // hash match." The hash only groups; this decides.
        match candidates
            .iter()
            .find(|&&candidate| kept[candidate].is_same_shape_as(&mesh))
        {
            Some(&candidate) => {
                remap[i] = candidate;
                offsets[i] = centroid(&mesh) - centroid(&kept[candidate]);
                report.instances_detected += 1;
            }
            None => {
                let index = kept.len();
                candidates.push(index);
                remap[i] = index;
                kept.push(mesh);
            }
        }
    }

    Ok((kept, remap, offsets))
}

/// Centroid in `f64`, matching what `is_same_shape_as` compares. Summing
/// thousands of large coordinates in `f32` loses the low bits that distinguish
/// one placement from another.
fn centroid(mesh: &Mesh) -> Vec3 {
    if mesh.positions.is_empty() {
        return Vec3::ZERO;
    }
    let (mut x, mut y, mut z) = (0.0f64, 0.0f64, 0.0f64);
    for p in &mesh.positions {
        x += p.x as f64;
        y += p.y as f64;
        z += p.z as f64;
    }
    let n = mesh.positions.len() as f64;
    tequila_core::math::vec3((x / n) as f32, (y / n) as f32, (z / n) as f32)
}

/// Scale everything the file placed by `ratio`: the meshes' vertices, and
/// each node's translation. Conjugating every local transform by the same
/// uniform scale scales the world transforms the same way and leaves their
/// rotations alone.
pub(crate) fn rescale(scene: &mut RawScene, ratio: f64) {
    if !ratio.is_finite() || ratio <= 0.0 || (ratio - 1.0).abs() < 1e-9 {
        return;
    }
    let k = ratio as f32;
    for mesh in &mut scene.meshes {
        for p in &mut mesh.positions {
            *p = *p * k;
        }
        for p in &mut mesh.edge_lines {
            *p = *p * k;
        }
    }
    if let Some(setup) = &mut scene.setup {
        setup.rescale(k);
    }
    let Some(scale) = Transform::from_matrix(Mat4::scale(Vec3::splat(k))) else {
        return;
    };
    for node in &mut scene.nodes {
        node.transform = scale * node.transform * scale.inverted();
    }
}

/// Step 7. Decides *what unit the file is in*. The unit the document shows
/// lengths in is `Command::SetUnits`, which is the user's decision, not the
/// importer's.
fn resolve_units(
    scene: &RawScene,
    meshes: &[Mesh],
    options: &ImportOptions,
    report: &mut ImportReport,
) {
    if let Some(unit) = options.source_unit {
        report.source_unit = unit;
        return;
    }
    if let Some(unit) = scene.source_unit {
        report.source_unit = unit;
        return;
    }
    report.source_unit = guess_unit(meshes);
    report.unit_was_guessed = true;
}

/// §3.4's bounding-box heuristic, for formats that carry no units: "a
/// 0.05-unit object is probably metres; a 50,000-unit object is probably
/// millimetres".
///
/// A guess, offered to the user rather than applied silently — `unit_was_guessed`
/// is what tells the import dialog to ask.
pub fn guess_unit(meshes: &[Mesh]) -> LengthUnit {
    let extent = meshes
        .iter()
        .map(|m| m.bounds().diagonal().length())
        .fold(0.0f32, f32::max);
    guess_from_extent(extent)
}

/// [`guess_unit`] for meshes whose largest diagonal is `extent`.
fn guess_from_extent(extent: f32) -> LengthUnit {
    if extent <= 0.0 || !extent.is_finite() {
        return LengthUnit::Unspecified;
    }
    // Bands chosen so a product-sized object lands on the unit a designer of
    // that product would have modelled it in.
    match extent {
        e if e < 0.5 => LengthUnit::Metre,
        e if e < 50.0 => LengthUnit::Centimetre,
        _ => LengthUnit::Millimetre,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tequila_core::math::vec3;
    use tequila_scene::CommandBus;

    /// A packed picture keeps its name in any script, so two named in
    /// Chinese are two files; what could climb out of the folder still
    /// cannot.
    #[test]
    fn a_packed_pictures_name_keeps_its_letters() {
        assert_eq!(plain_file_name("皮革.png"), "皮革.png");
        assert_ne!(plain_file_name("皮革.png"), plain_file_name("金属.png"));
        assert_eq!(plain_file_name("レザー 가죽 चमड़ा cuero.jpg"), "レザー_가죽_चमड़ा_cuero.jpg");
        assert_eq!(plain_file_name("a/b\\c:d"), "a_b_c_d");
        assert!(!plain_file_name("..\\..\\x.png").contains(['/', '\\']));
    }

    fn cube_obj(offset: [f32; 3]) -> String {
        let [dx, dy, dz] = offset;
        let mut text = String::new();
        for (x, y, z) in [
            (0.0, 0.0, 0.0),
            (1.0, 0.0, 0.0),
            (1.0, 1.0, 0.0),
            (0.0, 1.0, 0.0),
        ] {
            text.push_str(&format!("v {} {} {}\n", x + dx, y + dy, z + dz));
        }
        text.push_str("f 1 2 3 4\n");
        text
    }

    fn import_text(
        text: &str,
        extension: &str,
        options: &ImportOptions,
    ) -> (SceneDocument, ImportReport) {
        let mut document = SceneDocument::new();
        let mut bus = CommandBus::new();
        let scene = read_format(text.as_bytes(), extension, "test", &|_| None).unwrap();
        let (command, report) = build(&document, None, scene, options, None).unwrap();
        bus.apply(&mut document, command).unwrap();
        document.validate().unwrap();
        (document, report)
    }

    /// A model centred on its origin is set on the floor, and one floating
    /// above it is brought down; switching the option off leaves both where
    /// the file put them.
    #[test]
    fn a_model_is_set_on_the_ground() {
        let lowest = |document: &SceneDocument| document.bounds().min.y;
        let centred = cube_obj([0.0, -0.5, 0.0]);
        let (document, report) = import_text(&centred, "obj", &Default::default());
        assert!(lowest(&document).abs() < 1e-6, "the model's lowest point is at {}", lowest(&document));
        assert!((report.lifted - 0.5).abs() < 1e-6);

        let floating = cube_obj([0.0, 3.0, 0.0]);
        let (document, report) = import_text(&floating, "obj", &Default::default());
        assert!(lowest(&document).abs() < 1e-6, "a floating model stayed up at {}", lowest(&document));
        assert!((report.lifted + 3.0).abs() < 1e-6);

        let kept = ImportOptions {
            place_on_ground: false,
            ..Default::default()
        };
        let (document, report) = import_text(&centred, "obj", &kept);
        assert!((lowest(&document) + 0.5).abs() < 1e-6);
        assert_eq!(report.lifted, 0.0);
    }

    /// A model drawn Z up, imported as Z up, stands Y up: a 1 x 1 x 3 tower
    /// along Z comes in 3 tall and on the floor, its front (-Y in the file)
    /// toward the camera (+Z). Each up axis brings its own up to +Y.
    #[test]
    fn a_model_drawn_z_up_stands_up() {
        let mut text = String::new();
        for (x, y, z) in [(0.0, 0.0, 0.0), (1.0, 0.0, 0.0), (1.0, 1.0, 0.0), (0.0, 1.0, 0.0), (0.0, 0.0, 3.0), (1.0, 0.0, 3.0), (1.0, 1.0, 3.0), (0.0, 1.0, 3.0)] {
            text.push_str(&format!("v {x} {y} {z}\n"));
        }
        text.push_str("f 1 2 3 4\nf 5 6 7 8\n");
        let lying = import_text(&text, "obj", &Default::default()).0.bounds();
        assert!((lying.diagonal().z - 3.0).abs() < 1e-5, "as the file says, it lies along Z: {lying:?}");
        let options = ImportOptions { up_axis: UpAxis::Z, ..Default::default() };
        let (document, report) = import_text(&text, "obj", &options);
        let standing = document.bounds();
        assert!((standing.diagonal().y - 3.0).abs() < 1e-5, "Z up, it stands 3 tall: {standing:?}");
        assert!(standing.min.y.abs() < 1e-5, "and on the floor");
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        // The file's -Y face, its front, now faces +Z.
        let front = UpAxis::Z.turn().unwrap().transform_vector(-Vec3::Y);
        assert!((front - Vec3::Z).length() < 1e-5, "{front:?}");
        for axis in UpAxis::ALL {
            let up = match axis {
                UpAxis::AsFile | UpAxis::Y => Vec3::Y,
                UpAxis::Z => Vec3::Z,
                UpAxis::X => Vec3::X,
                UpAxis::NegativeY => -Vec3::Y,
                UpAxis::NegativeZ => -Vec3::Z,
                UpAxis::NegativeX => -Vec3::X,
            };
            let turned = axis.turn().map_or(up, |t| t.transform_vector(up));
            assert!((turned - Vec3::Y).length() < 1e-5, "{axis:?}: {turned:?}");
            assert_eq!(UpAxis::from_key(axis.key()), Some(axis));
        }
    }

    /// A part turned at an angle lands with its lowest point on the floor,
    /// not lifted by the corner of a box around its turned box.
    #[test]
    fn a_turned_model_is_set_on_the_ground_by_its_lowest_point() {
        // A diamond in the YZ plane, its points on the axes, turned 45°
        // about X: the lowest point is then at -0.71, where the box of its
        // turned box says -1.41.
        let mut mesh = raw::RawMesh::default();
        mesh.positions = vec![vec3(0.0, 1.0, 0.0), vec3(0.0, 0.0, 1.0), vec3(0.0, -1.0, 0.0), vec3(0.0, 0.0, -1.0)];
        mesh.indices = vec![0, 1, 2, 0, 2, 3];
        let mut part = raw::RawNode::part("Diamond", 0);
        part.transform = Transform::rotation(Vec3::X, std::f32::consts::FRAC_PI_4);
        let scene = raw::RawScene { meshes: vec![mesh], nodes: vec![part], roots: vec![0], ..Default::default() };
        let document = SceneDocument::new();
        let (command, report) = build(&document, None, scene, &ImportOptions::default(), None).unwrap();
        let tequila_scene::Command::Import { payload } = command else { panic!("an import") };
        let node = &payload.nodes[0];
        let (_, mesh) = &payload.meshes[0];
        let lowest = mesh.positions.iter().map(|&p| node.transform.point(p).y).fold(f32::INFINITY, f32::min);
        assert!(lowest.abs() < 1e-4, "the lowest point is at {lowest}, lifted {}", report.lifted);
    }

    /// An OBJ whose vertices carry colours brings them in, decoded from the
    /// display values the extension writes; two parts of the same shape
    /// painted differently stay two meshes.
    #[test]
    fn obj_vertex_colours_come_in_and_keep_parts_apart() {
        let text = "o red\nv 0 0 0 1 0 0\nv 1 0 0 1 0 0\nv 1 1 0 1 0 0\nv 0 1 0 1 0 0\nf 1 2 3 4\n\
                    o grey\nv 5 0 0 0.5 0.5 0.5\nv 6 0 0 0.5 0.5 0.5\nv 6 1 0 0.5 0.5 0.5\nv 5 1 0 0.5 0.5 0.5\nf 5 6 7 8\n";
        let (document, report) = import_text(text, "obj", &Default::default());
        assert_eq!(report.instances_detected, 0, "differently coloured parts were taken for one");
        let meshes: Vec<&Mesh> = document.geometry.iter().map(|(_, m)| m).collect();
        assert_eq!(meshes.len(), 2);
        let red = meshes.iter().find(|m| m.colors.first().is_some_and(|c| c.x > 0.9)).expect("the red part");
        assert_eq!(red.colors.len(), red.positions.len());
        let grey = meshes.iter().find(|m| m.colors.first().is_some_and(|c| c.x < 0.9)).expect("the grey part");
        // 0.5 on screen is about 0.214 linear.
        assert!((grey.colors[0].x - 0.214).abs() < 0.01, "not decoded: {:?}", grey.colors[0]);
    }

    /// Painted vertices are shown: the parts that carry colours wear a
    /// material whose base colour is the vertices' - a material of their own
    /// when they had none, the one they had multiplied when they did - and a
    /// part without colours keeps its material as it was.
    #[test]
    fn vertex_colours_are_shown_on_the_parts_that_carry_them() {
        use tequila_materials::graph::{NodeKind, Socket};
        use tequila_materials::material_type::Param;
        // Whether a part's material reads the vertices' colours into its base
        // colour, through whatever lies between.
        let reads_colours = |document: &SceneDocument, coloured: bool| -> Vec<bool> {
            document
                .tree
                .iter()
                .filter_map(|n| match n.kind {
                    tequila_scene::tree::NodeKind::Part { mesh } => {
                        let has = document.geometry.get(mesh).is_some_and(|g| !g.colors.is_empty());
                        (has == coloured).then_some(n.material)
                    }
                    _ => None,
                })
                .map(|material| {
                    let Some(graph) = material.and_then(|m| document.materials.get(m)).map(|d| &d.graph) else {
                        return false;
                    };
                    let output = graph.output();
                    let mut stack: Vec<_> = graph
                        .links()
                        .iter()
                        .filter(|l| l.to == output && l.to_socket == Socket::Param(Param::BaseColor))
                        .map(|l| l.from)
                        .collect();
                    while let Some(id) = stack.pop() {
                        if matches!(graph.node(id).map(|n| &n.kind), Some(NodeKind::VertexColor)) {
                            return true;
                        }
                        stack.extend(graph.links().iter().filter(|l| l.to == id).map(|l| l.from));
                    }
                    false
                })
                .collect()
        };

        // No material at all: one is made, for the painted part only.
        let text = "o painted
v 0 0 0 1 0 0
v 1 0 0 0 1 0
v 1 1 0 0 0 1
f 1 2 3
o plain
v 5 0 0
v 6 0 0
v 6 1 0
f 4 5 6
";
        let (document, _) = import_text(text, "obj", &Default::default());
        assert_eq!(reads_colours(&document, true), vec![true], "the painted part's material does not read its colours");
        assert_eq!(reads_colours(&document, false), vec![false], "the plain part was given the painted part's material");

        // A coloured glTF-style mesh with its own tinted material: multiplied.
        let mut scene = RawScene::default();
        scene.materials.push(tequila_scene::material::MaterialDefinition::new(
            "Tinted",
            tequila_materials::material_type::MaterialType::Plastic,
            tequila_materials::openpbr::Material::plastic(tequila_core::spectrum::spectrum(0.8, 0.2, 0.2), 0.4),
        ));
        scene.meshes.push(crate::raw::RawMesh {
            positions: vec![vec3(0.0, 0.0, 0.0), vec3(1.0, 0.0, 0.0), vec3(0.0, 1.0, 0.0)],
            colors: vec![tequila_core::math::vec4(0.5, 0.5, 0.5, 1.0); 3],
            indices: vec![0, 1, 2],
            material: Some(0),
            name: "tinted".into(),
            ..Default::default()
        });
        show_vertex_colours(&mut scene);
        let graph = &scene.materials[0].graph;
        let output = graph.output();
        let driver = graph.links().iter().find(|l| l.to == output && l.to_socket == Socket::Param(Param::BaseColor)).expect("driven");
        assert!(matches!(graph.node(driver.from).map(|n| &n.kind), Some(NodeKind::Multiply)), "the tint was replaced rather than multiplied");
        assert_eq!(scene.materials.len(), 1, "a material was made for a mesh that had one");
    }

    #[test]
    fn an_obj_becomes_a_valid_document() {
        let (document, report) = import_text(&cube_obj([0.0; 3]), "obj", &Default::default());

        assert_eq!(report.nodes, 1);
        assert_eq!(report.triangles, 2);
        assert_eq!(document.tree.len(), 1);
        assert_eq!(document.geometry.len(), 1);
    }

    /// The point of §6.4. Two identical parts at different places must share
    /// one mesh, with the difference moved into the node transforms.
    #[test]
    fn identical_parts_at_different_places_become_instances() {
        let mut text = String::new();
        text.push_str("g a\n");
        text.push_str(&cube_obj([0.0, 0.0, 0.0]));
        text.push_str("g b\n");
        // Faces below use absolute indices, so the second part's vertices are
        // 5..8. Written out rather than reusing `cube_obj`.
        for (x, y, z) in [
            (100.0, 0.0, 0.0),
            (101.0, 0.0, 0.0),
            (101.0, 1.0, 0.0),
            (100.0, 1.0, 0.0),
        ] {
            text.push_str(&format!("v {x} {y} {z}\n"));
        }
        text.push_str("f 5 6 7 8\n");

        let (document, report) = import_text(&text, "obj", &Default::default());

        assert_eq!(report.meshes_read, 2);
        assert_eq!(report.meshes_kept, 1, "the two parts are the same shape");
        assert_eq!(report.instances_detected, 1);
        assert_eq!(document.geometry.len(), 1);

        // And they must still be 100 units apart in the world.
        let parts: Vec<_> = document
            .tree
            .iter()
            .filter(|n| matches!(n.kind, NodeKind::Part { .. }))
            .collect();
        assert_eq!(parts.len(), 2);
        let world = |n: &SceneNode| document.tree.world_transform(n.id).point(Vec3::ZERO);
        let separation = (world(parts[1]) - world(parts[0])).length();
        assert!(
            (separation - 100.0).abs() < 1e-3,
            "the instance moved: separation {separation}"
        );
    }

    #[test]
    fn instancing_can_be_turned_off() {
        let mut text = cube_obj([0.0; 3]);
        text.push_str("g b\n");
        for (x, y, z) in [
            (0.0, 0.0, 0.0),
            (1.0, 0.0, 0.0),
            (1.0, 1.0, 0.0),
            (0.0, 1.0, 0.0),
        ] {
            text.push_str(&format!("v {x} {y} {z}\n"));
        }
        text.push_str("f 5 6 7 8\n");

        let options = ImportOptions {
            detect_instances: false,
            ..Default::default()
        };
        let (document, report) = import_text(&text, "obj", &options);
        assert_eq!(report.meshes_kept, 2);
        assert_eq!(document.geometry.len(), 2);
    }

    /// §6.1 point 3, the rule that keeps cylinders round.
    #[test]
    fn authored_normals_are_never_regenerated() {
        let obj = "v 0 0 0\nv 1 0 0\nv 0 1 0\nvn 0 1 0\nvn 0 1 0\nvn 0 1 0\nf 1//1 2//2 3//3\n";
        let (document, report) = import_text(obj, "obj", &Default::default());

        assert_eq!(report.meshes_given_normals, 0);
        let mesh = document.geometry.iter().next().unwrap().1;
        for n in &mesh.normals {
            // The authored normal is +Y, deliberately at odds with the +Z the
            // geometry would give.
            assert!((n.y - 1.0).abs() < 1e-5, "normal {n:?} was regenerated");
        }
    }

    #[test]
    fn a_mesh_without_normals_gets_them() {
        let (document, report) = import_text(&cube_obj([0.0; 3]), "obj", &Default::default());
        assert_eq!(report.meshes_given_normals, 1);
        let mesh = document.geometry.iter().next().unwrap().1;
        assert_eq!(mesh.normals.len(), mesh.vertex_count());
    }

    #[test]
    fn the_unit_guess_follows_the_bounding_box() {
        let small = Mesh::new(vec![Vec3::ZERO, vec3(0.05, 0.0, 0.0)], vec![]);
        let large = Mesh::new(vec![Vec3::ZERO, vec3(50_000.0, 0.0, 0.0)], vec![]);
        assert_eq!(guess_unit(&[small]), LengthUnit::Metre);
        assert_eq!(guess_unit(&[large]), LengthUnit::Millimetre);
        assert_eq!(guess_unit(&[]), LengthUnit::Unspecified);
    }

    /// glTF states its unit, so nothing is guessed; OBJ does not, so the guess
    /// is flagged for the dialog to ask about.
    #[test]
    fn a_stated_unit_is_honoured_and_a_guessed_one_is_flagged() {
        let (_, report) = import_text(&cube_obj([0.0; 3]), "obj", &Default::default());
        assert!(report.unit_was_guessed);

        let options = ImportOptions {
            source_unit: Some(LengthUnit::Inch),
            ..Default::default()
        };
        let (_, report) = import_text(&cube_obj([0.0; 3]), "obj", &options);
        assert_eq!(report.source_unit, LengthUnit::Inch);
        assert!(!report.unit_was_guessed);
    }

    #[test]
    fn an_unknown_extension_is_refused_by_name() {
        let error = read_format(b"", "sldprt", "x", &|_| None).unwrap_err();
        assert!(matches!(error, ImportError::UnknownFormat(_)));
        assert!(error.to_string().contains("sldprt"));

        // FBX used to be refused by name. It is read now, so an empty file
        // is a broken FBX, not a format turned away.
        let error = read_format(b"", "fbx", "x", &|_| None).unwrap_err();
        assert!(matches!(error, ImportError::Malformed(_)), "{error}");
        assert!(!error.to_string().contains("proprietary"), "{error}");
    }

    /// Every extension the application offers as a model is one a reader
    /// takes: the Import dialog's list and the readers cannot drift apart.
    #[test]
    fn every_model_extension_offered_has_a_reader() {
        for extension in MODEL_EXTENSIONS {
            let result = read_format(b"", extension, "x", &|_| None);
            assert!(!matches!(result, Err(ImportError::UnknownFormat(_))), ".{extension} has no reader");
        }
    }

    /// An import is one command, so one undo removes all of it.
    #[test]
    fn an_import_undoes_in_a_single_step() {
        let mut document = SceneDocument::new();
        let mut bus = CommandBus::new();
        let scene = read_format(cube_obj([0.0; 3]).as_bytes(), "obj", "test", &|_| None).unwrap();
        let (command, _) = build(&document, None, scene, &Default::default(), None).unwrap();

        bus.apply(&mut document, command).unwrap();
        assert_eq!(document.tree.len(), 1);

        bus.undo(&mut document).unwrap();
        assert_eq!(document.tree.len(), 0);
        assert_eq!(document.geometry.len(), 0, "the mesh must go with the node");
        document.validate().unwrap();
    }

    /// The import dialog's size line: a part written out as 120 x 60 x 30
    /// with no unit reads as millimetres, 12 x 6 x 3 cm, and stood Z up its
    /// height and depth change places. Placed by a node, it is measured
    /// where the node puts it, and a part switched off is not measured.
    #[test]
    fn the_preview_sizes_the_model_as_it_will_come_in() {
        let box_obj = "v 0 0 0\nv 120 0 0\nv 120 60 0\nv 0 60 30\nf 1 2 3\nf 1 3 4\n";
        let scene = read_format(box_obj.as_bytes(), "obj", "box", &|_| None).unwrap();
        let mut scene = scene;
        // A second, hidden part far away, which the size must ignore.
        let mut far = scene.meshes[0].clone();
        far.positions.iter_mut().for_each(|p| *p = *p + vec3(5000.0, 0.0, 0.0));
        scene.meshes.push(far);
        let mut hidden = raw::RawNode::part("far", scene.meshes.len() - 1);
        hidden.hidden = true;
        scene.nodes.push(hidden);
        scene.roots.push(scene.nodes.len() - 1);
        let model = ReadModel { scene, name: "box".into(), directory: None, path: None, brep: None };
        let preview = model.preview();
        assert_eq!(preview.stated_unit, None);
        assert_eq!(preview.guessed_unit, LengthUnit::Millimetre);
        assert!((preview.size - vec3(120.0, 60.0, 30.0)).length() < 1e-4, "{:?}", preview.size);
        assert!(!preview.divided && !preview.source_kept && !preview.has_setup);
        let as_file = preview.metres(None, UpAxis::AsFile);
        assert!((as_file - vec3(0.12, 0.06, 0.03)).length() < 1e-6, "{as_file:?}");
        let z_up = preview.metres(None, UpAxis::Z);
        assert!((z_up - vec3(0.12, 0.03, 0.06)).length() < 1e-6, "{z_up:?}");
        let inches = preview.metres(Some(LengthUnit::Inch), UpAxis::Y);
        assert!((inches.x - 120.0 * 0.0254).abs() < 1e-4, "{inches:?}");
    }

    /// A custom tessellation's name reads back as the same tolerances, and
    /// tolerances out of reach are held to what is sensible.
    #[test]
    fn a_custom_tessellation_round_trips_through_its_name() {
        use step::Tessellation;
        for preset in Tessellation::ALL {
            assert_eq!(Tessellation::from_label(&preset.name()), Some(preset));
        }
        let custom = Tessellation::custom(2.5e-4, 15f64.to_radians());
        assert_eq!(custom.name(), "Custom 0.00025 15°");
        let back = Tessellation::from_label(&custom.name()).unwrap();
        assert!((back.chord() - 2.5e-4).abs() < 1e-15 && (back.angle() - 15f64.to_radians()).abs() < 1e-9, "{back:?}");
        assert_eq!(back.label(), "Custom");
        let held = Tessellation::custom(1.0, 0.0);
        assert_eq!((held.chord(), held.angle()), (*Tessellation::CHORDS.end(), *Tessellation::ANGLES.start()));
        assert_eq!(Tessellation::from_label("Custom sideways"), None);
        assert_eq!(Tessellation::from_label("Coarse"), None);
    }

    #[test]
    fn the_detail_scale_runs_through_the_presets() {
        use step::Tessellation;
        // Each preset sits on the scale and is found there by name.
        let mut last = -1.0;
        for preset in Tessellation::ALL {
            let at = preset.detail();
            assert!(at > last, "{preset:?} at {at}");
            last = at;
            assert_eq!(Tessellation::at_detail(at), preset);
            assert_eq!(Tessellation::at_detail(at + 0.5), preset);
        }
        // Between them, a custom one whose chord and angle sit between.
        let between = Tessellation::at_detail(55.0);
        assert_eq!(between.label(), "Custom");
        assert!(between.chord() < Tessellation::High.chord() && between.chord() > Tessellation::Ultra.chord(), "{between:?}");
        assert!(between.angle() < Tessellation::High.angle() && between.angle() > Tessellation::Ultra.angle(), "{between:?}");
        assert!((between.detail() - 55.0).abs() < 1e-9);
        // The ends are the custom range's.
        assert_eq!(Tessellation::at_detail(0.0).chord(), *Tessellation::CHORDS.end());
        assert_eq!(Tessellation::at_detail(100.0).chord(), *Tessellation::CHORDS.start());
        assert!((Tessellation::at_detail(100.0).angle() - *Tessellation::ANGLES.start()).abs() < 1e-12);
        assert_eq!(Tessellation::at_detail(f64::NAN), Tessellation::Medium);
        // Asked for by its place.
        assert_eq!(Tessellation::from_label("Detail 33.3"), Some(Tessellation::Medium));
        assert_eq!(Tessellation::from_label("detail 55").map(|t| t.label()), Some("Custom"));
        assert_eq!(Tessellation::from_label("Detail 120"), None);
        // Finer means more triangles, coarser fewer, the same the same.
        // Within about a fifth of what a real 39-part STEP assembly gave.
        let near = |estimate: usize, real: f64| ((estimate as f64 - real) / real).abs() < 0.25;
        let medium = 258_086;
        assert!(near(Tessellation::Medium.estimate(medium, Tessellation::Draft), 136_066.0));
        assert!(near(Tessellation::Medium.estimate(medium, Tessellation::High), 490_070.0));
        assert!(near(Tessellation::Medium.estimate(medium, Tessellation::at_detail(55.0)), 679_090.0));
        assert!(near(Tessellation::Medium.estimate(medium, Tessellation::Ultra), 1_158_106.0));
        assert_eq!(Tessellation::High.estimate(10_000, Tessellation::High), 10_000);
    }
}
