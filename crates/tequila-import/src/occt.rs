//! STEP, and IGES where Tequila's own reader falls short, read through
//! OpenCASCADE, by `tequila-occt` (`native/occt`).
//!
//! truck, Tequila's pure-Rust reader, gets some CAD packages' surfaces
//! wrong: a 57 MB AP242 assembly written in metres lost a sixth of its
//! main part's faces and came out with splinters, after it had first hung.
//! OpenCASCADE, the CAD kernel the roadmap planned for this (M8), read the
//! same file in 33 s with every face. It runs as a program of its own,
//! started here, so a file it cannot handle costs that process rather than
//! Tequila's window, and its answer is the bodies, products and colours
//! [`crate::step`] lays out exactly as it lays out truck's.
//!
//! The helper reads IGES as well, through OpenCASCADE's IGES reader, for a
//! file Tequila's own reader ([`crate::iges`]) cannot read whole. Either
//! way its answer carries what the file says about each product and body
//! besides its shape: named attributes, the layers it is on (an IGES
//! file's levels) and whether they are all switched off.
//!
//! The helper repairs ("heals") the solids it reads and divides them side by
//! side on every core; OpenCASCADE itself does it one solid after another.
//! Should the helper crash on a file that way, it is asked once more in
//! OpenCASCADE's own way ([`Way`]). Both give the same answer, byte for byte.
//!
//! The helper is found beside Tequila (`occt/tequila-occt.exe`), where
//! `TEQUILA_OCCT` says, or in a development build's `native/occt/build`.
//! Without it, STEP is read by truck as before.

use crate::raw::RawMesh;
use tequila_core::math::vec3;
use tequila_format::json::{self, Value};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// How long a read may take before the helper is stopped and truck tries.
const LONGEST: Duration = Duration::from_secs(30 * 60);

/// The helper program, if there is one.
pub(crate) fn helper() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("TEQUILA_OCCT").map(PathBuf::from) {
        return path.is_file().then_some(path);
    }
    let name = if cfg!(windows) { "tequila-occt.exe" } else { "tequila-occt" };
    let beside = std::env::current_exe().ok().and_then(|exe| exe.parent().map(|dir| dir.join("occt").join(name)));
    let built = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../native/occt/build/occt").join(name);
    [beside, Some(built)].into_iter().flatten().find(|p| p.is_file())
}

/// What the helper read: the file's length unit in millimetres, each body
/// with its meshes by colour, and the products placing them.
pub(crate) struct Read {
    pub unit_mm: f64,
    pub bodies: Vec<Body>,
    pub products: Vec<Product>,
}

pub(crate) struct Body {
    pub name: String,
    pub faces: usize,
    pub lost: usize,
    /// sRGB-encoded colour, as the file wrote it, and the mesh in it.
    pub groups: Vec<(Option<[f32; 3]>, RawMesh)>,
    pub about: crate::step::About,
}

pub(crate) struct Product {
    pub name: String,
    /// Row-major, in the file's unit, relative to the parent product.
    pub matrix: [f32; 16],
    pub bodies: Vec<usize>,
    pub children: Vec<Product>,
    pub about: crate::step::About,
}

/// What the helper says about a product or a body: its attributes, its
/// layers, and whether they are all switched off. A helper built before it
/// wrote them gives none, which reads as a file that says nothing.
fn about(value: &Value) -> crate::step::About {
    let mut about = crate::step::About::default();
    if let Some(Value::Object(attributes)) = value.get("attributes") {
        for (key, value) in attributes {
            if let Some(text) = value.as_str() {
                about.set(key, text);
            }
        }
    }
    about.layers = value.get("layers").map(Value::as_array).unwrap_or(&[]).iter().filter_map(Value::as_str).map(str::to_string).collect();
    about.hidden = matches!(value.get("hidden"), Some(Value::Bool(true)));
    about
}

/// How far the helper has got: turning the file into shapes (percent), then
/// dividing their faces (done of total).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Reading(usize),
    Dividing(usize, usize),
}

impl Step {
    /// A line of the helper's standard output, if it is a progress line.
    fn parse(line: &str) -> Option<Step> {
        let mut words = line.split_whitespace();
        let mut number = || words.next()?.parse::<usize>().ok();
        match line.split_whitespace().next()? {
            "reading" => {
                number();
                Some(Step::Reading(number()?.min(100)))
            }
            "progress" => {
                number();
                Some(Step::Dividing(number()?, number()?))
            }
            _ => None,
        }
    }
}

/// The kind of file the helper is given, which it tells by the name it is
/// written under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Format {
    Step,
    Iges,
}

impl Format {
    fn file_name(self) -> &'static str {
        match self {
            Format::Step => "model.step",
            Format::Iges => "model.igs",
        }
    }
}

/// How the helper works through the solids it reads: side by side, or as
/// OpenCASCADE does on its own, one after another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Way {
    SideBySide,
    Plain,
}

/// Why there is no answer from the helper.
struct Failure {
    why: String,
    /// It crashed, rather than saying what was wrong with the file.
    crashed: bool,
}

impl From<String> for Failure {
    fn from(why: String) -> Self {
        Failure { why, crashed: false }
    }
}

/// Read `bytes` (a file in `format`) with the helper at `chord` (a fraction
/// of each part's size) and `angle` (radians), reporting its steps as it
/// goes. The helper is stopped as soon as `stop` says so: an import
/// cancelled in the import dialog does not leave OpenCASCADE reading on for
/// minutes, holding gigabytes, behind it.
pub(crate) fn read(helper: &Path, bytes: &[u8], format: Format, chord: f64, angle: f64, progress: &dyn Fn(Step), stop: &dyn Fn() -> bool) -> Result<Read, String> {
    read_in(&std::env::temp_dir(), helper, bytes, format, (chord, angle), progress, stop)
}

/// [`read`], through a folder made in `temporary`.
fn read_in(temporary: &Path, helper: &Path, bytes: &[u8], format: Format, (chord, angle): (f64, f64), progress: &dyn Fn(Step), stop: &dyn Fn() -> bool) -> Result<Read, String> {
    static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let folder = temporary.join(format!(
        "tequila-occt-{}-{}",
        std::process::id(),
        COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    // Absolute, as it is started in another folder.
    let helper = std::path::absolute(helper).unwrap_or_else(|_| helper.to_path_buf());
    let ask = |way| run(&helper, &folder, bytes, format, (chord, angle), way, progress, stop);
    let result = ask(Way::SideBySide).or_else(|failure| if failure.crashed { ask(Way::Plain) } else { Err(failure) });
    let _ = std::fs::remove_dir_all(&folder);
    result.map_err(|failure| failure.why)
}

/// Set for the helper to do everything as OpenCASCADE alone does.
const PLAIN: &str = "TEQUILA_OCCT_PLAIN";

/// The helper's answer, beside the file it reads.
const ANSWER: &str = "model.fsocc";

#[allow(clippy::too_many_arguments)]
fn run(helper: &Path, folder: &Path, bytes: &[u8], format: Format, (chord, angle): (f64, f64), way: Way, progress: &dyn Fn(Step), stop: &dyn Fn() -> bool) -> Result<Read, Failure> {
    let input = folder.join(format.file_name());
    let output = folder.join(ANSWER);
    std::fs::write(&input, bytes).map_err(|e| format!("{}: {e}", input.display()))?;
    let mut command = Command::new(helper);
    // Started in the folder, and given the two files by their plain names.
    // On Windows the helper's `main` gets its arguments in the system's
    // code page, which has no letters for most of the world: a temporary
    // folder under C:\Users\张伟 arrived as C:\Users\?? and OpenCASCADE
    // could not read the file. The folder itself goes to Windows as
    // UTF-16, which holds any name.
    command
        .current_dir(folder)
        .arg(format.file_name())
        .arg(ANSWER)
        .arg(chord.to_string())
        .arg(angle.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if way == Way::Plain {
        command.env(PLAIN, "1");
    }
    #[cfg(windows)]
    {
        // A console program started from the window would open a console.
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().map_err(|e| format!("{} would not start: {e}", helper.display()))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let (sender, steps) = std::sync::mpsc::channel::<Step>();
    let reader = std::thread::spawn(move || {
        for line in stdout.into_iter().flat_map(|out| BufReader::new(out).lines()).map_while(Result::ok) {
            if let Some(step) = Step::parse(&line) {
                let _ = sender.send(step);
            }
        }
    });
    let complaint = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(mut err) = stderr {
            let _ = std::io::Read::read_to_string(&mut err, &mut text);
        }
        text
    });
    let started = Instant::now();
    let status = loop {
        while let Ok(step) = steps.try_recv() {
            progress(step);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if stop() => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("the read was cancelled".to_string().into());
            }
            Ok(None) if started.elapsed() > LONGEST => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("OpenCASCADE was still reading after {} minutes", LONGEST.as_secs() / 60).into());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(e.to_string().into()),
        }
    };
    let _ = reader.join();
    while let Ok(step) = steps.try_recv() {
        progress(step);
    }
    let complaint = complaint.join().unwrap_or_default();
    if !status.success() {
        let why = complaint.lines().find(|l| !l.trim().is_empty()).unwrap_or("it stopped").trim().to_string();
        // It ends with 1 or 2 when it has something to say.
        let crashed = !matches!(status.code(), Some(1 | 2));
        return Err(Failure { why: format!("OpenCASCADE could not read the file: {why}"), crashed });
    }
    let bytes = std::fs::read(&output).map_err(|e| format!("OpenCASCADE's answer could not be read: {e}"))?;
    Ok(parse(&bytes)?)
}

/// The helper's answer: a header, its JSON, and the meshes' arrays.
pub(crate) fn parse(bytes: &[u8]) -> Result<Read, String> {
    let malformed = || "OpenCASCADE's answer is not one Tequila recognises".to_string();
    if bytes.len() < 16 || &bytes[..8] != b"FSOCC001" {
        return Err(malformed());
    }
    let length = u64::from_le_bytes(bytes[8..16].try_into().unwrap()) as usize;
    let header = bytes.get(16..16 + length).ok_or_else(malformed)?;
    let root = json::parse(header).map_err(|e| format!("OpenCASCADE's answer: {e}"))?;
    let mut data = &bytes[16 + length..];
    let mut take = |count: usize| -> Result<&[u8], String> {
        if data.len() < count * 4 {
            return Err(malformed());
        }
        let (taken, rest) = data.split_at(count * 4);
        data = rest;
        Ok(taken)
    };
    let floats = |raw: &[u8]| -> Vec<f32> { raw.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect() };
    let count = |v: &Value, key: &str| v.get(key).and_then(Value::as_f64).unwrap_or(0.0) as usize;

    let mut meshes = Vec::new();
    for mesh in root.get("meshes").map(Value::as_array).unwrap_or(&[]) {
        let (vertices, triangles, edges) = (count(mesh, "vertices"), count(mesh, "triangles"), count(mesh, "edge_points"));
        let positions = floats(take(vertices * 3)?);
        let normals = floats(take(vertices * 3)?);
        let indices: Vec<u32> = take(triangles * 3)?.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
        let edge_points = floats(take(edges * 3)?);
        if indices.iter().any(|&i| i as usize >= vertices) {
            return Err(malformed());
        }
        let three = |v: &[f32]| v.chunks_exact(3).map(|c| vec3(c[0], c[1], c[2])).collect::<Vec<_>>();
        meshes.push(Some(RawMesh {
            positions: three(&positions),
            normals: three(&normals),
            indices,
            edge_lines: three(&edge_points),
            ..RawMesh::default()
        }));
    }

    let mut bodies = Vec::new();
    for body in root.get("bodies").map(Value::as_array).unwrap_or(&[]) {
        let mut groups = Vec::new();
        for group in body.get("groups").map(Value::as_array).unwrap_or(&[]) {
            let index = count(group, "mesh");
            let mesh = meshes.get_mut(index).and_then(Option::take).ok_or_else(malformed)?;
            let colour = group.get("colour").map(Value::as_array).filter(|c| c.len() == 3).map(|c| {
                let channel = |i: usize| c[i].as_f64().unwrap_or(0.0) as f32;
                [channel(0), channel(1), channel(2)]
            });
            groups.push((colour, mesh));
        }
        bodies.push(Body {
            name: body.get("name").and_then(Value::as_str).unwrap_or_default().to_string(),
            faces: count(body, "faces"),
            lost: count(body, "lost"),
            groups,
            about: about(body),
        });
    }

    fn product(value: &Value) -> Product {
        let mut matrix = [0.0f32; 16];
        for (slot, v) in matrix.iter_mut().zip(value.get("matrix").map(Value::as_array).unwrap_or(&[])) {
            *slot = v.as_f64().unwrap_or(0.0) as f32;
        }
        Product {
            name: value.get("name").and_then(Value::as_str).unwrap_or_default().to_string(),
            matrix,
            bodies: value.get("bodies").map(Value::as_array).unwrap_or(&[]).iter().filter_map(Value::as_f64).map(|b| b as usize).collect(),
            children: value.get("children").map(Value::as_array).unwrap_or(&[]).iter().map(product).collect(),
            about: about(value),
        }
    }
    let products: Vec<Product> = root.get("products").map(Value::as_array).unwrap_or(&[]).iter().map(product).collect();
    fn valid(p: &Product, bodies: usize) -> bool {
        p.bodies.iter().all(|&b| b < bodies) && p.children.iter().all(|c| valid(c, bodies))
    }
    if !products.iter().all(|p| valid(p, bodies.len())) {
        return Err(malformed());
    }
    Ok(Read { unit_mm: root.get("unit_mm").and_then(Value::as_f64).unwrap_or(1.0), bodies, products })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An answer as the helper writes it: one triangle in one blue body,
    /// placed by one product.
    fn answer(index: u32, products: &str) -> Vec<u8> {
        let header = format!(
            r#"{{"unit":"mm","unit_mm":1,"bodies":[{{"name":"Pin","faces":2,"lost":1,"groups":[{{"mesh":0,"colour":[0,0,1]}}]}}],"products":{products},"meshes":[{{"vertices":3,"triangles":1,"edge_points":2}}]}}"#
        );
        let mut bytes = b"FSOCC001".to_vec();
        bytes.extend((header.len() as u64).to_le_bytes());
        bytes.extend(header.as_bytes());
        let floats = [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0];
        bytes.extend(floats.iter().flat_map(|f| f.to_le_bytes()));
        bytes.extend([0u32, 1, index].iter().flat_map(|i| i.to_le_bytes()));
        bytes.extend([0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0].iter().flat_map(|f| f.to_le_bytes()));
        bytes
    }

    const ONE: &str = r#"[{"name":"Fixture","matrix":[1,0,0,5,0,1,0,0,0,0,1,0,0,0,0,1],"bodies":[0],"children":[]}]"#;

    #[test]
    fn an_answer_reads_back_as_written() {
        let read = parse(&answer(2, ONE)).expect("a well-formed answer reads");
        assert_eq!(read.unit_mm, 1.0);
        let body = &read.bodies[0];
        assert_eq!((body.name.as_str(), body.faces, body.lost), ("Pin", 2, 1));
        let (colour, mesh) = &body.groups[0];
        assert_eq!(*colour, Some([0.0, 0.0, 1.0]));
        assert_eq!(mesh.indices, [0, 1, 2]);
        assert_eq!(mesh.positions[1], vec3(1.0, 0.0, 0.0));
        assert_eq!(mesh.normals[2], vec3(0.0, 0.0, 1.0));
        assert_eq!(mesh.edge_lines.len(), 2);
        assert_eq!((read.products[0].name.as_str(), read.products[0].matrix[3]), ("Fixture", 5.0));
    }

    /// A damaged answer is refused rather than read into a mesh that points
    /// past its vertices or a product that places a body that is not there.
    #[test]
    fn progress_lines_are_read_and_the_rest_ignored() {
        assert_eq!(Step::parse("reading 45"), Some(Step::Reading(45)));
        assert_eq!(Step::parse("reading 140"), Some(Step::Reading(100)));
        assert_eq!(Step::parse("progress 12 300"), Some(Step::Dividing(12, 300)));
        assert_eq!(Step::parse("progress 12"), None);
        assert_eq!(Step::parse("Warning: unit"), None);
        assert_eq!(Step::parse(""), None);
    }

    /// What the file says about a body and a product besides its shape
    /// reads back; an answer from a helper built before it wrote any (the
    /// one above) reads as a file that says nothing.
    #[test]
    fn attributes_and_layers_read_back_and_an_older_answer_still_reads() {
        let products = r#"[{"name":"Fixture","matrix":[1,0,0,0,0,1,0,0,0,0,1,0,0,0,0,1],"bodies":[0],"children":[],"attributes":{"Part number":"PN-7","Mass":"0.25"},"layers":["Level 5","Outer, upper"],"hidden":true}]"#;
        let read = parse(&answer(2, products)).expect("reads");
        let about = &read.products[0].about;
        assert_eq!(about.attributes, [("Mass".to_string(), "0.25".to_string()), ("Part number".to_string(), "PN-7".to_string())]);
        assert_eq!(about.layers, ["Level 5", "Outer, upper"]);
        assert!(about.hidden);

        let older = parse(&answer(2, ONE)).expect("an older helper's answer reads");
        assert_eq!(older.products[0].about, crate::step::About::default());
        assert_eq!(older.bodies[0].about, crate::step::About::default());
    }

    /// The helper reads a file from a temporary folder named in any
    /// language - a person's own, under a user name in Chinese - where it
    /// could not when the folder was in its arguments. Skipped where the
    /// helper is not installed or built (`TEQUILA_OCCT` names one).
    #[test]
    fn the_helper_reads_through_a_folder_named_in_any_language() {
        let Some(helper) = helper() else {
            eprintln!("skipped: OpenCASCADE's helper is not here");
            return;
        };
        // 测试 日本語 한국어 हिन्दी Español
        let temporary = std::env::temp_dir().join(format!(
            "tequila \u{6D4B}\u{8BD5} \u{65E5}\u{672C}\u{8A9E} \u{D55C}\u{AD6D}\u{C5B4} \u{0939}\u{093F}\u{0928}\u{094D}\u{0926}\u{0940} Espa\u{00F1}ol {}",
            std::process::id()
        ));
        let quality = crate::step::Tessellation::default();
        let bytes = include_bytes!("../tests/data/two_bodies.step");
        let read = |folder: &Path| read_in(folder, &helper, bytes, Format::Step, (quality.chord(), quality.angle()), &|_| {}, &|| false);
        let named = read(&temporary);
        let _ = std::fs::remove_dir_all(&temporary);
        let named = named.expect("OpenCASCADE reads the file");
        // The same answer as through a folder with a plain name.
        let plain = read(&std::env::temp_dir()).expect("OpenCASCADE reads the file");
        let shape = |read: &Read| read.bodies.iter().map(|b| (b.name.clone(), b.faces, b.groups.iter().map(|(_, m)| m.indices.len()).sum::<usize>())).collect::<Vec<_>>();
        assert!(!named.bodies.is_empty());
        assert_eq!(shape(&named), shape(&plain));
    }

    /// Working side by side changes nothing in the answer: not a name, a
    /// colour, a layer or a triangle. Skipped where the helper is not
    /// installed or built.
    #[test]
    fn side_by_side_gives_opencascades_own_answer() {
        let Some(helper) = helper() else {
            eprintln!("skipped: OpenCASCADE's helper is not here");
            return;
        };
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
        let folder = std::env::temp_dir().join(format!("tequila-healing-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let answer = |model: &Path, way: Way| {
            let output = folder.join(ANSWER);
            let mut command = Command::new(&helper);
            command.arg(model).arg(&output).args(["0.001", "0.5"]);
            if way == Way::Plain {
                command.env(PLAIN, "1");
            }
            let run = command.output().expect("the helper starts");
            assert!(run.status.success(), "{way:?} on {}: {}", model.display(), String::from_utf8_lossy(&run.stderr));
            std::fs::read(&output).unwrap()
        };
        // The last with two of its solids made of one shell.
        let whole = std::fs::read_to_string(data.join("healing.step")).unwrap();
        let shell = |name: &str| whole.split(&format!("MANIFOLD_SOLID_BREP('{name}',")).nth(1).and_then(|rest| rest.split(')').next()).expect("the solid is there");
        let shared = folder.join("shared.step");
        std::fs::write(&shared, whole.replace(&format!("('Socket',{})", shell("Socket")), &format!("('Socket',{})", shell("Ball")))).unwrap();
        let models = ["healing.step", "two_bodies.step", "assembly.step", "layers.step", "inches.step"].map(|name| data.join(name));
        for model in models.iter().chain([&shared]) {
            assert!(answer(model, Way::SideBySide) == answer(model, Way::Plain), "{} reads differently", model.display());
        }
        let read = parse(&answer(&models[0], Way::SideBySide)).unwrap();
        let _ = std::fs::remove_dir_all(&folder);

        // And what it says is what the file was made with
        // (tests/data/make_healing_fixture.cpp).
        let said: Vec<_> = read.bodies.iter().filter(|b| b.faces > 0).map(|b| (b.name.as_str(), b.faces, b.lost, b.groups.len(), b.about.layers.join(", "))).collect();
        let none = String::new;
        assert_eq!(said, [("Cover", 16, 0, 2, none()), ("Knob", 5, 0, 1, none()), ("Ball", 1, 0, 1, none()), ("Socket", 4, 0, 1, "Inserts".to_string())]);
        let parts: Vec<_> = read.products[0].children.iter().map(|p| (p.name.as_str(), p.about.layers.join(", "))).collect();
        assert_eq!(parts, [("Cover", "Outer".to_string()), ("Knob", "Controls".to_string()), ("Knob", "Controls".to_string()), ("Pair", none())]);
    }

    /// A helper that crashes is asked once more, to heal as OpenCASCADE does
    /// on its own; one that says what is wrong is not.
    #[cfg(unix)]
    #[test]
    fn a_helper_that_crashes_is_asked_again_the_plain_way() {
        use std::os::unix::fs::PermissionsExt;
        let folder = std::env::temp_dir().join(format!("tequila-crash-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("answer"), answer(2, ONE)).unwrap();
        let helper = folder.join("helper.sh");
        let read_with = |script: &str| {
            std::fs::write(&helper, format!("#!/bin/sh\n[ -n \"${PLAIN}\" ] && exec cp '{}' \"$2\"\n{script}\n", folder.join("answer").display())).unwrap();
            std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
            read(&helper, b"a file", Format::Step, 0.001, 0.5, &|_| {}, &|| false)
        };
        let crashed = read_with("kill -SEGV $$").map(|read| read.bodies.len());
        let refused = read_with("echo 'not a STEP file' >&2; exit 1").map(|read| read.bodies.len());
        let _ = std::fs::remove_dir_all(&folder);
        assert_eq!(crashed, Ok(1));
        assert_eq!(refused, Err("OpenCASCADE could not read the file: not a STEP file".to_string()));
    }

    #[test]
    fn a_damaged_answer_is_refused() {
        assert!(parse(&answer(3, ONE)).is_err(), "a triangle past the vertices");
        let elsewhere = ONE.replace(r#""bodies":[0]"#, r#""bodies":[1]"#);
        assert!(parse(&answer(2, &elsewhere)).is_err(), "a product placing a missing body");
        let whole = answer(2, ONE);
        assert!(parse(&whole[..whole.len() - 4]).is_err(), "a short answer");
        assert!(parse(b"FSOCC000").is_err(), "another format");
    }
}
