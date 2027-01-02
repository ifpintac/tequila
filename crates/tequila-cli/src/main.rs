//! The headless Tequila renderer.
//!
//! `TEQUILA_SPEC.md` §1.15 maps network rendering onto "a headless CLI
//! renderer plus a job dispatcher", and §1.16 wants everything scriptable.
//! The full command surface arrives at M7 with the Python API over the same
//! command bus.
//!
//! It renders a `.tequila` project, an imported model, or the demonstration
//! scene, to a PNG or a JPEG. Which matters more than it sounds: it makes
//! the whole pipeline — import, document, snapshot, BVH, transport, denoise,
//! tone map, encode — verifiable without a display. That is what CI needs, and
//! it is what makes a rendering regression reproducible from a bug report.
//!
//! And everything M7 asks of a machine with no one at it: a saved camera,
//! Studio, model set or configurator choice to render from; every valid
//! configuration in one run, each named by its choices; the glTF, web
//! configurator and spin viewer exports, with their photos and frames
//! rendered here; the Silhouette cut-out. A scripted job of colourways and
//! cameras runs unattended and leaves a working web configurator behind.
//!
//! With `--serve` it renders nothing by itself: it holds a document and
//! answers the scripting channel's protocol, which is what the Python
//! module's `tequila.open()` runs (`serve.rs`). With `--worker` it is a
//! render node, and with `--farm` it sends its renders to render nodes
//! rather than rendering them here (`farm.rs`).

use tequila_color::DisplayTransform;
use tequila_core::math::{vec3, Vec3};
use tequila_denoise::{DenoiseSettings, Denoiser};
use tequila_render_core::camera::Camera;
use tequila_render_core::framebuffer::Framebuffer;
use tequila_render_core::scheduler::ProgressiveSchedule;
use tequila_render_core::settings::LightingPreset;
use tequila_render_cpu::{render_pass, Device, EmbreeIntersector, RenderContext};
use tequila_scene::bench::BenchScene;
use tequila_scene::demo::DemoMaterial;
use tequila_scene::snapshot::{snapshot, visible_bounds, MeshCache};
use std::sync::Arc;
use std::time::Instant;

mod devices;
mod farm;
mod mcp;
mod noise_bench;
mod self_test;
mod serve;

#[derive(Clone)]
struct Options {
    /// Unset means the project's own setting, or the demo's default.
    width: Option<usize>,
    height: Option<usize>,
    samples: Option<u32>,
    output: String,
    /// A `.tequila` project or a model to import. `None` renders the demo
    /// scene.
    input: Option<String>,
    /// Measure a reference benchmark scene, or a file, rather than
    /// rendering an image: a generated scene's name or a path.
    bench: Option<String>,
    /// Where `--bench` with an engine appends its measurement, one JSON
    /// object a line.
    json: Option<String>,
    material: DemoMaterial,
    roughness: f32,
    preset: Option<LightingPreset>,
    /// A studio setup of light pins, by name.
    pins: Option<String>,
    /// A time of day to build a sky for, by name.
    sky: Option<String>,
    /// An HDR or EXR to light with, and its turn about the vertical.
    hdri: Option<String>,
    hdri_rotation: Option<f32>,
    /// Leave the floor out, whatever the project says.
    no_ground: bool,
    denoise: bool,
    exposure: Option<f32>,
    display: Option<DisplayTransform>,
    /// Keep the background transparent, whatever the project says.
    alpha: bool,
    /// Caustics on or off, whatever the lighting says.
    caustics: Option<bool>,
    caustics_method: Option<tequila_render_core::settings::CausticsMethod>,
    /// Render with Cycles (true) or Tequila's own path tracer (false);
    /// unsaid, a project renders with its own engine.
    cycles: Option<bool>,
    /// The Cycles device: CPU, OPTIX, CUDA, or an id; or devices from
    /// `--devices`' list (`devices.rs`); unsaid, the engine's, on the
    /// devices Preferences › Rendering chose for final renders here.
    device: Option<String>,
    /// List the devices here, and stop.
    list_devices: bool,
    /// Whether `-o` was given, rather than defaulted: an export-only run
    /// renders nothing else.
    output_set: bool,
    /// Cut out along the product's outline, glass solid.
    silhouette: bool,
    /// A saved camera, Studio or model set, by name or number.
    camera: Option<String>,
    studio: Option<String>,
    model_set: Option<String>,
    /// The configurator's choices, by label or number, comma-separated.
    configuration: Option<String>,
    /// Every valid configuration, each to its own file.
    all_configurations: bool,
    /// Every Studio - every view - each to its own file.
    all_studios: bool,
    /// The animation's frames, first to last, each to its own file.
    frames: Option<(u32, u32)>,
    /// A studio preset to apply first: an installed one's id, or its folder
    /// or `.studio.json`; how the product faces it, and whether it dresses
    /// the product by its rules.
    studio_preset: Option<String>,
    /// Describe an Adobe Substance file and stop.
    substance_info: Option<String>,
    front: Option<String>,
    dress: bool,
    export_glb: Option<String>,
    export_usd: Option<String>,
    export_usdz: Option<String>,
    export_web: Option<String>,
    /// Render a photo of every configuration into the web export.
    photos: bool,
    export_spin: Option<String>,
    columns: usize,
    rows: usize,
    tilt: f32,
    /// Answer the scripting protocol instead of rendering.
    serve: bool,
    /// Where `--serve` announces its port and token.
    discovery: Option<String>,
    /// End `--serve` when standard input closes: when the script that
    /// started it has gone.
    attached: bool,
    /// Be the MCP bridge for an AI app, over standard input and output.
    mcp: bool,
    /// The bridge for something reached from outside this computer.
    restricted: bool,
    /// With `--mcp`: the mark of the Tequila that started this for its
    /// own Assistant.
    assistant: Option<String>,
    /// Be a render node.
    worker: bool,
    /// Where a render node listens.
    listen: Option<String>,
    /// What a render node calls itself.
    worker_name: Option<String>,
    /// The farm's shared secret.
    token: Option<String>,
    /// Render on these nodes instead of here: host[:port], comma-separated.
    farm: Option<String>,
    /// Draw a wireframe of the model rather than render it, and how.
    wireframe: bool,
    wire_edges: Option<tequila_scene::render::WireEdges>,
    hidden_lines: Option<tequila_scene::render::HiddenLines>,
    line_width: Option<f32>,
    /// Dark lines on white, rather than the viewport's light on dark.
    paper: bool,
    /// Test this computer (`self_test.rs`), and how.
    self_test: bool,
    cpu_only: bool,
    facts_only: bool,
    resume: bool,
    machine: bool,
    viewport: Option<String>,
    crashed: Option<String>,
    /// Set up the short command `tequila`, or take it away.
    install_command: bool,
    remove_command: bool,
    /// Render the self-test's references into this folder.
    self_test_references: Option<String>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            width: None,
            height: None,
            samples: None,
            output: "tequila.png".into(),
            input: None,
            bench: None,
            json: None,
            material: DemoMaterial::Plastic,
            pins: None,
            sky: None,
            hdri: None,
            hdri_rotation: None,
            no_ground: false,
            roughness: 0.18,
            preset: None,
            denoise: true,
            exposure: None,
            display: None,
            alpha: false,
            caustics: None,
            caustics_method: None,
            cycles: None,
            device: None,
            list_devices: false,
            output_set: false,
            silhouette: false,
            camera: None,
            studio: None,
            model_set: None,
            configuration: None,
            all_configurations: false,
            all_studios: false,
            frames: None,
            studio_preset: None,
            substance_info: None,
            front: None,
            dress: false,
            export_glb: None,
            export_usd: None,
            export_usdz: None,
            export_web: None,
            photos: false,
            export_spin: None,
            columns: 36,
            rows: 1,
            tilt: 15.0,
            serve: false,
            discovery: None,
            attached: false,
            worker: false,
            mcp: false,
            restricted: false,
            assistant: None,
            listen: None,
            worker_name: None,
            token: None,
            farm: None,
            wireframe: false,
            wire_edges: None,
            hidden_lines: None,
            line_width: None,
            paper: false,
            self_test: false,
            cpu_only: false,
            facts_only: false,
            resume: false,
            machine: false,
            viewport: None,
            crashed: None,
            install_command: false,
            remove_command: false,
            self_test_references: None,
        }
    }
}

const USAGE: &str = "\
tequila - headless renderer

usage: tequila [project] [options]

  tequila shoe.tequila -o shoe.png
                        render a project as the application would: its own
                        camera, lighting, look, size and samples. The Render
                        window writes this line for the project that is open
                        (Command line, in its sidebar)

      --bench NAME      measure a reference scene instead of rendering:
                        simple_product | cad_assembly, against the targets.
                        With --engine, --device or --json, or a project
                        file for NAME: the time each engine takes to a
                        clean picture (-w -h -s set the size and samples,
                        -o keeps the first picture)
      --json FILE       with --bench: append the measurement to FILE
  -i, --input PATH      what to render, the same with or without the -i:
                        a .tequila project, a KeyShot scene (.ksp .bip,
                        rendered with its own camera, lighting and look),
                        or a model to import (.obj .stl .ply .3mf .fbx
                        .gltf .glb .step .igs .3dm .usda .ifc); omit for
                        the demo scene
  -o, --output PATH     output image, .png or .jpg (default tequila.png);
                        {configuration} in it stands for the choices
  -w, --width N         image width (default: the project's, else 960)
  -h, --height N        image height (default: the project's, else 600)
  -s, --samples N       samples per pixel (default: the project's, else 128)
  -m, --material NAME   plastic | metal | diffuse (default plastic)
  -r, --roughness F     0 to 1 (default 0.18)
  -l, --lighting NAME   performance | basic | product | interior | jewelry
      --pins NAME       studio lighting: three-point | overhead softbox |
                        two strips
      --sky NAME        light with a physical sky: midday | afternoon |
                        golden hour | overcast
  -e, --exposure F      exposure in stops (default 0)
  -t, --tonemap NAME    agx | aces | neutral | camera | srgb | raw
                        (default: the project's look, else the application's)
      --no-denoise      skip the denoiser
      --alpha           keep the background transparent
      --engine NAME     tequila or cycles: render with Blender's Cycles,
                        when it is installed; it comes with Tequila
                        (default: a project's own engine, else tequila; a
                        project saved with Tequila on the graphics card
                        renders there, on the processor where the card would
                        make its picture otherwise)
      --device NAME     Cycles: CPU, OPTIX, CUDA, or METAL on a Mac;
                        Tequila's renderer: CPU, or GPU (experimental,
                        docs/07) - or the devices
                        --devices lists, between commas: cpu, gpu:2, or a
                        card's name; Cycles renders on all of them, and
                        Tequila's renderer on the first card (default: the
                        engine's - a project's graphics-card engine uses the
                        devices Preferences › Rendering chose for final
                        renders here, else the processor)
      --devices         list the processor and graphics cards here, each
                        with the name --device takes, and stop
      --hdri PATH       light with an HDR or EXR environment
      --hdri-rotation D turn the environment by D degrees
      --no-ground       no floor: the model floats
      --caustics        trace light through glass and off mirrors onto
                        what is around them (--no-caustics to turn off)
      --caustics-method M
                        how, and caustics on: photons (from every light,
                        the default) or manifold (each lamp's path through
                        smooth glass solved for: sharp, but noisier than
                        photons and short where several paths meet)
      --silhouette      cut out along the product's outline: glass stays
                        solid, the floor and its shadow go (implies alpha)

A wireframe, drawn rather than rendered - in a second or two, at any size:
      --wireframe       draw the model's edges instead of rendering it (a
                        project saved for a wireframe draws one anyway)
      --edges E         mesh: every triangle's edge (default); model: the
                        parts' own edges and their outline, a line drawing
      --hidden-lines H  faint (default), hidden or shown
      --line-width PX   in pixels of the image (default 1.5)
      --paper           dark lines on white, not light lines on dark

From a project's own setup:
      --camera NAME     a saved camera, by name or number from 0
      --studio NAME     apply a Snapshot first, by name or number
      --model-set NAME  show a model set, by name or number
      --configuration C the configurator's choices, by label or number,
                        comma-separated in option order: 'Red,Leather'
      --all-configurations
                        render every valid configuration, each to the
                        output name with {configuration} in it
      --all-studios     render every Snapshot (every view), each to the
                        output name with {view} in it - or, without -o,
                        to the project's own output folder and name
      --frames A-B      render the project's turntable, frames A to B (or
                        one frame, A), each to the output name with
                        {frame} in it; a frame already there is skipped
      --studio-preset P apply a studio preset first: an installed one's id,
                        or its folder or .studio.json; the render then
                        takes the preset's settings
      --front F         with --studio-preset, the product's side that faces
                        the Main camera: +z (default), -z, +x or -x
      --dress           with --studio-preset, put its materials on parts
                        by their names
      --substance-info F describe an Adobe Substance file (.sbsar or .sbs)
                        as JSON - its graphs, inputs, outputs, presets - and
                        whether Adobe's sbsrender was found; renders nothing.
                        A project's Substance materials render here from the
                        maps saved with it

Exports (with no -o, only these run):
      --export-glb PATH what is shown, as a glTF binary
      --export-usd PATH what is shown, as a USD stage (.usda)
      --export-usdz PATH
                        what is shown, as a USDZ package for AR on an
                        iPhone, iPad or Vision Pro: real size, standing on
                        the ground, materials baked to preview surfaces
      --export-web DIR  the configurator as a static web folder
      --photos          with --export-web: render every configuration into
                        it as photos (DIR/images)
      --export-spin DIR a spin viewer: frames rendered all the way round
      --columns N       spin frames round (default 36)
      --rows N          spin rows of tilt (default 1)
      --tilt D          degrees between rows (default 15)

Scripting:
      --serve           render nothing; hold the -i project (or model, or an
                        empty scene) and answer the scripting protocol, as
                        the application does, for tequila.open() in Python
      --discovery FILE  where --serve writes its port and token
      --attached        end --serve when standard input closes
      --mcp             be the MCP server an AI app (the Claude app, Claude
                        Code, Cursor) starts, to work in the Tequila that is
                        open, over standard input and output
      --restricted      with --mcp: the open scene only - no importing, no
                        raw requests, no saving or rendering to chosen paths
      --assistant MARK  with --mcp: started by Tequila for its own chat
                        panel; requests carry MARK, and the application
                        asks the person before one leaves the scene

Setting up:
      --version         this Tequila's version, and stop
      --install-command make `tequila`, typed in any terminal, start this
                        copy. Windows' installer does it, and so does the
                        Render window (Command line, in its sidebar)
      --remove-command  take that away again

Testing this computer:
      --self-test       render a small built-in scene with every engine and
                        device here - Tequila's renderer, Cycles on the
                        processor and on each graphics card, both denoisers -
                        timing each and comparing it with a reference; then
                        write a short report to paste into the Tequila
                        Discord, beside the pictures, in -o DIR (default
                        .tequila/self-test in your home, or data/self-test
                        in a portable copy). Sends nothing anywhere, and
                        names no one. Exits 1 if a check fails
      --cpu-only        with --self-test: leave the graphics cards out
      --facts-only      with --self-test: describe the computer, render
                        nothing
      --resume          with --self-test and -o: carry on a test that
                        stopped, past the check it stopped in

Network rendering:
      --worker          be a render node: take renders from dispatchers
                        holding the farm's token, until stopped
      --listen ADDR     where a node listens (default 0.0.0.0:7740)
      --name NAME       what a node calls itself (default: the computer's)
      --farm NODES      render on these nodes instead of here: host[:port],
                        comma-separated; with --all-configurations, the
                        configurations are shared out among them
      --token SECRET    the farm's shared secret, at least 8 characters
                        (or TEQUILA_FARM_TOKEN); the same on every machine.
                        Projects and pictures travel unencrypted: use a
                        network you trust, or a VPN

A .tequila project renders as the application renders it: its camera,
lighting, look, resolution and samples. The flags override those.
      --help            show this message
";

fn parse_args() -> Result<Options, String> {
    let mut options = Options::default();
    let mut args = std::env::args().skip(1);

    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--help" => {
                print!("{USAGE}");
                std::process::exit(0);
            }
            "--version" => {
                println!("tequila {}", self_test::build_line());
                std::process::exit(0);
            }
            "--install-command" => options.install_command = true,
            "--remove-command" => options.remove_command = true,
            "-o" | "--output" => {
                options.output = value()?;
                writable(&options.output)?;
                options.output_set = true;
            }
            "--silhouette" => options.silhouette = true,
            "--wireframe" => options.wireframe = true,
            "--edges" => {
                let text = value()?;
                options.wire_edges = Some(
                    tequila_scene::render::WireEdges::from_key(&text).ok_or_else(|| format!("--edges is mesh or model, not {text:?}"))?,
                );
                options.wireframe = true;
            }
            "--hidden-lines" => {
                let text = value()?;
                options.hidden_lines = Some(
                    tequila_scene::render::HiddenLines::from_key(&text)
                        .ok_or_else(|| format!("--hidden-lines is faint, hidden or shown, not {text:?}"))?,
                );
                options.wireframe = true;
            }
            "--line-width" => {
                let text = value()?;
                let width: f32 = text.trim().parse().map_err(|_| format!("--line-width takes pixels: not {text:?}"))?;
                if !(width.is_finite() && width > 0.0 && width <= 64.0) {
                    return Err(format!("--line-width is from a little over 0 to 64 pixels, not {text}"));
                }
                options.line_width = Some(width);
                options.wireframe = true;
            }
            "--paper" => {
                options.paper = true;
                options.wireframe = true;
            }
            "--self-test" => options.self_test = true,
            "--devices" => options.list_devices = true,
            "--cpu-only" => options.cpu_only = true,
            "--facts-only" => options.facts_only = true,
            "--resume" => options.resume = true,
            // For the application, which runs the test as its own process:
            // progress as lines, and its viewport's check and a crash it
            // saw, to report.
            "--machine" => options.machine = true,
            "--viewport" => options.viewport = Some(value()?),
            "--crashed" => options.crashed = Some(value()?),
            "--self-test-references" => options.self_test_references = Some(value()?),
            "--camera" => options.camera = Some(value()?),
            "--studio" => options.studio = Some(value()?),
            "--model-set" => options.model_set = Some(value()?),
            "--configuration" => options.configuration = Some(value()?),
            "--all-configurations" => options.all_configurations = true,
            "--all-studios" => options.all_studios = true,
            "--frames" => options.frames = Some(frame_range(&value()?)?),
            "--studio-preset" => options.studio_preset = Some(value()?),
            "--substance-info" => options.substance_info = Some(value()?),
            "--front" => options.front = Some(value()?),
            "--dress" => options.dress = true,
            "--export-glb" => options.export_glb = Some(value()?),
            "--export-usd" => options.export_usd = Some(value()?),
            "--export-usdz" => options.export_usdz = Some(value()?),
            "--export-web" => options.export_web = Some(value()?),
            "--photos" => options.photos = true,
            "--export-spin" => options.export_spin = Some(value()?),
            "--serve" => options.serve = true,
            "--discovery" => options.discovery = Some(value()?),
            "--attached" => options.attached = true,
            "--worker" => options.worker = true,
            "--mcp" => options.mcp = true,
            "--restricted" => options.restricted = true,
            "--assistant" => options.assistant = Some(value()?),
            "--listen" => options.listen = Some(value()?),
            "--name" => options.worker_name = Some(value()?),
            "--token" => options.token = Some(value()?),
            "--farm" => options.farm = Some(value()?),
            "--columns" => options.columns = value()?.parse().map_err(|_| "columns must be a number")?,
            "--rows" => options.rows = value()?.parse().map_err(|_| "rows must be a number")?,
            "--tilt" => options.tilt = value()?.parse().map_err(|_| "tilt must be a number")?,
            "-i" | "--input" => options.input = Some(value()?),
            "--bench" => options.bench = Some(value()?),
            "--json" => options.json = Some(value()?),
            "-w" | "--width" => {
                options.width = Some(value()?.parse().map_err(|_| "width must be a number")?)
            }
            "-h" | "--height" => {
                options.height = Some(value()?.parse().map_err(|_| "height must be a number")?)
            }
            "-s" | "--samples" => {
                options.samples = Some(value()?.parse().map_err(|_| "samples must be a number")?)
            }
            "-r" | "--roughness" => {
                options.roughness = value()?.parse().map_err(|_| "roughness must be a number")?
            }
            "-e" | "--exposure" => {
                options.exposure = Some(value()?.parse().map_err(|_| "exposure must be a number")?)
            }
            "-m" | "--material" => {
                let name = value()?;
                options.material = match name.to_ascii_lowercase().as_str() {
                    "plastic" => DemoMaterial::Plastic,
                    "metal" => DemoMaterial::Metal,
                    "diffuse" => DemoMaterial::Diffuse,
                    _ => return Err(format!("unknown material {name:?}")),
                };
            }
            "--pins" => {
                let name = value()?;
                if tequila_render_core::pins::studio_preset(&name).is_none() {
                    return Err(format!("unknown studio setup {name:?}"));
                }
                options.pins = Some(name);
            }
            "--sky" => {
                let name = value()?;
                if tequila_render_core::sky::time_of_day(&name).is_none() {
                    return Err(format!("unknown time of day {name:?}"));
                }
                options.sky = Some(name);
            }
            "-l" | "--lighting" => {
                let name = value()?;
                options.preset = Some(
                    LightingPreset::ALL
                        .into_iter()
                        .find(|p| p.label().eq_ignore_ascii_case(&name))
                        .ok_or_else(|| format!("unknown lighting preset {name:?}"))?,
                );
            }
            "-t" | "--tonemap" => {
                let name = value()?;
                options.display = Some(match name.to_ascii_lowercase().as_str() {
                    "agx" => DisplayTransform::AgX,
                    "aces" => DisplayTransform::Aces,
                    "neutral" => DisplayTransform::PbrNeutral,
                    "camera" => DisplayTransform::Camera,
                    "srgb" => DisplayTransform::Srgb,
                    "raw" => DisplayTransform::Raw,
                    _ => return Err(format!("unknown tone map {name:?}")),
                });
            }
            "--no-denoise" => options.denoise = false,
            "--alpha" => options.alpha = true,
            "--caustics" => options.caustics = Some(true),
            "--no-caustics" => options.caustics = Some(false),
            "--caustics-method" => {
                let name = value()?;
                options.caustics_method = Some(
                    tequila_render_core::settings::CausticsMethod::from_key(&name.to_ascii_lowercase())
                        .ok_or_else(|| format!("unknown caustics method {name:?}: photons or manifold"))?,
                );
            }
            "--engine" => match value()?.as_str() {
                "cycles" => options.cycles = Some(true),
                "tequila" => options.cycles = Some(false),
                other => return Err(format!("unknown engine {other:?}: tequila or cycles")),
            },
            "--device" => options.device = Some(value()?),
            "--hdri" => options.hdri = Some(value()?),
            "--no-ground" => options.no_ground = true,
            "--hdri-rotation" => {
                options.hdri_rotation =
                    Some(value()?.parse().map_err(|_| "--hdri-rotation must be a number of degrees")?)
            }
            // The project on its own: `tequila shoe.tequila`.
            other if !other.starts_with('-') => match &options.input {
                None => options.input = Some(other.to_string()),
                Some(first) => return Err(format!("one project or model at a time: {first:?}, then {other:?} (a name with spaces needs quotes round it)")),
            },
            other => return Err(format!("unknown option {other:?}")),
        }
    }

    if options.width == Some(0) || options.height == Some(0) {
        return Err("width and height must be non-zero".into());
    }
    if options.samples == Some(0) {
        return Err("samples must be at least 1".into());
    }
    Ok(options)
}

fn main() {
    // A portable copy's graphics-driver caches go in its data folder, set
    // before any thread starts.
    tequila_format::library::move_driver_caches_if_portable();
    let options = match parse_args() {
        Ok(options) => options,
        Err(error) => {
            // The error alone: under the whole of the help it scrolled away.
            eprintln!("tequila: {error}\n`tequila --help` lists the options.");
            std::process::exit(2);
        }
    };

    let outcome = match options.bench.as_deref() {
        // The targets report, as before, unless an engine, a file or
        // `--json` asks for the comparison of engines.
        Some(name) => match BenchScene::from_name(name) {
            Some(scene) if options.cycles.is_none() && options.json.is_none() && options.device.is_none() => benchmark(scene),
            _ => noise_bench::run(&options, name),
        },
        None if options.self_test_references.is_some() => self_test::make_references(std::path::Path::new(options.self_test_references.as_deref().unwrap_or("."))),
        None if options.install_command || options.remove_command => short_command(options.install_command),
        None if options.self_test => test_this_computer(&options),
        None if options.list_devices => devices::list(),
        None if options.substance_info.is_some() => substance_info(options.substance_info.as_deref().unwrap_or_default()),
        None if options.mcp => mcp::run(options.discovery.as_deref(), options.restricted, options.assistant.as_deref()),
        None if options.serve => serve::run(&options),
        None if options.worker => farm::worker(&options),
        None => run(&options),
    };
    if let Err(error) = outcome {
        eprintln!("tequila: {error}");
        std::process::exit(1);
    }
}

/// The formats this program writes, told by the name: any other was a PNG
/// under the wrong name, which nothing would open.
fn writable(path: &str) -> Result<(), String> {
    let extension = std::path::Path::new(path).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if matches!(extension.as_str(), "tif" | "tiff" | "exr" | "psd" | "webp") {
        return Err(format!("{path}: without the window pictures are .png or .jpg, not .{extension}; the application's Render window writes TIFF, EXR and PSD"));
    }
    Ok(())
}

/// `--install-command` and `--remove-command`.
fn short_command(install: bool) -> Result<(), String> {
    use tequila_format::short_command;
    let place = short_command::place().ok_or("there is no home folder to put the command in")?;
    let program = std::env::current_exe().map_err(|e| e.to_string())?;
    if install {
        short_command::install(&place, &program)?;
        println!("`tequila` now starts this copy from any terminal opened from now on ({})", place.display());
    } else if short_command::remove(&place, &program)? {
        println!("removed {}", place.display());
    } else {
        println!("no `tequila` command starts this copy, so there was nothing to remove");
    }
    Ok(())
}

/// `--self-test`: the checks, with the exit code saying whether any failed.
fn test_this_computer(options: &Options) -> Result<(), String> {
    if options.resume && !options.output_set {
        return Err("--resume carries on the test in a folder: give it with -o".into());
    }
    let settings = self_test::Settings {
        folder: if options.output_set { options.output.clone().into() } else { self_test::default_folder() },
        cpu_only: options.cpu_only,
        facts_only: options.facts_only,
        resume: options.resume,
        machine: options.machine,
        viewport: options.viewport.clone(),
        crashed: options.crashed.clone(),
    };
    if !self_test::run(&settings)? {
        std::process::exit(1);
    }
    Ok(())
}

/// `--substance-info`: a Substance file described, as the scripting
/// channel's `substance info` describes it.
fn substance_info(path: &str) -> Result<(), String> {
    let path = std::path::Path::new(path);
    let file = tequila_import::substance::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let tools = tequila_import::substance::bridge::find(std::env::var_os("TEQUILA_SUBSTANCE_TOOLS").map(std::path::PathBuf::from).as_deref());
    let described = tequila_scripting::substance::info(path, &file, &tools);
    println!("{}", tequila_format::json_write::to_string(&described));
    Ok(())
}

/// What to render: a saved project, an imported model, or the demo scene.
///
/// Import goes through the same `Command::Import` the application uses, so a
/// file that renders here renders there — and a file that fails here fails
/// with the same message.
fn load_document(options: &Options) -> Result<tequila_scene::SceneDocument, String> {
    let Some(input) = &options.input else {
        return Ok(tequila_scene::demo::demo_document_sized(
            options.material,
            options.roughness,
            tequila_scene::demo::STARTER_RADIUS,
        ));
    };
    let path = std::path::Path::new(input);

    if path.extension().and_then(|e| e.to_str()) == Some("tequila") {
        let loaded = tequila_format::load(path).map_err(|e| e.to_string())?;
        for note in &loaded.notes {
            eprintln!("tequila: {note}");
        }
        return Ok(loaded.document);
    }

    // A scene from another renderer (KeyShot's .ksp and .bip) opens with
    // its own cameras, lighting and look, as a project does.
    let started = Instant::now();
    if tequila_import::is_scene_file(path) {
        let (document, report) = tequila_import::open_scene(path, tequila_import::step::Tessellation::default()).map_err(|e| e.to_string())?;
        for warning in &report.warnings {
            eprintln!("tequila: {warning}");
        }
        let materials = document.materials.len();
        let cameras = document.cameras.len();
        let studios = document.studios.len();
        let parts = document.tree.iter().filter(|n| matches!(n.kind, tequila_scene::NodeKind::Part { .. })).count();
        eprintln!(
            "opened {} nodes ({parts} parts), {} meshes ({} instanced), {} triangles, {materials} materials, {} variant sets, {cameras} cameras, {studios} snapshots, {} pins, in {:.1} s",
            report.nodes,
            report.meshes_kept,
            report.instances_detected,
            report.triangles,
            document.multi_materials.len(),
            document.environment.pins.len(),
            started.elapsed().as_secs_f64()
        );
        return Ok(document);
    }

    let mut document = tequila_scene::SceneDocument::new();
    let mut bus = tequila_scene::CommandBus::new();
    let (command, report) = tequila_import::import(
        &document,
        None,
        path,
        &tequila_import::ImportOptions::default(),
    )
    .map_err(|e| e.to_string())?;
    for warning in &report.warnings {
        eprintln!("tequila: {warning}");
    }
    eprintln!(
        "imported {} nodes, {} meshes ({} instanced), {} triangles, as {:?}{}, in {:.1} s",
        report.nodes,
        report.meshes_kept,
        report.instances_detected,
        report.triangles,
        report.source_unit,
        if report.unit_was_guessed {
            " (guessed from the bounding box)"
        } else {
            ""
        },
        started.elapsed().as_secs_f64()
    );
    bus.apply(&mut document, command)
        .map_err(|e| e.to_string())?;
    Ok(document)
}

/// Measure a reference scene against the targets of `docs/01` §15.
///
/// Reported rather than asserted. This machine is not the fixed CI hardware
/// §4.2 calls for, and a target failed on a laptop under thermal throttling is
/// not evidence of a regression. What the numbers are for is comparison over
/// time on the *same* machine — §4.2's "graph of samples/sec over the
/// project's life is the most useful single artifact for catching slow
/// regressions".
fn benchmark(scene: BenchScene) -> Result<(), String> {
    // 1920x1080, which is the resolution the targets are stated at.
    const WIDTH: usize = 1920;
    const HEIGHT: usize = 1080;
    const SAMPLES: u32 = 64;

    let start = Instant::now();
    tequila_materials::energy::prewarm();
    let prewarm = start.elapsed();
    let device = Device::shared()?;

    let start = Instant::now();
    let document = scene.build();
    let build = start.elapsed();

    let environment = Arc::new(tequila_scene::demo::studio_environment());
    let start = Instant::now();
    let (snapshot_scene, _) = snapshot(&document, environment, &mut MeshCache::new());
    let flatten = start.elapsed();
    let triangles = snapshot_scene.triangle_count();
    let instances = snapshot_scene.instances.len();

    let start = Instant::now();
    let mut intersector = EmbreeIntersector::build(&device, snapshot_scene.clone())?;
    let bvh = start.elapsed();

    // §15's refit target: what a transform change costs once the BVH exists.
    let mut moved = snapshot_scene.clone();
    for instance in &mut moved.instances {
        instance.transform = tequila_core::math::Transform::translation(vec3(0.0, 0.01, 0.0));
    }
    let start = Instant::now();
    let refitted = intersector.update_transforms(&moved);
    let refit = start.elapsed();

    let bounds = visible_bounds(&document);
    let centre = bounds.center();
    let radius = (bounds.diagonal().length() * 0.5).max(1e-4);
    let camera = Camera::look_at(
        centre + vec3(0.75, 0.45, 1.0).normalize() * radius * 2.6,
        centre,
        Vec3::Y,
    );

    let context = RenderContext {
        camera,
        config: LightingPreset::Product.config(),
        scene_seed: 0,
        reject_fireflies: true,
        region: None,
        ..Default::default()
    };

    // §15's "time to first displayed pixels after a camera move" is measured
    // in the regime a camera move puts the renderer into, not at rest. The
    // schedule drops to a reduced resolution while the user is still moving
    // and climbs back afterwards — measuring the full-resolution pass instead
    // would report a number the user never waits for.
    let mut interactive = ProgressiveSchedule::default();
    interactive.interrupt();
    let (iw, ih) = interactive.render_resolution(WIDTH, HEIGHT);
    let mut first_frame = Framebuffer::new(iw, ih);
    let start = Instant::now();
    render_pass(&intersector, &mut first_frame, &context, &interactive, 1);
    let first_pixels = start.elapsed();

    // And the same at rest, which is what the throughput below is measured at.
    let mut schedule = ProgressiveSchedule::default();
    schedule.update(60_000);
    let mut framebuffer = Framebuffer::new(WIDTH, HEIGHT);
    let start = Instant::now();
    render_pass(&intersector, &mut framebuffer, &context, &schedule, 1);
    let full_pass = start.elapsed();

    let start = Instant::now();
    render_pass(&intersector, &mut framebuffer, &context, &schedule, SAMPLES);
    let elapsed = start.elapsed();
    let samples_per_second = (WIDTH * HEIGHT) as f64 * SAMPLES as f64 / elapsed.as_secs_f64();
    // Interactive frame rate: the reduced-resolution pass repeated, which is
    // what navigating actually costs.
    let interactive_fps = 1.0 / first_pixels.as_secs_f64();

    println!("scene            {}", scene.name());
    println!("resolution       {WIDTH}x{HEIGHT}");
    println!("triangles        {triangles}");
    println!("instances        {instances}");
    println!("meshes stored    {}", document.geometry.len());
    println!();
    println!("scene build      {:>8.1} ms", build.as_secs_f64() * 1000.0);
    println!(
        "flatten          {:>8.1} ms",
        flatten.as_secs_f64() * 1000.0
    );
    // The initial build is part of scene load, whose target is 15 s. The
    // 200 ms figure in §15 is for a *rebuild after a transform change*, and a
    // transform change no longer rebuilds — it refits, on the line below.
    println!(
        "bvh build        {:>8.1} ms   (part of scene load, target <= 15 s)",
        bvh.as_secs_f64() * 1000.0
    );
    if refitted {
        println!(
            "bvh refit        {:>8.1} ms   (transform change, target <= 20 ms at 5M tris)",
            refit.as_secs_f64() * 1000.0
        );
    } else {
        println!("bvh refit             n/a   (the scene needed a full rebuild)");
    }
    println!(
        "first pixels     {:>8.1} ms   (target <= 50 ms, at {iw}x{ih} interactive)",
        first_pixels.as_secs_f64() * 1000.0
    );
    println!(
        "interactive fps  {:>8.1}      (target >= 30)",
        interactive_fps
    );
    println!(
        "one full pass    {:>8.1} ms   at {WIDTH}x{HEIGHT}",
        full_pass.as_secs_f64() * 1000.0
    );
    println!(
        "energy tables    {:>8.1} ms",
        prewarm.as_secs_f64() * 1000.0
    );
    println!();
    println!(
        "throughput       {:>8.2} Mspp/s (target >= 8 on 16 cores, simple_product)",
        samples_per_second / 1.0e6
    );
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(0);
    println!("threads          {threads:>8}");
    if threads != 16 {
        // The targets are stated for sixteen cores. Comparing against them on
        // a different machine is not a measurement, it is a coincidence.
        println!();
        println!("note: the targets in §15 are stated for 16 cores; this machine has {threads}.");
    }

    Ok(())
}

/// Everything the flags ask for, in order: the selections, the exports,
/// then the render - one, or one per configuration.
fn run(options: &Options) -> Result<(), String> {
    let mut document = prepare(options)?;
    select(&mut document, options)?;
    let exporting = options.export_glb.is_some() || options.export_usd.is_some() || options.export_usdz.is_some() || options.export_web.is_some() || options.export_spin.is_some();
    if let Some(path) = &options.export_usd {
        std::fs::write(path, tequila_format::usd::export(&document)).map_err(|e| format!("{path}: {e}"))?;
        println!("wrote {path}");
    }

    if let Some(path) = &options.export_usdz {
        let name = std::path::Path::new(path).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let exported = tequila_format::usdz::export(&document, &tequila_format::usdz::UsdzOptions { name, ..Default::default() });
        std::fs::write(path, &exported.bytes).map_err(|e| format!("{path}: {e}"))?;
        for warning in &exported.warnings {
            eprintln!("tequila: {warning}");
        }
        println!("wrote {path} ({:.1} MB)", exported.bytes.len() as f64 / 1e6);
    }

    if let Some(path) = &options.export_glb {
        let exported = tequila_format::gltf::export(&document, &tequila_format::gltf::GltfOptions { every_model_set: false, ..Default::default() });
        std::fs::write(path, &exported.glb).map_err(|e| format!("{path}: {e}"))?;
        for warning in &exported.warnings {
            eprintln!("tequila: {warning}");
        }
        println!("wrote {path} ({:.1} MB)", exported.glb.len() as f64 / 1e6);
    }

    if let Some(dir) = &options.export_web {
        let folder = std::path::Path::new(dir);
        let images = options.photos.then(|| tequila_format::web::fresh_images_folder(folder));
        if images.is_some() && document.configurator.is_empty() {
            return Err("--photos needs a configurator in the project".into());
        }
        let environment = tequila_scene::environment::EnvironmentCache::new().environment(&document.environment);
        let web = tequila_format::web::WebOptions { live: true, prerendered: images.clone().map(|i| ("jpg".to_string(), i)), ..Default::default() };
        let report = tequila_format::web::write(folder, &document, &environment, &web).map_err(|e| format!("{dir}: {e}"))?;
        for warning in &report.warnings {
            eprintln!("tequila: {warning}");
        }
        println!("wrote {}", report.index.display());
        if let Some(images) = images {
            let template = folder.join(images).join("{configuration}.jpg");
            each_configuration(options, &document, &template.to_string_lossy())?;
        }
    }

    if let Some(dir) = &options.export_spin {
        let folder = std::path::Path::new(dir);
        let project = is_project(options);
        let width = options.width.unwrap_or(if project { document.render.width } else { 960 });
        let height = options.height.unwrap_or(if project { document.render.height } else { 600 });
        // Round from the camera a plain render would use.
        let (base, target) = if project || options.camera.is_some() || options.studio.is_some() {
            let saved = document.cameras.active();
            (saved.camera, saved.target)
        } else {
            framing(options, &document, width as f32 / height as f32)
        };
        let spin = tequila_format::spin::SpinOptions {
            columns: options.columns.clamp(1, 360),
            rows: options.rows.clamp(1, 19),
            tilt: options.tilt,
            extension: if options.alpha || options.silhouette { "png".into() } else { "jpg".into() },
            ..Default::default()
        };
        let title = if document.meta.name.is_empty() { "Tequila".to_string() } else { document.meta.name.clone() };
        tequila_format::spin::write_package(folder, &title, &spin, width, height).map_err(|e| format!("{dir}: {e}"))?;
        let frames = tequila_format::spin::frames(&base, target, &spin);
        let count = frames.len();
        for (i, frame) in frames.into_iter().enumerate() {
            println!("spin frame {}/{count}", i + 1);
            let path = folder.join("frames").join(format!("{}.{}", frame.name, spin.extension));
            render_one(options, &document, &path.to_string_lossy(), Some(frame.camera))?;
        }
        tequila_format::spin::finish(folder, &title, &spin, width, height)?;
        println!("wrote {}", folder.join("index.html").display());
    }

    // An export-only run renders nothing more, unless it asked for every
    // configuration.
    let rendering = options.all_configurations || options.all_studios || options.frames.is_some() || !exporting || options.output_set;
    if !rendering {
        Ok(())
    } else if options.farm.is_some() {
        farm::dispatch(options, &document)
    } else if options.all_configurations {
        each_configuration(options, &document, &options.output)
    } else if options.all_studios {
        each_studio(options, &document, options.output_set.then_some(options.output.as_str())).map(|_| ())
    } else if let Some((first, last)) = options.frames {
        each_frame(options, &document, options.output_set.then_some(options.output.as_str()), first, last).map(|_| ())
    } else {
        render_one(options, &document, &options.output, None)
    }
}

/// Render every valid configuration of the configurator to `template`, the
/// choices standing in for `{configuration}` (added before the extension
/// when it is missing).
fn each_configuration(options: &Options, document: &tequila_scene::SceneDocument, template: &str) -> Result<(), String> {
    let configurator = &document.configurator;
    if configurator.is_empty() {
        return Err("the project has no configurator to render the configurations of".into());
    }
    let all = configurator.combinations();
    for (n, choices) in all.iter().enumerate() {
        let mut copy = document.clone();
        tequila_scene::CommandBus::new()
            .apply(&mut copy, tequila_scene::Command::Configure { choices: choices.clone() })
            .map_err(|e| e.to_string())?;
        let words = configurator.describe(choices).join(" - ");
        let output = output_for(template, &words);
        println!("configuration {}/{}: {words}", n + 1, all.len());
        render_one(options, &copy, &output, None)?;
    }
    Ok(())
}

/// Render every Studio - every view - one file each, as the application's
/// Render all views does: to `template` (`-o`), with `{view}` added when it
/// has none, or to the project's own output folder and file-name template.
/// The files written.
pub(crate) fn each_studio(options: &Options, document: &tequila_scene::SceneDocument, template: Option<&str>) -> Result<Vec<String>, String> {
    use tequila_format::output::{expand_template, first_free, output_path, ImageFormat, NameFields};
    if document.studios.is_empty() {
        return Err("the project has no Snapshots to render; apply a studio preset or save some views first".into());
    }
    let (date, time) = (tequila_core::clock::date(), tequila_core::clock::time_for_filename());
    let mut written = Vec::new();
    for (index, studio) in document.studios.iter().enumerate() {
        let mut copy = document.clone();
        tequila_scene::CommandBus::new()
            .apply(&mut copy, tequila_scene::Command::ApplyStudio { index })
            .map_err(|e| format!("Snapshot {}: {e}", studio.name))?;
        let settings = &copy.render;
        let fields = NameFields {
            project: if copy.meta.name.is_empty() { "Tequila".into() } else { copy.meta.name.clone() },
            camera: copy.cameras.active().name.clone(),
            studio: studio.filename_suffix.clone().unwrap_or_else(|| studio.name.clone()),
            product: tequila_scene::studio::product_name(&copy),
            width: options.width.unwrap_or(settings.width),
            height: options.height.unwrap_or(settings.height),
            samples: options.samples.unwrap_or(settings.max_samples),
            date: date.clone(),
            time: time.clone(),
            ..Default::default()
        };
        let path = match template {
            Some(template) => {
                let path = std::path::Path::new(template);
                let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                let stem = if stem.contains("{view}") || stem.contains("{studio}") { stem } else { format!("{stem}_{{view}}") };
                let extension = path.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_else(|| "png".into());
                path.with_file_name(format!("{}.{extension}", expand_template(&stem, &fields)))
            }
            None => {
                let directory = if settings.output_directory.is_empty() { std::path::PathBuf::from(".") } else { std::path::PathBuf::from(&settings.output_directory) };
                first_free(output_path(&directory, &settings.filename_template, &fields, ImageFormat::Png(tequila_format::psd::Depth::Eight)))
            }
        };
        let path = path.to_string_lossy().into_owned();
        println!("view {}/{}: {}", index + 1, document.studios.len(), studio.name);
        render_one(options, &copy, &path, None)?;
        written.push(path);
    }
    Ok(written)
}

/// `A-B`, or one frame `A`.
fn frame_range(text: &str) -> Result<(u32, u32), String> {
    let number = |s: &str| s.trim().parse::<u32>().map_err(|_| format!("--frames takes A-B, frame numbers: not {text:?}"));
    match text.split_once('-') {
        Some((first, last)) => {
            let (first, last) = (number(first)?, number(last)?);
            if last < first {
                return Err(format!("--frames {text}: the last frame comes before the first"));
            }
            Ok((first, last))
        }
        None => number(text).map(|frame| (frame, frame)),
    }
}

/// Render frames `first` to `last` of the project's animation, the product
/// turned and its parts as far apart as each frame says, to `template` with
/// `{frame}` in it (added when it names none), or to the project's own
/// output folder and name. Each frame is posed from the project as it was
/// opened, so it comes out the same whichever frames are rendered with it.
/// A frame whose file is already there is skipped, so a turntable stopped
/// halfway is finished by running the same command again.
pub(crate) fn each_frame(options: &Options, document: &tequila_scene::SceneDocument, template: Option<&str>, first: u32, last: u32) -> Result<Vec<String>, String> {
    use tequila_format::output::{expand_template, output_path, ImageFormat, NameFields};
    let Some(animation) = &document.animation else {
        return Err("the project has no animation to render; make a turntable or an exploded view in the Snapshots tab first".into());
    };
    let (date, time) = (tequila_core::clock::date(), tequila_core::clock::time_for_filename());
    let frames = animation.range(first, last);
    let count = frames.clone().count();
    let mut written = Vec::new();
    for frame in frames {
        let mut copy = document.clone();
        let mut bus = tequila_scene::CommandBus::new();
        for command in animation.pose(frame) {
            bus.apply(&mut copy, command).map_err(|e| format!("frame {frame}: {e}"))?;
        }
        let settings = &copy.render;
        let fields = NameFields {
            project: if copy.meta.name.is_empty() { "Tequila".into() } else { copy.meta.name.clone() },
            camera: copy.cameras.active().name.clone(),
            product: tequila_scene::studio::product_name(&copy),
            frame: Some(frame),
            width: options.width.unwrap_or(settings.width),
            height: options.height.unwrap_or(settings.height),
            samples: options.samples.unwrap_or(settings.max_samples),
            date: date.clone(),
            time: time.clone(),
            ..Default::default()
        };
        let path = match template {
            Some(template) => {
                let path = std::path::Path::new(template);
                let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                let stem = if stem.contains("{frame}") { stem } else { format!("{stem}_{{frame}}") };
                let extension = path.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_else(|| "png".into());
                path.with_file_name(format!("{}.{extension}", expand_template(&stem, &fields)))
            }
            None => {
                let directory = if settings.output_directory.is_empty() { std::path::PathBuf::from(".") } else { std::path::PathBuf::from(&settings.output_directory) };
                let template = if settings.filename_template.contains("{frame}") { settings.filename_template.clone() } else { format!("{}_{{frame}}", settings.filename_template) };
                output_path(&directory, &template, &fields, ImageFormat::Png(tequila_format::psd::Depth::Eight))
            }
        };
        if path.exists() {
            println!("frame {frame}: {} is already there", path.display());
            continue;
        }
        let path = path.to_string_lossy().into_owned();
        println!("frame {frame} ({}/{count})", written.len() + 1);
        render_one(options, &copy, &path, None)?;
        written.push(path);
    }
    Ok(written)
}

/// Apply the studio preset the flags name: an installed one's id, or its
/// folder or `.studio.json`.
fn apply_studio_preset(document: &mut tequila_scene::SceneDocument, options: &Options) -> Result<(), String> {
    use tequila_format::studio_preset as presets;
    let Some(wanted) = &options.studio_preset else { return Ok(()) };
    let path = std::path::Path::new(wanted);
    let file = if path.is_dir() {
        let found = presets::file_in(path).ok_or_else(|| format!("{wanted} holds no {} file", presets::EXTENSION))?;
        presets::read(&found, presets::PresetSource::User)?
    } else if path.is_file() {
        presets::read(path, presets::PresetSource::User)?
    } else {
        presets::find(wanted)?
    };
    let request = {
        let mut fields = tequila_format::json_write::Object::new();
        fields.set_some("front", options.front.clone());
        fields.build()
    };
    let choices = tequila_scripting::studio_presets::options(&request)?;
    let mut bus = tequila_scene::CommandBus::new();
    bus.apply(document, tequila_scene::Command::ApplyStudioPreset { preset: Box::new(file.preset.clone()), options: choices })
        .map_err(|e| e.to_string())?;
    if options.dress {
        for command in tequila_scene::preset::dressing(document, &file.preset) {
            bus.apply(document, command).map_err(|e| e.to_string())?;
        }
    }
    println!("applied the studio preset {} ({} views)", file.preset.name, file.preset.studios.len());
    Ok(())
}

/// `template` with `{configuration}` expanded the way the render queue
/// expands it, so a file named here matches the web export's photo names.
fn output_for(template: &str, configuration: &str) -> String {
    let path = std::path::Path::new(template);
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let stem = if stem.contains("{configuration}") { stem } else { format!("{stem} {{configuration}}") };
    let fields = tequila_format::output::NameFields { configuration: configuration.into(), ..Default::default() };
    let name = tequila_format::output::expand_template(&stem, &fields);
    let extension = path.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_else(|| "png".into());
    path.with_file_name(format!("{name}.{extension}")).to_string_lossy().into_owned()
}

/// A name or a number among `names`.
fn pick(what: &str, wanted: &str, names: &[String]) -> Result<usize, String> {
    if let Some(i) = names.iter().position(|n| n.eq_ignore_ascii_case(wanted.trim())) {
        return Ok(i);
    }
    match wanted.trim().parse::<usize>() {
        Ok(i) if i < names.len() => Ok(i),
        _ => Err(format!("there is no {what} {wanted:?}; the project has {}", if names.is_empty() { "none".into() } else { names.join(", ") })),
    }
}

/// The saved camera, Studio, model set and configuration the flags name.
fn select(document: &mut tequila_scene::SceneDocument, options: &Options) -> Result<(), String> {
    let mut bus = tequila_scene::CommandBus::new();
    if let Some(name) = &options.studio {
        let names: Vec<String> = document.studios.iter().map(|s| s.name.clone()).collect();
        let index = pick("Snapshot", name, &names)?;
        bus.apply(document, tequila_scene::Command::ApplyStudio { index }).map_err(|e| e.to_string())?;
    }
    if let Some(name) = &options.camera {
        let names: Vec<String> = document.cameras.iter().map(|(_, c)| c.name.clone()).collect();
        let index = pick("camera", name, &names)?;
        document.cameras.select(index);
    }
    if let Some(name) = &options.model_set {
        let names: Vec<String> = document.model_sets.sets.iter().map(|s| s.name.clone()).collect();
        document.model_sets.active = Some(pick("model set", name, &names)?);
    }
    if let Some(wanted) = &options.configuration {
        let configurator = document.configurator.clone();
        let parts: Vec<&str> = wanted.split(',').collect();
        if parts.len() != configurator.options.len() {
            return Err(format!("the configurator has {} options; give a choice for each, comma-separated", configurator.options.len()));
        }
        let mut choices = Vec::with_capacity(parts.len());
        for (option, part) in configurator.options.iter().zip(parts) {
            let labels: Vec<String> = option.choices.iter().map(|c| c.label.clone()).collect();
            choices.push(pick(&format!("choice of {}", option.name), part, &labels)?);
        }
        bus.apply(document, tequila_scene::Command::Configure { choices }).map_err(|e| format!("that configuration cannot be had: {e}"))?;
    }
    Ok(())
}

/// The document as the flags leave it: loaded, its lighting overridden.
fn prepare(options: &Options) -> Result<tequila_scene::SceneDocument, String> {
    let mut document = load_document(options)?;
    apply_studio_preset(&mut document, options)?;

    // The flags, over whatever the project said.
    if let Some(name) = &options.pins {
        document.environment.pins =
            tequila_render_core::pins::studio_preset(name).unwrap_or_default();
    }
    if let Some(name) = &options.sky {
        document.environment.sky = tequila_render_core::sky::time_of_day(name);
    }
    if let Some(path) = &options.hdri {
        document.environment.image = Some(path.clone());
        document.environment.sky = None;
    }
    if let Some(degrees) = options.hdri_rotation {
        document.environment.rotation = degrees.to_radians();
    }
    if options.no_ground {
        document.environment.ground.enabled = false;
    }
    Ok(document)
}

/// The camera a render without a saved one is taken from, and what it looks
/// at.
///
/// Framed on what was loaded — but only for a loaded file. An imported part
/// may be 3 mm or 3 km across and nowhere near the origin, so it needs
/// framing; the demo scene has a fixed camera composed for it, and framing
/// that on the bounds instead would fit the 80-unit ground plane and leave
/// the subject a speck in the middle of it.
fn framing(options: &Options, document: &tequila_scene::SceneDocument, aspect: f32) -> (Camera, Vec3) {
    let bounds = if options.input.is_some() {
        visible_bounds(document)
    } else {
        tequila_core::math::Aabb::EMPTY
    };
    let (eye, target) = if bounds.is_empty() {
        let r = tequila_scene::demo::STARTER_RADIUS;
        (vec3(3.2, 2.1, 4.4) * r, vec3(0.0, 0.95, 0.0) * r)
    } else {
        let centre = bounds.center();
        let radius = (bounds.diagonal().length() * 0.5).max(1e-4);
        (centre + vec3(0.85, 0.55, 1.15).normalize() * radius * 3.0, centre)
    };
    let mut camera = Camera::look_at(eye, target, Vec3::Y);
    camera.set_vertical_fov(0.62, aspect);
    camera.keep_focus = true;
    (camera, target)
}

/// Whether the input is a saved project, which renders as it was set up -
/// or has a studio preset applied, whose settings it then renders with.
fn is_project(options: &Options) -> bool {
    if options.studio_preset.is_some() {
        return true;
    }
    // Freeshot, as it was called before, saved them as .freeshot. A
    // KeyShot scene is set up as one is: its camera, lighting and look.
    options.input.as_deref().is_some_and(|p| {
        let lower = p.to_ascii_lowercase();
        lower.ends_with(".tequila") || lower.ends_with(".freeshot") || tequila_import::is_scene_file(std::path::Path::new(p))
    })
}

/// One render of `document` to `output`, from `camera` when given, else
/// the project's own or one framed on the scene.
fn render_one(options: &Options, document: &tequila_scene::SceneDocument, output: &str, camera_override: Option<Camera>) -> Result<(), String> {
    writable(output)?;
    let start = Instant::now();
    tequila_materials::energy::prewarm();
    let prewarm = start.elapsed();
    let device = Device::shared()?;

    // Through the cache, because that is what knows how to turn a document's
    // environment into one — a sky, a loaded HDRI or the built-in studio, with
    // the pins painted on and the CDF rebuilt.
    //
    // This was `studio_environment()` unconditionally, which meant a project
    // rendered headlessly was lit by the built-in studio however it had been
    // set up in the application. Nothing reported it; the image simply came
    // out lit the wrong way.
    let mut environments = tequila_scene::environment::EnvironmentCache::new();
    let environment = environments.environment(&document.environment);

    // A saved project renders the way the application renders it: its
    // resolution, samples, camera, lighting, look, denoising and alpha. The
    // flags override; the demo and an imported model get the application's
    // defaults, which a new document carries. This rendered every project
    // from an angle of its own, under product lighting and AgX, with a
    // transparent background — a different picture from the one saved.
    let project = is_project(options);
    let settings = document.render.clone();
    let width = options.width.unwrap_or(if project { settings.width } else { 960 });
    let height = options.height.unwrap_or(if project { settings.height } else { 600 });
    let samples = options.samples.unwrap_or(if project { settings.max_samples } else { 128 });
    let mut config = options.preset.map(|p| p.config()).unwrap_or_else(|| document.lighting.config());
    if let Some(caustics) = options.caustics {
        config.caustics = caustics;
    }
    if let Some(method) = options.caustics_method {
        config.caustics = true;
        config.caustics_method = method;
    }
    // Wavelengths or RGB as the document's render settings say; Auto, a
    // new document's, for a model.
    config.spectral = settings.spectral;
    // A project's adaptive sampling switched off, as the Render window
    // renders it: zero retires nothing.
    if project && !settings.adaptive {
        config.adaptive_sampling_threshold = 0.0;
    }
    let mut style = document.image_style.clone();
    if let Some(display) = options.display {
        style = style.through(display);
    }
    if let Some(exposure) = options.exposure {
        style.exposure = exposure;
    }
    let denoise = options.denoise && (!project || settings.denoise);
    let denoise_strength = if project { settings.denoise_strength } else { 1.0 };
    // The Silhouette cut renders the picture whole, then cuts it out.
    let silhouette = options.silhouette || (project && settings.alpha_mode == tequila_scene::render::AlphaMode::Silhouette);
    let keep_alpha = !silhouette && (options.alpha || (project && settings.alpha_mode.transparent_background()));
    let saved_camera = camera_override.or_else(|| project.then(|| document.cameras.active().camera));
    // A one-shot render, so nothing is reused and the cache is a local.
    let (mut scene, _) = snapshot(document, environment, &mut MeshCache::new());
    // And behind it the project's background - a colour, a backplate - as
    // the application shows it. Left out, every project rendered here showed
    // its environment behind the product whatever had been chosen.
    scene.background = environments.background(&document.environment);
    let triangles = scene.triangle_count();
    // A wireframe is drawn, not traced: none of what follows applies.
    if options.wireframe || (project && settings.kind == tequila_scene::render::RenderKind::Wireframe) {
        let camera = saved_camera.unwrap_or_else(|| framing(options, document, width as f32 / height as f32).0);
        let mut look = if project { settings.wireframe } else { tequila_scene::render::WireframeSettings::default() };
        if options.paper {
            look = tequila_scene::render::WireframeSettings { edges: look.edges, hidden: look.hidden, line_width: look.line_width, ..tequila_scene::render::WireframeSettings::LIGHT };
        }
        look.edges = options.wire_edges.unwrap_or(look.edges);
        look.hidden = options.hidden_lines.unwrap_or(look.hidden);
        look.line_width = options.line_width.unwrap_or(look.line_width);
        let wide = project && settings.effective_depth() != tequila_scene::render::BitDepth::Eight;
        return draw_wireframe(output, &device, &scene, &camera, width, height, &look, keep_alpha || silhouette, wide);
    }
    // `--device` against the devices here (`devices.rs`).
    let (asked, listed) = match options.device.as_deref() {
        Some(text) => {
            let (asked, listed) = devices::Asked::parse(text, devices::catalogue)?;
            (Some(asked), listed)
        }
        None => (None, None),
    };
    let lists = tequila_render_cycles::devices::has_device_lists();
    let named = match (&asked, &listed) {
        (Some(devices::Asked::Named(name)), _) => Some(name.clone()),
        (Some(devices::Asked::Chosen(choice)), Some(catalogue)) => {
            let plan = devices::plan(catalogue, choice, lists);
            for note in &plan.notes {
                println!("  {note}");
            }
            Some(plan.device)
        }
        _ => None,
    };
    let (cycles, mut cycles_device, why) = engine_choice(options.cycles, named.as_deref(), project.then_some(&settings), &tequila_render_cycles::devices);
    if let Some(why) = why {
        println!("  {why}");
    }
    // A project's Cycles on the graphics card, with no --device: on what
    // Preferences › Rendering chose for final renders on this computer, as
    // the application renders it.
    if cycles && options.device.is_none() && cycles_device != "CPU" {
        let plan = devices::plan(&devices::with_cards_renderer(false), &devices::saved_final_choice(), lists);
        for note in &plan.notes {
            println!("  {note}");
        }
        cycles_device = plan.device;
    }
    let cycles_scene = cycles.then(|| scene.clone());

    let build_start = Instant::now();
    let intersector = EmbreeIntersector::build(&device, scene)?;
    let build = build_start.elapsed();

    let aspect = width as f32 / height as f32;
    let camera = match saved_camera {
        Some(camera) => camera,
        None => framing(options, document, aspect).0,
    };
    // The camera's own exposure, as the application develops with it,
    // unless --exposure says what it is.
    let style = if options.exposure.is_some() { style } else { tequila_scene::lighting::developed_style(style, &camera) };

    let context = RenderContext {
        camera,
        config,
        scene_seed: 0,
        // The project's own, as the Render window renders with.
        reject_fireflies: if project { settings.reject_fireflies } else { true },
        clamp_indirect: if project { settings.clamp_indirect } else { None },
        clamp_direct: if project { settings.clamp_direct } else { None },
        region: None,
        ..Default::default()
    };

    // A final render, so the progressive schedule is at rest: full resolution,
    // adaptive sampling on.
    let mut schedule = ProgressiveSchedule::default();
    schedule.update(60_000);

    if let Some(scene) = cycles_scene {
        let cut = silhouette.then(|| tequila_render_cpu::Silhouette::trace(&intersector, &camera, width, height, SILHOUETTE_SAMPLES, 0));
        return render_with_cycles(&cycles_device, output, &scene, camera, width, height, samples, keep_alpha, &context.config, denoise, style, cut, project.then_some(&settings));
    }

    // `--device GPU` with Tequila's own renderer: its first transport on the
    // graphics card (docs/07 R2.5), every surface grey and diffuse until R3
    // brings the materials over.
    // `--device gpu:2` or a card's name: that card, the first of several.
    let chosen_card = match (&asked, &listed) {
        (Some(devices::Asked::Chosen(choice)), Some(catalogue)) => devices::card_for(catalogue, choice),
        _ => None,
    };
    // A project saved with Tequila's renderer on the graphics card, and no
    // --device: there, as the application renders it - on the card
    // Preferences › Rendering chose for final renders, else the best - and
    // on the processor, saying why, where there is no card it can use or
    // the card would make the picture otherwise (`docs/07` R4.2).
    let project_card = project && options.device.is_none() && options.cycles.is_none() && settings.engine == tequila_scene::render::RenderEngine::TequilaGpu;
    let saved_card = if project_card {
        match devices::saved_final_choice() {
            tequila_render_core::devices::Choice::Chosen(keys) if keys.iter().all(|k| k == tequila_render_core::devices::PROCESSOR) => {
                Err("Preferences › Rendering has final renders on the processor".to_string())
            }
            choice => Ok(devices::card_for(&devices::with_cards_renderer(true), &choice)),
        }
    } else {
        Ok(None)
    };
    let on_card = options.device.as_deref().is_some_and(|d| d.eq_ignore_ascii_case("gpu")) || chosen_card.is_some() || project_card;
    let opened = match (on_card, &saved_card) {
        (false, _) => None,
        (true, Err(why)) => {
            println!("  {why}, so the processor renders");
            None
        }
        (true, Ok(saved)) => {
            let wanted = chosen_card.as_ref().or(saved.as_ref()).map(|(name, ordinal)| (name.as_str(), *ordinal));
            match tequila_render_gpu::GpuDevice::on(tequila_render_gpu::Needs::RayQueries, wanted) {
                Ok(gpu) => Some(gpu),
                Err(why) if project_card => {
                    println!("  {why}, so the processor renders");
                    None
                }
                Err(why) => return Err(format!("--device {}: {why}", options.device.as_deref().unwrap_or("GPU"))),
            }
        }
    };
    // What of the picture the card would make otherwise: for the project's
    // own engine the processor's to make, and with the card named an error
    // where its kernels are still to be checked (`card_draws`).
    let opened = match opened {
        Some(gpu) => {
            let differences = tequila_render_gpu::differences::differences(
                tequila_render_core::intersect::Intersector::scene(&intersector),
                &context.camera,
                &context.config,
                &gpu.device.limits(),
                width,
                height,
            );
            match card_draws(&differences, project_card, tequila_render_gpu::check::tried(&gpu)) {
                Ok(()) => Some(gpu),
                Err(why) if project_card => {
                    println!("  {why}, so the processor renders");
                    None
                }
                Err(why) => return Err(format!("{why}; --device cpu has the processor draw it")),
            }
        }
        None => None,
    };
    let card = if let Some(gpu) = opened {
        println!(
            "  on the graphics card, {}: materials, glass among them, volumes that scatter, subsurface scattering, their patterns, pictures and bumps, rounded edges, glowing parts and cut-outs, the floor and the light the product sends onto it, the lamps, background colours and backplates, depth of field, shifted, orthographic and 360-degree cameras, pixel filters, a dome of a size, parts hidden from some rays and held out, shadow links, parts and lamps that cast no shadow, IES lamps, the floor's shadows from the lamps, direct lighting off, metallic flakes, thin films, dispersion, rendering by wavelength, cutaways, photon caustics; manifold caustics, fibres and Volume Maps are still to come (docs/07 R3)",
            gpu.describe()
        );
        let settings = tequila_render_gpu::transport::FrameSettings {
            camera: context.camera,
            config: context.config.clone(),
            scene_seed: context.scene_seed,
            reject_fireflies: context.reject_fireflies,
            clamp_direct: context.clamp_direct,
            clamp_indirect: context.clamp_indirect,
        };
        // The processor's half of the small picture below, if one is drawn,
        // takes every sample, as the card's does: with caustics it draws one
        // at a time, and would leave the settled pixels be.
        let mut context = context.clone();
        context.config.adaptive_sampling_threshold = 0.0;
        let kernels = tequila_render_gpu::variants::KernelCache::new(tequila_format::library::cache_directory().join("kernels"), &gpu.info);
        let renderer = tequila_render_gpu::transport::GpuRenderer::new(gpu, tequila_render_core::intersect::Intersector::scene(&intersector));
        // Caustic photons have kernels of their own.
        if let Some(photons) = renderer.photons_to_build(&settings, width, height, false) {
            photons.build(&kernels);
        }
        // On a kind of card Tequila has not been tried on, a small picture
        // first, drawn by the processor too: of a scene the two draw alike
        // (`card_draws`), since what comes of it is kept.
        let agrees = tequila_render_gpu::check::agrees(&renderer, &kernels, &settings, &|camera, small, samples| {
            let context = RenderContext { camera: *camera, region: None, ..context.clone() };
            render_pass(&intersector, small, &context, &schedule, samples);
        });
        match agrees {
            Ok(()) => Some((renderer, settings)),
            Err(why) if project_card => {
                println!("  {why}, so the processor renders");
                None
            }
            Err(why) => return Err(why),
        }
    } else {
        None
    };
    let mut framebuffer = Framebuffer::new(width, height);
    let render_start = Instant::now();
    println!(
        "rendering {}x{} at {} spp, {} triangles",
        width, height, samples, triangles
    );

    // In batches, so progress is visible on a long render rather than the
    // process appearing to hang.
    const BATCH: u32 = 8;
    let mut done = 0;
    // On the card, the pixels' sums kept there between batches and brought
    // back with the last (`docs/07` R4.6): taken there and back on every
    // batch they cost 0.12 s each at 1920 x 1080 on the laptop's RTX 4070.
    let mut kept = tequila_render_gpu::transport::KeptPixels::new();
    while done < samples {
        let batch = BATCH.min(samples - done);
        let last = done + batch >= samples;
        match &card {
            // With the processor's adaptive sampling where the lighting
            // asks for it, as the processor's pass below.
            Some((renderer, settings)) => renderer.render_pass_kept(&mut kept, &mut framebuffer, settings, batch, last, true),
            None => render_pass(&intersector, &mut framebuffer, &context, &schedule, batch),
        }
        done += batch;
        let converged = match (&card, kept.settled()) {
            (Some(_), Some(settled)) => settled,
            _ => framebuffer.converged_fraction(),
        };
        print!(
            "\r  {done}/{} spp   {:.0}% converged",
            samples,
            converged * 100.0
        );
        use std::io::Write;
        let _ = std::io::stdout().flush();
    }
    println!();
    let render_time = render_start.elapsed();
    let denoised = if denoise {
        let denoise_start = Instant::now();
        // With alpha, the foreground alone: see `Pixel::mean_foreground`.
        let buffers = framebuffer.to_denoiser_buffers_with(keep_alpha);
        let quality = DenoiseSettings {
            quality: tequila_denoise::Quality::High,
            strength: denoise_strength,
            // A project's own choice; otherwise, at a final
            // render's sample count the guides are already
            // clean, and prefiltering them is wasted effort.
            prefilter_guides: tequila_denoise::prefilter_guides(if project { settings.prefilter_guides } else { samples < 64 }, samples),
        };
        // A render made on the card denoised there too, as the
        // application's are (`docs/07` §2.6 item 11); on the processor
        // where the card has no denoiser.
        let on_card = card.as_ref().and_then(|_| tequila_denoise::GpuDenoiser::shared().ok()).and_then(|denoiser| {
            denoiser.denoise_once(width, height, &buffers.color, &buffers.albedo, &buffers.normal, quality).ok()
        });
        let result = on_card.or_else(|| Denoiser::shared().ok()?.denoise(width, height, &buffers.color, &buffers.albedo, &buffers.normal, quality).ok());
        if result.is_some() {
            println!(
                "  denoised in {:.2} s",
                denoise_start.elapsed().as_secs_f32()
            );
        }
        result
    } else {
        None
    };


    // Gathered first and developed as one image, through the same call the
    // application and the render queue use. Developing pixel by pixel here was
    // a second code path, and it had already drifted: it quantized without the
    // dither, so the same scene rendered from the command line came out with
    // banding the application did not have.
    let mut scene_linear = Vec::with_capacity(width * height);
    for y in 0..height {
        for x in 0..width {
            let color = match &denoised {
                Some(image) => {
                    let i = (y * width + x) * 3;
                    tequila_core::spectrum::Spectrum::from_rendering_rgb(vec3(
                        image.data[i],
                        image.data[i + 1],
                        image.data[i + 2],
                    ))
                }
                None if keep_alpha => framebuffer.pixel(x, y).mean_foreground(),
                None => framebuffer.pixel(x, y).mean(),
            };
            scene_linear.push(color.sanitized());
        }
    }
    // Cut out along the outline: the same camera rays cast again, keeping
    // what they hit of the product, as the render queue does.
    let mut cut_alpha = None;
    if silhouette {
        let cut = tequila_render_cpu::Silhouette::trace(&intersector, &camera, width, height, SILHOUETTE_SAMPLES, 0);
        let (color, alpha) = cut.cut(&scene_linear);
        scene_linear = straight(width, height, color, alpha.clone(), style);
        cut_alpha = Some(alpha);
    }
    // A PNG's alpha is straight: the colour is the foreground's own, the
    // coverage beside it. The foreground above is premultiplied, so it is
    // divided back out — and carried past the edge — as the application's
    // writer does, or glass that covers a fifth of its pixels comes out a
    // fifth as bright.
    // The coverage, denoised as the colour was (`smooth_alpha`).
    let coverage: Option<Vec<f32>> = keep_alpha.then(|| {
        let alpha = (0..height).flat_map(|y| (0..width).map(move |x| (x, y))).map(|(x, y)| framebuffer.pixel(x, y).alpha()).collect();
        smooth_alpha(width, height, alpha, denoise)
    });
    if let Some(alpha) = &coverage {
        scene_linear = tequila_format::output::RenderOutput {
            width,
            height,
            color: scene_linear,
            alpha: alpha.clone(),
            layers: Vec::new(),
            style,
            display: tequila_color::DisplayPipeline::Builtin(style.display),
            alpha_mode: tequila_format::output::AlphaMode::Straight,
        }
        .unmatted();
    }
    // Opaque unless alpha was asked for: the picture as it looks, background
    // and all, is what a viewer shows well. With alpha, coverage, so the
    // image composites over a backplate (`docs/01` §12).
    let alpha = cut_alpha.as_deref().or(coverage.as_deref());
    let wide = project && settings.effective_depth() != tequila_scene::render::BitDepth::Eight;
    finish_image(output, width, height, &scene_linear, alpha, &style, wide)?;

    println!(
        "wrote {} ({}x{})",
        output, width, height
    );
    println!(
        "  tables {:.0} ms · bvh {:.0} ms · render {:.2} s · {:.2} Mspp/s",
        prewarm.as_secs_f32() * 1000.0,
        build.as_secs_f32() * 1000.0,
        render_time.as_secs_f32(),
        (samples as f64 * (width * height) as f64)
            / render_time.as_secs_f64()
            / 1.0e6
    );
    Ok(())
}

/// An image's alpha, denoised when the render is: denoising the colour
/// leaves it as sampled, so a transparent floor's shadow and reflection were
/// grainy (`Denoiser::denoise_alpha`). As it was without the denoiser.
fn smooth_alpha(width: usize, height: usize, alpha: Vec<f32>, denoise: bool) -> Vec<f32> {
    if !denoise {
        return alpha;
    }
    match Denoiser::shared().and_then(|d| d.denoise_alpha(width, height, &alpha)) {
        Ok(smooth) => smooth,
        Err(_) => alpha,
    }
}

/// Whether the card draws a picture it would make otherwise than the
/// processor in each of `differences`, or why not. A project that chose the
/// card itself (`project_card`) is to have the processor's picture, so never.
/// A card named with `--device` draws it where Tequila has been `tried` on its
/// kind, the renderer saying what it leaves out. Any other card draws a small
/// picture first, which the processor draws too
/// (`tequila_render_gpu::check`), and here the two would part however right
/// the card is: it would be kept as wrong, and turned away from every later
/// scene with the same kernel, in the application as well.
fn card_draws(differences: &[tequila_render_gpu::differences::Difference], project_card: bool, tried: bool) -> Result<(), String> {
    if differences.is_empty() || (tried && !project_card) {
        return Ok(());
    }
    let said: Vec<String> = differences
        .iter()
        .map(|d| match d.material {
            Some(m) => format!("material {}: {}", m + 1, d.what),
            None => d.what.clone(),
        })
        .collect();
    Err(format!("the graphics card can't make this picture as the processor does yet ({})", said.join("; ")))
}

/// Which engine renders here, the Cycles device, and why when it is not
/// the one named: the flags when given; otherwise a project's own engine,
/// with the application's fallbacks - Tequila's renderer for passes,
/// layers and regions, or without Cycles; Cycles on the processor without
/// a graphics card it can use - and Tequila's renderer for a model.
fn engine_choice(
    flag: Option<bool>,
    device: Option<&str>,
    project: Option<&tequila_scene::render::RenderSettings>,
    devices: &dyn Fn() -> Result<Vec<(String, String, String)>, String>,
) -> (bool, String, Option<String>) {
    use tequila_scene::render::RenderEngine;
    let named = |fallback: &str| device.unwrap_or(fallback).to_string();
    if let Some(cycles) = flag {
        return (cycles, named("CPU"), None);
    }
    let Some(settings) = project.filter(|s| s.engine.is_cycles()) else {
        return (false, named("CPU"), None);
    };
    if settings.effective_write_passes() || settings.relight || !settings.layers.is_empty() || settings.region.is_some() {
        return (false, named("CPU"), Some("passes, light groups, layers and regions are rendered by Tequila's own renderer".into()));
    }
    let found = match devices() {
        Ok(found) => found,
        Err(why) => return (false, named("CPU"), Some(format!("Cycles is not available ({why}), so Tequila's own renderer renders"))),
    };
    if device.is_some() || settings.engine != RenderEngine::CyclesGpu {
        return (true, named(settings.engine.cycles_device()), None);
    }
    let wanted = settings.engine.cycles_device();
    // "GPU" is the best card there is, as a session would choose it.
    let card = if wanted == "GPU" {
        tequila_render_cycles::best_of(found.iter().map(|(k, name, _)| (k.as_str(), name.as_str())))
    } else {
        found.iter().any(|(k, _, _)| k == wanted).then_some(wanted)
    };
    match card {
        Some(card) => (true, card.to_string(), None),
        None => (true, "CPU".into(), Some("Cycles found no graphics card it can use, so it renders on the processor".into())),
    }
}

/// The light glass and metal throw on the floor of `scene`, for a renderer
/// that is told of it: `None` without caustics, or where nothing throws any.
fn thrown_on_the_floor(
    scene: &tequila_render_core::scene::SceneSnapshot,
    lighting: &tequila_render_core::settings::IntegratorConfig,
) -> Result<Option<tequila_render_core::integrator::floor_light::FloorLight>, String> {
    use tequila_render_core::integrator::floor_light::{shows_rough, Detail};
    if !lighting.photon_caustics() {
        return Ok(None);
    }
    tequila_render_cpu::floor_light(scene, lighting, shows_rough(scene), Detail::FINAL, Some(&tequila_denoise::clean_light), &|| false)
}

/// The same image through Cycles: the scene translated, rendered, and then
/// developed exactly as Tequila's own render is.
#[allow(clippy::too_many_arguments)]
fn render_with_cycles(
    device: &str,
    output: &str,
    scene: &tequila_render_core::scene::SceneSnapshot,
    camera: Camera,
    width: usize,
    height: usize,
    samples: u32,
    keep_alpha: bool,
    lighting: &tequila_render_core::settings::IntegratorConfig,
    denoise: bool,
    style: tequila_color::ImageStyle,
    cut: Option<tequila_render_cpu::Silhouette>,
    project: Option<&tequila_scene::render::RenderSettings>,
) -> Result<(), String> {
    use tequila_render_cycles::{translate, Session};
    use std::io::Write;

    let start = Instant::now();
    let thrown = thrown_on_the_floor(scene, lighting)?;
    if thrown.is_some() {
        println!("  the light glass and metal throw on the floor: {:.1} s", start.elapsed().as_secs_f64());
    }
    let mut session = Session::new(device, 0, std::env::var_os("TEQUILA_CYCLES_KERNELS").map(std::path::PathBuf::from).as_deref())?;
    let view = translate::View {
        camera,
        width,
        height,
        transparent: keep_alpha,
        ground_illumination: lighting.ground_illumination,
        light_materials: lighting.light_source_materials,
        light_groups: false,
        shadow_glass: lighting.shadow_glass(),
        manifold_caustics: lighting.manifold_caustics(),
        bounces: translate::BounceLimits::of(lighting),
    };
    let images = &mut translate::Images::default();
    let translation = translate::build_with(&mut session, scene, &view, images)?;
    for warning in &translation.warnings {
        println!("  cycles: {warning}");
    }
    if let Some(light) = &thrown {
        translate::lay_floor_light(&mut session, scene, &view, images, light)?;
    }
    let under = translation.background_under.then(|| translate::background(scene, &camera, width, height));
    // A project's adaptive sampling, time limit, clamping and prefilter, as
    // the Render window renders it; otherwise Cycles' defaults.
    let quality = match project {
        Some(settings) => translate::Quality::with_lighting(settings.adaptive, denoise, settings.max_seconds.map(f64::from), lighting)
            .with_clamping(settings.reject_fireflies, settings.clamp_indirect, tequila_denoise::prefilter_guides(settings.prefilter_guides, samples))
            .with_render_controls(settings.clamp_direct, settings.pixel_filter, settings.adaptive_threshold),
        None => translate::Quality::with_lighting(true, denoise, None, lighting),
    };
    translate::configure(&mut session, &quality)?;
    let built = start.elapsed();

    println!(
        "rendering {}x{} at {} spp with Cycles on {}",
        width,
        height,
        samples,
        // Several devices are a line each.
        device.replace('\n', " + ")
    );
    let start = Instant::now();
    let rgba = session.render(width, height, samples, |fraction, _| {
        print!("\r  {:.0}%", fraction * 100.0);
        let _ = std::io::stdout().flush();
    })?;
    println!();
    let render_time = start.elapsed();

    // Cycles' film is premultiplied; a PNG's alpha is straight.
    let mut scene_linear = Vec::with_capacity(width * height);
    let mut alpha = Vec::with_capacity(width * height);
    for (i, px) in rgba.chunks_exact(4).enumerate() {
        let a = if keep_alpha { px[3].clamp(0.0, 1.0) } else { 1.0 };
        let unmatte = if keep_alpha && a > 1e-6 { 1.0 / a } else { 1.0 };
        scene_linear.push(match &under {
            Some(background) => translate::lay_under(px, background[i]),
            None => translate::to_rendering(px[0] * unmatte, px[1] * unmatte, px[2] * unmatte).sanitized(),
        });
        alpha.push(a);
    }
    // The floor's reflection, which Cycles was left without: Tequila's,
    // through the same camera, laid over (`tequila_render_cpu::floor`).
    if translation.floor_reflection {
        let device = Device::shared().map_err(|e| e.to_string())?;
        let intersector = EmbreeIntersector::build(&device, scene.clone()).map_err(|e| e.to_string())?;
        let mut layer = Framebuffer::new(width, height);
        tequila_render_cpu::floor::render_floor_reflection(&intersector, &mut layer, camera, lighting, (samples / 2).clamp(16, 512));
        let guides = layer.to_denoiser_buffers();
        let denoised = denoise
            .then(|| Denoiser::shared().ok())
            .flatten()
            .and_then(|d| d.denoise(width, height, &guides.color, &guides.albedo, &guides.normal, DenoiseSettings::default()).ok());
        let reflected: &[f32] = denoised.as_ref().map_or(&guides.color, |image| &image.data);
        // Each pixel's share, denoised as the colour is: as sampled, a
        // blurred reflection's fade put specks on a light backdrop.
        let shares = smooth_alpha(width, height, layer.pixels().iter().map(|p| p.alpha()).collect(), denoise);
        let bright = tequila_render_cpu::floor::alpha_by_brightness(&scene);
        for (i, &share) in shares.iter().enumerate() {
            if share > 0.0 {
                let reflection = tequila_core::spectrum::Spectrum::from_rendering_rgb(vec3(
                    reflected[3 * i].max(0.0),
                    reflected[3 * i + 1].max(0.0),
                    reflected[3 * i + 2].max(0.0),
                ));
                // Premultiplied to lay over, straight again for the file.
                let before = alpha[i];
                let premultiplied = if keep_alpha { scene_linear[i] * before } else { scene_linear[i] };
                let (reflection, share) =
                    if bright { tequila_render_cpu::floor::by_brightness(reflection, share, style.exposure) } else { (reflection, share) };
                let (colour, after) = tequila_render_cpu::floor::lay_reflection(premultiplied, before, reflection, share);
                alpha[i] = after;
                scene_linear[i] = if keep_alpha && after > 1e-6 { colour * (1.0 / after) } else { colour };
            }
        }
    }
    // Cycles leaves its alpha as sampled: a transparent shadow was grainy.
    if keep_alpha {
        alpha = smooth_alpha(width, height, alpha, denoise);
    }
    let keep_alpha = keep_alpha || cut.is_some();
    if let Some(cut) = cut {
        let (color, cut_alpha) = cut.cut(&scene_linear);
        scene_linear = straight(width, height, color, cut_alpha.clone(), style);
        alpha = cut_alpha;
    }
    let wide = project.is_some_and(|s| s.effective_depth() != tequila_scene::render::BitDepth::Eight);
    finish_image(output, width, height, &scene_linear, keep_alpha.then_some(&alpha[..]), &style, wide)?;
    println!("wrote {} ({}x{})", output, width, height);
    println!(
        "  scene {:.0} ms · render {:.2} s",
        built.as_secs_f32() * 1000.0,
        render_time.as_secs_f32()
    );
    Ok(())
}

/// A wireframe of `scene` from `camera` to `output`, as the render queue
/// draws one (the application's `batch::wireframe_output`): plain sRGB, so
/// the lines and the ground are the colours they were given.
#[allow(clippy::too_many_arguments)]
fn draw_wireframe(
    output: &str,
    device: &Arc<Device>,
    scene: &tequila_render_core::scene::SceneSnapshot,
    camera: &Camera,
    width: usize,
    height: usize,
    look: &tequila_scene::render::WireframeSettings,
    transparent: bool,
    wide: bool,
) -> Result<(), String> {
    let start = Instant::now();
    let lines = tequila_scene::wireframe::lines(scene, camera, look.edges);
    println!("drawing a wireframe {width}x{height}: {} edges", lines.len());
    let (front, behind) = if lines.is_empty() {
        (vec![0.0; width * height], vec![0.0; width * height])
    } else {
        let intersector = EmbreeIntersector::build(device, tequila_scene::wireframe::visible_scene(scene))?;
        let behind = look.hidden != tequila_scene::render::HiddenLines::Hidden;
        let coverage = tequila_render_cpu::wireframe::draw(&intersector, camera, width, height, &lines, look.line_width, behind)?;
        (coverage.front, coverage.behind)
    };
    let (color, alpha) = tequila_scene::wireframe::composite(width, height, &front, &behind, look, transparent);
    let style = tequila_color::ImageStyle { display: DisplayTransform::Srgb, ..tequila_color::ImageStyle::default() };
    if transparent {
        let color = straight(width, height, color, alpha.clone(), style);
        finish_image(output, width, height, &color, Some(&alpha), &style, wide)?;
    } else {
        finish_image(output, width, height, &color, None, &style, wide)?;
    }
    println!("wrote {output} ({width}x{height}) in {:.2} s", start.elapsed().as_secs_f32());
    Ok(())
}

/// Rays a pixel for the Silhouette outline, as the render queue casts.
const SILHOUETTE_SAMPLES: u32 = 16;

/// Premultiplied colour and coverage, as straight colour for an image file.
fn straight(width: usize, height: usize, color: Vec<tequila_core::spectrum::Spectrum>, alpha: Vec<f32>, style: tequila_color::ImageStyle) -> Vec<tequila_core::spectrum::Spectrum> {
    tequila_format::output::RenderOutput {
        width,
        height,
        color,
        alpha,
        layers: Vec::new(),
        style,
        display: tequila_color::DisplayPipeline::Builtin(style.display),
        alpha_mode: tequila_format::output::AlphaMode::Straight,
    }
    .unmatted()
}

/// A PNG, or a JPEG for `.jpg`/`.jpeg` (opaque, on white where the image
/// is see-through).
/// Develop the picture and write it: straight colour, and its coverage or
/// `None` for opaque. Sixteen bits a sample when `wide` and it is a PNG, as
/// the project's 16-bit setting asks.
fn finish_image(
    path: &str,
    width: usize,
    height: usize,
    scene_linear: &[tequila_core::spectrum::Spectrum],
    alpha: Option<&[f32]>,
    style: &tequila_color::ImageStyle,
    wide: bool,
) -> Result<(), String> {
    let display = tequila_color::DisplayPipeline::Builtin(style.display);
    let lower = path.to_ascii_lowercase();
    if wide && !(lower.ends_with(".jpg") || lower.ends_with(".jpeg")) {
        let rgb = style.develop_through_wide(width, height, scene_linear, &display);
        let mut samples = Vec::with_capacity(width * height * 8);
        for (i, pixel) in rgb.chunks_exact(3).enumerate() {
            let a = alpha.map_or(65535, |alpha| (alpha[i].clamp(0.0, 1.0) * 65535.0 + 0.5) as u16);
            for value in [pixel[0], pixel[1], pixel[2], a] {
                samples.extend_from_slice(&value.to_be_bytes());
            }
        }
        make_parent(path)?;
        return write_png(path, width, height, &samples, png::BitDepth::Sixteen);
    }
    let mut pixels = style.develop_through(width, height, scene_linear, &display);
    for (i, a) in alpha.iter().flat_map(|a| a.iter()).enumerate() {
        pixels[i * 4 + 3] = (a.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    }
    write_image(path, width, height, &pixels)
}

fn make_parent(path: &str) -> Result<(), String> {
    if let Some(parent) = std::path::Path::new(path).parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    Ok(())
}

fn write_image(path: &str, width: usize, height: usize, rgba: &[u8]) -> Result<(), String> {
    make_parent(path)?;
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        let rgb: Vec<u8> = rgba
            .chunks_exact(4)
            .flat_map(|p| {
                let a = p[3] as u32;
                [0, 1, 2].map(|k| ((p[k] as u32 * a + 255 * (255 - a)) / 255) as u8)
            })
            .collect();
        return jpeg_encoder::Encoder::new_file(path, 92)
            .map_err(|e| format!("{path}: {e}"))?
            .encode(&rgb, width as u16, height as u16, jpeg_encoder::ColorType::Rgb)
            .map_err(|e| format!("{path}: {e}"));
    }
    write_png(path, width, height, rgba, png::BitDepth::Eight)
}

/// RGBA samples as a PNG: bytes at eight bits, big-endian pairs at sixteen.
fn write_png(path: &str, width: usize, height: usize, rgba: &[u8], depth: png::BitDepth) -> Result<(), String> {
    let file = std::fs::File::create(path).map_err(|e| format!("{path}: {e}"))?;
    let writer = std::io::BufWriter::new(file);
    let mut encoder = png::Encoder::new(writer, width as u32, height as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(depth);
    // The output is sRGB-encoded by the display transform, so say so; without
    // the chunk, viewers guess, and some guess wrong.
    encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
    let mut writer = encoder.write_header().map_err(|e| format!("{path}: {e}"))?;
    writer
        .write_image_data(rgba)
        .map_err(|e| format!("{path}: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod card_tests {
    use super::card_draws;
    use tequila_render_gpu::differences::Difference;

    /// A picture the card makes otherwise than the processor is never drawn
    /// on a card still to be checked, which would be judged by it, and says
    /// what is in the way; a card already tried draws it for who named it,
    /// and a project gets the processor's picture on any.
    #[test]
    fn a_card_is_not_judged_by_what_it_cannot_draw() {
        let manifold = Difference { material: None, what: "no manifold caustics".into() };
        let node = Difference { material: Some(1), what: "its Wave Texture node is not on the card yet".into() };
        for (project_card, tried) in [(false, false), (false, true), (true, false), (true, true)] {
            assert_eq!(card_draws(&[], project_card, tried), Ok(()), "the processor's picture, {project_card} {tried}");
        }
        let both = [manifold, node];
        let why = "the graphics card can't make this picture as the processor does yet (no manifold caustics; material 2: its Wave Texture node is not on the card yet)";
        assert_eq!(card_draws(&both, false, false), Err(why.into()), "named, and still to be checked");
        assert_eq!(card_draws(&both, false, true), Ok(()), "named, and already tried");
        assert_eq!(card_draws(&both, true, false), Err(why.into()), "a project's own choice");
        assert_eq!(card_draws(&both, true, true), Err(why.into()), "a project's own choice, already tried");
    }
}

#[cfg(test)]
mod engine_tests {
    use super::engine_choice;
    use tequila_scene::render::{Region, RenderEngine, RenderSettings};

    type Devices = Result<Vec<(String, String, String)>, String>;

    /// A project renders with the engine it is set to, as the Render window
    /// renders it, with the same fallbacks; the flags always win, and a
    /// model renders with Tequila's renderer as it always has.
    #[test]
    fn a_project_renders_with_its_own_engine() {
        let with = |engine| RenderSettings { engine, ..Default::default() };
        let gpu = with(RenderEngine::CyclesGpu);
        // The card a session would use: Metal on a Mac, OptiX here.
        let card = if cfg!(target_os = "macos") { "METAL" } else { "OPTIX" }.to_string();
        let with_card = || -> Devices { Ok(vec![(card.clone(), "a graphics card".into(), "0".into()), ("CPU".into(), "the processor".into(), "1".into())]) };
        let processor_only = || -> Devices { Ok(vec![("CPU".into(), "the processor".into(), "0".into())]) };
        let missing = || -> Devices { Err("tequila_cycles.dll is not installed".into()) };

        assert_eq!(engine_choice(Some(false), None, Some(&gpu), &with_card), (false, "CPU".into(), None), "the flag wins");
        assert_eq!(engine_choice(Some(true), Some("CUDA"), None, &with_card).1, "CUDA", "the device flag wins");
        assert_eq!(engine_choice(None, None, Some(&gpu), &with_card), (true, card.clone(), None));
        let (cycles, device, why) = engine_choice(None, None, Some(&gpu), &processor_only);
        assert!(cycles && device == "CPU" && why.is_some_and(|w| w.contains("no graphics card")));
        let (cycles, _, why) = engine_choice(None, None, Some(&gpu), &missing);
        assert!(!cycles && why.is_some_and(|w| w.contains("not available")));
        assert_eq!(engine_choice(None, None, Some(&with(RenderEngine::CyclesCpu)), &with_card), (true, "CPU".into(), None));
        assert_eq!(engine_choice(None, None, Some(&with(RenderEngine::Tequila)), &with_card), (false, "CPU".into(), None));
        let region = RenderSettings { region: Some(Region { x: 0, y: 0, width: 10, height: 10 }), ..gpu.clone() };
        let (cycles, _, why) = engine_choice(None, None, Some(&region), &with_card);
        assert!(!cycles && why.is_some(), "a region is Tequila's renderer's");
        assert_eq!(engine_choice(None, None, None, &with_card), (false, "CPU".into(), None), "a model");
        if !cfg!(target_os = "macos") {
            let card = |kind: &str| (kind.to_string(), "a graphics card".to_string(), "0".to_string());
            let amd = || -> Devices { Ok(vec![card("HIP"), card("CPU")]) };
            assert_eq!(engine_choice(None, None, Some(&gpu), &amd).1, "HIP", "an AMD card renders with HIP");
            let both = || -> Devices { Ok(vec![card("HIP"), card("CUDA")]) };
            assert_eq!(engine_choice(None, None, Some(&gpu), &both).1, "CUDA", "NVIDIA's before AMD's");
        }
    }
}
