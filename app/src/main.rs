//! The Tequila desktop application.
//!
//! At M1 this is the "real-time view" of `TEQUILA_SPEC.md` §1.2 plus the
//! Scene tab: a progressively path-traced viewport over a real
//! [`SceneDocument`](tequila_scene::SceneDocument), with the tree, the
//! transform gizmo, and import/save. The Material, Environment, Camera, Image
//! and Animation tabs arrive with the milestones that give them something to
//! show.
//!
//! The one property worth protecting from the very first version is §1.1: the
//! viewport **is** the renderer. There is no preview mode and no rasterized
//! approximation that later differs from the output — what is on screen is the
//! path tracer, converging.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod assistant;
mod assistant_agents;
mod assistant_chat;
mod assistant_connections;
mod assistant_ideas;
mod assistant_later;
mod assistant_panel;
mod assistant_words;
mod attachments;
mod attachments_ui;
mod axis_legend;
#[cfg(target_os = "macos")]
mod bold_font;
mod box_select;
mod channel;
use tequila_core::clock;
mod color_picker;
mod command_line;
mod connect_apps;
mod crash;
mod console;
mod cutaway_panel;
mod drop_point;
mod cycles_view;
mod composition;
mod scripting_tab;
mod batch;
mod camera_tab;
mod card;
mod environment_tab;
mod focus_pick;
mod gizmo_ui;
mod label_gizmo;
mod mapping_gizmo;
mod material_gizmo;
mod graph_editor;
mod view_mode;
mod grid;
mod image_tab;
mod image_size;
mod library_actions;
mod plugins;
mod plugin_panels;
mod plugin_draw;
mod previews;
mod plugins_ui;
mod library_dialogs;
mod library_tab;
mod mac;
mod light_outlines;
mod lighting_tab;
mod material_tab;
mod measure_tool;
mod navigation;
mod improve_model;
mod tessellation_ui;
mod import_dialog;
mod import_settings;
mod lighting_offer;
mod model_units;
mod metadata_panel;
mod network_panel;
mod dashes;
mod decal_tab;
mod numeric;
mod orbit;
mod pin_gizmo;
mod paste;
mod pin_panel;
mod preferences;
mod sky_panel;
mod orchestrator;
mod orient;
mod pattern_panel;
mod part_material;
mod profile;
mod project;
mod readout;
mod recent;
mod render_devices;
mod render_frame;
mod render_view;
mod render_window;
mod scene_tab;
mod screen;
mod sections;
mod self_test;
mod shape_panel;
mod shortcuts;
mod sketch;
mod spacemouse;
mod procedural_gpu;
mod solid_gpu;
mod start_screen;
mod thrown_light;
mod uv_editor;
mod studio_tab;
mod studio_shelf;
mod screenshot;
mod studio_presets;
mod configurator_panel;
mod templates_panel;
mod substance;
mod texture_pack;
#[cfg(windows)]
mod fast_card;
mod field;
mod fallback_fonts;
mod icons;
mod theme;
mod thumbnail;
mod toast;
mod ui_capture;
mod update;
mod wear_ui;
mod windows;
mod material_lab;
mod view_timing;

use eframe::egui;
use tequila_color::ImageStyle;
use tequila_core::math::Vec3;
use tequila_scene::gizmo::{GizmoMode, PivotMode};
use tequila_scene::selection::SelectionMode;
use tequila_scene::Command;
use orbit::{OrbitCamera, StandardView};
use orchestrator::{DisplayImage, Orchestrator, RenderRequest};

/// A file named on the command line: a project to open, a model to import,
/// a material for the library.
///
/// `tequila-app path/to/model.gltf` or `tequila-app scene.tequila`. Small,
/// but it is what lets a file manager, a shell, or another tool hand this
/// application something to look at — and what makes "try this model" a command
/// rather than a set of directions through a dialog. As given, not as text:
/// a name that is not valid Unicode is still a file.
fn file_from_arguments() -> Option<std::path::PathBuf> {
    let path = std::path::PathBuf::from(std::env::args_os().nth(1)?);
    path.is_file().then_some(path)
}
/// This process's own input and output, not handed down to a Tequila it
/// starts. Windows gives a new process every inheritable handle its parent
/// has, whatever its own are set to, so a Tequila started by `--send` would
/// hold the pipes whoever ran `--send` reads, and they would wait on them
/// until its window closed.
#[cfg(windows)]
fn keep_standard_handles() {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(which: u32) -> *mut std::ffi::c_void;
        fn SetHandleInformation(handle: *mut std::ffi::c_void, mask: u32, flags: u32) -> i32;
    }
    const HANDLE_FLAG_INHERIT: u32 = 1;
    // STD_INPUT_HANDLE, STD_OUTPUT_HANDLE and STD_ERROR_HANDLE: -10, -11, -12.
    for which in [-10i32, -11, -12] {
        // SAFETY: GetStdHandle takes a constant and returns a handle, null or
        // INVALID_HANDLE_VALUE; SetHandleInformation is given only the first
        // and changes one flag on it. Neither keeps anything.
        unsafe {
            let handle = GetStdHandle(which as u32);
            if !handle.is_null() && handle as isize != -1 {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}
use library_tab::LibraryTab;
use material_tab::MaterialTab;
use project::Project;
use scene_tab::SceneTab;
use std::sync::Arc;

fn main() -> eframe::Result<()> {
    // A portable copy's graphics-driver caches go in its data folder, set
    // before any thread starts.
    tequila_format::library::move_driver_caches_if_portable();
    // `--write-icon <file.png>`: the icon at 1024 pixels on a Mac
    // application's grid, which scripts/package-macos.sh makes the bundle's
    // .icns from - drawn by the same code as the window's icon.
    let arguments: Vec<_> = std::env::args_os().collect();
    if arguments.get(1).is_some_and(|a| a == "--write-icon") {
        let Some(path) = arguments.get(2).map(std::path::PathBuf::from) else {
            eprintln!("usage: tequila-app --write-icon <file.png>");
            std::process::exit(2);
        };
        let icon = icons::app_icon_sized(1024, true);
        let written = std::fs::File::create(&path).map_err(|e| e.to_string()).and_then(|file| {
            let mut encoder = png::Encoder::new(file, icon.width, icon.height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
            writer.write_image_data(&icon.rgba).map_err(|e| e.to_string())
        });
        if let Err(error) = written {
            eprintln!("{}: {error}", path.display());
            std::process::exit(1);
        }
        return Ok(());
    }
    // `--send <file>`: what a modelling application's "Send to Tequila"
    // runs. The Tequila that is open updates the model sent from that file
    // before, keeping its materials, or imports it; with none open, this
    // one starts with the file.
    if arguments.get(1).is_some_and(|a| a == "--send") {
        let Some(path) = arguments.get(2).map(std::path::PathBuf::from) else {
            eprintln!("usage: tequila-app --send <model file>");
            std::process::exit(2);
        };
        if !path.is_file() {
            eprintln!("{} is not a file", path.display());
            std::process::exit(2);
        }
        use tequila_scripting::client::{SendError, Sent};
        match tequila_scripting::client::send(&tequila_scripting::server::discovery_path(), &path) {
            Ok(Sent::Updated { .. }) => println!("updated {}", path.display()),
            Ok(Sent::Imported(_)) => println!("imported {}", path.display()),
            // None open: one is started with the file, on its own, so the
            // button that ran this is not left waiting on a window that
            // stays open, nor holding its output.
            Err(SendError::NotRunning(_)) => {
                let started = std::env::current_exe().and_then(|exe| {
                    let mut command = std::process::Command::new(exe);
                    command
                        .arg(&path)
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null());
                    #[cfg(windows)]
                    {
                        use std::os::windows::process::CommandExt;
                        // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
                        command.creation_flags(0x0000_0008 | 0x0000_0200);
                        keep_standard_handles();
                    }
                    command.spawn()
                });
                match started {
                    Ok(_) => println!("started Tequila with {}", path.display()),
                    Err(error) => {
                        eprintln!("could not start Tequila: {error}");
                        std::process::exit(1);
                    }
                }
            }
            Err(SendError::Failed(error)) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return Ok(());
    }
    // Reports of a session that ended badly, to show once the window is up;
    // and this session's, should it.
    let crashed = crash::install(&build_line());
    // The application was called Freeshot before: on a computer that had
    // it, its things come across the first time.
    let adopted = tequila_format::library::adopt_older_name();
    // Read while the window opens, which waits for its graphics card to
    // wake: 1.8 s on a laptop that lets it sleep, and the library is 0.4.
    // Not before the line above, which may bring the person's own across.
    let library = std::thread::spawn(read_library);
    // Maximized, as a workspace opens: the picture is the point. Not for a
    // capture or a test that asked for a width.
    let maximized = std::env::var_os("TEQUILA_UI_WIDTH").is_none() && std::env::var_os("TEQUILA_UI_CAPTURE").is_none();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([
                std::env::var("TEQUILA_UI_WIDTH")
                    .ok()
                    .and_then(|width| width.parse::<f32>().ok())
                    .filter(|width| width.is_finite())
                    .unwrap_or(1440.0)
                    .clamp(640.0, 3840.0),
                900.0,
            ])
            .with_min_inner_size([640.0, 480.0])
            // Models, projects and texture packs can be dropped on the window.
            .with_drag_and_drop(true)
            .with_title("Tequila")
            .with_icon(icons::app_icon()),
        // The GPU Solid view draws depth-tested geometry into the viewport,
        // and smooth edges are most of what makes a solid view look finished.
        depth_buffer: 24,
        multisampling: 4,
        ..Default::default()
    };
    mac::listen_for_opened_files();
    let result = eframe::run_native(
        "Tequila",
        options,
        Box::new(move |cc| {
            theme::apply(&cc.egui_ctx);
            mac::quit_asks_first(cc);
            mac::wake_on_open(&cc.egui_ctx);
            mac::add_menus(&cc.egui_ctx);
            {
                let library = library.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic));
                let mut app = TequilaApp::new(library);
                // Maximized once the window is fitted to its screen, not here
                // (`fit_to_screen`).
                app.maximize_on_fit = maximized;
                if !adopted.is_empty() {
                    app.toasts.info("Brought your materials, plugins and settings across from Freeshot".to_string());
                }
                app.solid = solid_gpu::SolidView::new(cc.gl.is_some());
                // A picture is put up as soon as it is ready, not at the
                // window's next look for one, up to 16 ms later.
                let waking = cc.egui_ctx.clone();
                app.orchestrator.set_waker(move || waking.request_repaint());
                screen::watch(&cc.egui_ctx);
                if let Some(gl) = &cc.gl {
                    use eframe::glow::HasContext;
                    // SAFETY: plain queries on the window's own context.
                    let (renderer, version) = unsafe {
                        (gl.get_parameter_string(eframe::glow::RENDERER), gl.get_parameter_string(eframe::glow::VERSION))
                    };
                    crash::set_graphics(format!("{renderer} · OpenGL {version}"));
                    app.graphics_card = readout::card_name(&renderer);
                }
                app.crash_window.show_after_crash(crashed);
                // Picked up by the first frame's submit.
                app.submit();
                Ok(Box::new(app))
            }
        }),
    );
    if orchestrator::stuck_on_exit() {
        // The render thread is still waiting on Cycles, which is still at
        // work on other threads: ending the usual way runs the libraries'
        // destructors underneath them. Ended now instead; the work is saved
        // and the crash journal closed by then (`on_exit`).
        extern "C" {
            fn _exit(code: i32) -> !;
        }
        // SAFETY: ends the process; nothing after it runs.
        unsafe { _exit(i32::from(result.is_err())) }
    }
    result
}

struct TequilaApp {
    orchestrator: Orchestrator,
    camera: OrbitCamera,
    texture: Option<egui::TextureHandle>,
    image: DisplayImage,
    seen_generation: u64,

    project: Project,
    scene_tab: SceneTab,
    material_tab: MaterialTab,
    /// Substance materials' maps, kept rendered (`substance.rs`).
    substance: substance::Renders,
    library: LibraryTab,
    /// Plugins: what is installed and on, and the code that is running.
    plugins: plugins::Plugins,
    plugins_window: plugins_ui::PluginsWindow,
    /// The selection the plugins were last told about.
    plugin_selection: Vec<u64>,
    /// File → Open recent, newest first, and where it is kept (none in a
    /// test, which must not touch the person's list).
    recent: Vec<std::path::PathBuf>,
    recent_file: Option<std::path::PathBuf>,
    /// The start screen, up at launch and under Help.
    start_screen: start_screen::StartScreen,
    /// Due at launch, and held back while crashed work is offered: shown
    /// when that is let go rather than recovered.
    start_screen_after_recovery: bool,
    /// Help > Check for updates, and the quiet look at launch.
    updates: update::Updates,
    /// The selection and the snapshot's rebuild count the outline was last
    /// worked out for.
    outline_key: Option<(Vec<tequila_scene::tree::NodeId>, u64)>,
    /// Whether the scripting channel has been given a way to wake the UI.
    channel_wakes: bool,
    /// A material picked up from the library and not yet dropped (§04 §3.1).
    dragging: Option<Box<tequila_format::library::LibraryEntry>>,
    show_library: bool,
    /// §2.2's axis legend, bottom-left.
    show_axis_legend: bool,
    /// `Space`: the Project window (§6.2).
    show_project: bool,
    /// `Tab`: everything hidden but the viewport (§6.2).
    full_viewport: bool,
    /// Presentation mode (`TEQUILA_SPEC.md` §1.13), and what it put aside
    /// to come back to.
    presenting: Option<Presentation>,
    /// Draw the parts' own edges in Solid and Material Preview.
    show_model_edges: bool,
    /// The viewport at the render's own shape, so nothing in view is cut
    /// from the render and nothing out of view appears in it.
    show_render_frame: bool,
    /// Full screen asked for, for the next frame to send.
    fullscreen_request: Option<bool>,
    /// Every configuration, waiting on a yes before it is queued.
    batch_plan: Option<BatchPlan>,
    /// The web export's choices, while its window is open.
    web_plan: Option<WebPlan>,
    /// A web export being written on another thread.
    web_export: Option<std::thread::JoinHandle<Result<tequila_format::web::WebReport, String>>>,
    /// The spin viewer's choices, while its window is open.
    spin_plan: Option<SpinPlan>,
    /// Spin viewers whose frames are rendering, finished when they are in.
    spin_pending: Vec<SpinPending>,
    toasts: toast::Toasts,
    /// The node a right-click landed on, or `None` for empty space.
    context_target: Option<tequila_scene::tree::NodeId>,
    /// What Copy material kept (`part_material`).
    material_clipboard: part_material::Clipboard,
    /// The parts a material being dragged would land on, outlined live.
    ///
    /// §3.1 step 2 asks for the part under the cursor to be highlighted during
    /// a drag. It reuses the selection outline rather than inventing a second
    /// highlight, so what a person sees before dropping is exactly the shape
    /// they will see selected after.
    drag_highlight: Vec<u32>,
    /// Which page of the Project window is showing.
    project_tab: ProjectTab,
    /// A unit change waiting for the user to say which conversion they mean.
    pending_unit: Option<tequila_core::units::LengthUnit>,
    /// Files being read on other threads, each applied when it arrives. A
    /// STEP assembly takes seconds to mesh, and the window stayed frozen
    /// for all of them while it was read here.
    imports: Vec<PendingImport>,
    /// The import dialog, and the model files waiting their turn at it.
    import_dialogs: import_dialog::Dialogs,
    /// Imports a script or an AI app asked for over the scripting channel,
    /// read on other threads as `imports` are (`channel::begin_import`).
    script_imports: Vec<channel::PendingImport>,
    /// The view as the last scripted request left it, and how many times
    /// one has since found it somewhere else: the person's own turns, pans
    /// and zooms, for an assistant to be told of (`channel::note_view`).
    view_left: Option<channel::View>,
    view_moves_by_hand: u64,
    /// What the last model update found, shown until dismissed.
    update_report: Option<tequila_scene::reimport::ReimportReport>,
    /// The Model units window, when it is open.
    model_units: Option<model_units::ModelUnits>,
    /// A Blender file's own lighting, offered once its model is in.
    lighting_offer: Option<lighting_offer::LightingOffer>,
    /// The Improve model window, when it is open.
    improve_model: Option<improve_model::ImproveModel>,
    /// Path traced, or the fast preview. A view setting, not a document one:
    /// it changes nothing that gets saved and nothing that gets rendered when
    /// someone presses Render.
    shading: orchestrator::Shading,
    /// Which of the four shadings the viewport shows; `shading` follows it.
    view_mode: view_mode::ViewMode,
    /// A light, dark or theme change from the scripting channel, for the
    /// next frame to apply.
    pending_look: Option<theme::Appearance>,
    /// The pending look is the person's own choice, from Preferences, and
    /// is kept; a script's is for the session.
    keep_pending_look: bool,
    /// Tequila's own settings (`preferences`), the file they are kept in,
    /// and their window.
    prefs: preferences::Prefs,
    /// Which keys give which commands (Preferences › Keyboard).
    shortcuts: shortcuts::Shortcuts,
    prefs_file: Option<std::path::PathBuf>,
    preferences: preferences::Window,
    /// The appearance picker opened or closed from the scripting channel.
    open_look: Option<bool>,
    /// The fast view D goes back to from Rendered.
    last_preview_mode: view_mode::ViewMode,
    /// The scripting channel, when one could be opened.
    ///
    /// `docs/04` §8 wants everything clickable to be scriptable; this is the
    /// socket that makes it reachable from outside the process. `None` when
    /// the port could not be bound, which costs scriptability for the session
    /// and nothing else — a renderer that refused to start over it would be
    /// the worse tool.
    channel: Option<tequila_scripting::server::Channel>,
    /// The file that names this window's channel, kept beside it: the
    /// channel itself is out of reach while one of its requests is served,
    /// and a request may be the one that starts the Assistant's agent.
    channel_record: Option<std::path::PathBuf>,
    /// A screenshot the channel asked for, waiting for egui to hand the
    /// framebuffer over on a later frame.
    pending_screenshot: Option<std::path::PathBuf>,
    /// P's Screenshot (`screenshot`): where they go, as the person chose.
    screenshots: screenshot::Preferences,
    /// The composition guides over the picture (`composition`), and the
    /// file they are kept in: none in tests, which keep nothing.
    guides: composition::Guides,
    guides_file: Option<std::path::PathBuf>,
    /// The order of each inspector page's sections, as the person put them,
    /// and where they are kept (none in a test).
    sections: sections::Store,
    sections_file: Option<std::path::PathBuf>,
    /// The toolbar's menu of guides opened or closed by a script, for the
    /// next frame to do.
    open_guides_menu: Option<bool>,
    /// One asked for of the graphics card's Solid, whose picture is read
    /// back as a frame draws it; and whether that frame has been drawn.
    screenshot_waiting: bool,
    screenshot_drawn: bool,
    /// The last one saved, for a script to find.
    last_screenshot: Option<std::path::PathBuf>,
    /// A window size a script asked for, sent with the next frame.
    pending_window_size: Option<egui::Vec2>,
    /// Where a script asked the Inspector's page to be scrolled to, in
    /// points from its top; taken by the page as it is next drawn.
    pending_inspector_scroll: Option<f32>,
    /// How far down the Inspector's page is, how tall the page is, how
    /// much of it shows, where in the window that starts and how far the
    /// page runs past its panel's width, as last drawn: what a script
    /// stitching pictures of a long page needs to know, and what a test
    /// that no page is too wide reads.
    inspector_scrolled: [f32; 5],
    console: console::Console,
    graph_editor: graph_editor::GraphEditor,
    /// The Solid viewport on the GPU, when OpenGL allows.
    solid: solid_gpu::SolidView,
    /// What `solid` was last told about, so a GPU failure resubmits once.
    gpu_solid_submitted: bool,
    /// The UV editor's checker as last handed to the processor's Solid.
    cpu_checker_submitted: Option<u64>,
    /// What of the render settings the last request read (`viewport_reads`).
    settings_submitted: Option<ViewportReads>,
    /// Instance ids to ring, shared by both Solid paths.
    outlined: Vec<u32>,
    /// Which of the faces the UV editor lights the camera sees, and what
    /// for: the part, the faces and the view.
    uv_link_seen: Option<(u64, uv_editor::link::Sight)>,
    assistant: assistant::Assistant,
    /// Set by a scripted `quit` that has already settled unsaved work, so the
    /// close goes through without asking a question nobody is there to answer.
    quit_requested: bool,
    /// Whether the person agreed to this close (or there was nothing to ask
    /// about). An application ended without it - a Mac's Quit from the Dock,
    /// logging out - keeps the crash journal, so the work comes back.
    close_approved: bool,
    /// Whether the window has been fitted to its screen yet.
    fitted: bool,
    /// Whether the window is maximized once fitted (`fit_to_screen`): as a
    /// workspace opens, unless a capture or a test asked for a width.
    maximize_on_fit: bool,
    /// Frames the window has waited for its screen's size to be known.
    fit_waits: u32,
    /// The selection before the viewport's last click, for a double-click
    /// to step up from (`select_enclosing`).
    selected_before_click: Vec<tequila_scene::tree::NodeId>,
    /// A box being drawn over the viewport with Shift and the left button
    /// (`box_select`), from the press to the release.
    box_drawing: Option<box_select::Drawing>,
    /// Where the viewport is on screen, for a screenshot of just the picture.
    viewport_rect: egui::Rect,
    /// Whether the pending screenshot is of the viewport rather than the window.
    screenshot_viewport: bool,
    /// The window of its own the pending screenshot is of, if not the main one.
    screenshot_window: Option<windows::Kind>,
    /// Whether the windows open as windows of their own, which a platform
    /// may not allow; read from egui each frame.
    native_windows: bool,
    /// The mode the main window's title bar was last set to.
    title_bar_dark: Option<bool>,
    /// Every request the channel has served, for the person watching.
    activity: scripting_tab::Activity,
    /// Whether egui has already been asked for the frame above. Without this
    /// the request would be repeated every frame until the event arrived,
    /// which is a queue of captures for one caller who wanted a picture.
    screenshot_requested: bool,
    /// A screenshot that waits for the picture to finish: when it was asked
    /// for, and how many seconds it is given.
    screenshot_settle: Option<(std::time::Instant, f32)>,
    gizmo: gizmo_ui::GizmoUi,
    label_gizmo: label_gizmo::LabelGizmo,
    mapping_gizmo: mapping_gizmo::MappingGizmo,
    material_gizmo: material_gizmo::MaterialGizmo,
    pin_gizmo: pin_gizmo::PinGizmo,
    measure: measure_tool::MeasureTool,
    /// The Camera tab's Pick focus, armed: a click on the model focuses there.
    focus_pick: focus_pick::FocusPick,
    /// What the person is drawing on the view for the Assistant.
    pub(crate) sketch: sketch::Sketch,
    studio_tab: studio_tab::StudioTab,
    templates_panel: templates_panel::TemplatesPanel,
    /// A 3D mouse, and its preferences (`spacemouse`).
    spacemouse: spacemouse::SpaceMouse,
    /// The Studio a 3D mouse's button stepped to last.
    spacemouse_studio: Option<usize>,

    environment_tab: environment_tab::EnvironmentTab,
    camera_tab: camera_tab::CameraTab,
    image_tab: image_tab::ImageTab,
    lighting_tab: lighting_tab::LightingTab,
    /// The style last handed to the render thread, so a change is noticed once
    /// rather than every frame. The *document* owns the style; this is only
    /// what the display pipeline has already been told.
    published_style: ImageStyle,

    viewport_size: (usize, usize),
    /// Render pixels per point of `viewport_size` (`render_scale`).
    render_scale: f32,
    /// The scene generation the render thread was last told about, so an edit
    /// restarts the render exactly once.
    submitted_generation: u64,
    interacting: bool,
    show_help: bool,
    show_about: bool,
    /// The menu bar's menus and where each was drawn last frame, so a
    /// script can open one (`ui menu=file`).
    menu_buttons: Vec<(&'static str, egui::Rect)>,
    /// A click the application gives itself, on a menu a script asked to
    /// open: where, and whether the press has gone in (the release follows
    /// a frame later, as a mouse's does).
    menu_click: Option<(egui::Pos2, bool)>,
    /// A drag across the viewport a script asked for (`ui drag`), under way.
    scripted_drag: Option<view_timing::ScriptedDrag>,
    /// A script's files held over the window, or let go of over it
    /// (`assistant` with `drop`), as a person's would be.
    scripted_drop: Option<ScriptedDrop>,
    /// Whether a final render was running at the last frame: its start is
    /// when the viewport lets go of the graphics card (`Orchestrator::let_go`).
    final_render_running: bool,
    /// How long the viewport's pictures take to answer (`view_timing`).
    answers: view_timing::Answers,
    /// The UV editor window: a part's layout, and a label placed on it.
    uv_editor: uv_editor::UvEditor,
    /// What went wrong last time, or in a worker just now, or from Help.
    crash_window: crash::CrashWindow,
    /// Help > Test this computer.
    self_test: self_test::SelfTest,
    /// The status line last noted for a crash report.
    noted_status: String,
    show_hud: bool,
    /// The selection's outline in the view (View › Selection outline,
    /// Shift+H). Hidden, a selected part shows as it is while its material
    /// is edited: deselecting it to see it also put its material away. For
    /// the session only, so a new one starts with it shown.
    show_selection_outline: bool,
    /// The move, turn and scale gizmo on the selection (View › Gizmo,
    /// Shift+G). For the session only, as the outline.
    show_gizmo: bool,
    /// The statistics' frame rate and memory, measured as frames go by.
    readout: readout::Readout,
    /// When the frame before this one started (`frame_pause`).
    frame_before: Option<std::time::Instant>,
    /// The graphics card the window draws on, as its OpenGL names it, for
    /// the statistics in the views it draws.
    graphics_card: String,
    viewport_paused: bool,
    window_title: String,
    /// What the viewport last said about its engine, and the fallback the
    /// person has already been told about, so the notice comes once.
    engine_note: Option<orchestrator::EngineNote>,
    told_fallback: Option<String>,
    ui_capture: ui_capture::UiCapture,
    render_window: render_window::RenderWindow,
    batch: batch::BatchRenderer,
    /// Sessions from a previous run that crashed (§4.5), waiting on the user's
    /// answer. Empty once they have decided.
    recoverable: Vec<tequila_format::journal::Recoverable>,
    /// The document the panels last saw, by its epoch: when another one is
    /// opened, what they hold about the old one is let go.
    seen_epoch: u64,
}

/// The pages of the Project window, in the order `docs/04` §1.1 lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProjectTab {
    Scene,
    Material,
    Environment,
    Lighting,
    Camera,
    Image,
    Studios,
    Scripting,
}

impl ProjectTab {
    const ALL: [ProjectTab; 8] = [
        ProjectTab::Scene,
        ProjectTab::Material,
        ProjectTab::Environment,
        ProjectTab::Lighting,
        ProjectTab::Camera,
        ProjectTab::Image,
        ProjectTab::Studios,
        ProjectTab::Scripting,
    ];

    fn label(self) -> &'static str {
        match self {
            ProjectTab::Scene => "Scene",
            ProjectTab::Material => "Material",
            ProjectTab::Environment => "Environment",
            ProjectTab::Lighting => "Lighting",
            ProjectTab::Camera => "Camera",
            ProjectTab::Image => "Image",
            ProjectTab::Studios => "Snapshots",
            ProjectTab::Scripting => "Scripting",
        }
    }

    fn icon(self) -> icons::Icon {
        match self {
            ProjectTab::Scene => icons::Icon::Scene,
            ProjectTab::Material => icons::Icon::Material,
            ProjectTab::Environment => icons::Icon::Environment,
            ProjectTab::Lighting => icons::Icon::Light,
            ProjectTab::Camera => icons::Icon::Camera,
            ProjectTab::Image => icons::Icon::Image,
            ProjectTab::Studios => icons::Icon::Studios,
            ProjectTab::Scripting => icons::Icon::Script,
        }
    }

    /// The page's own colour, on its rail icon and its heading.
    fn hue(self) -> theme::Hue {
        match self {
            ProjectTab::Scene => theme::Hue::Blue,
            ProjectTab::Material => theme::Hue::Pink,
            ProjectTab::Environment => theme::Hue::Green,
            ProjectTab::Lighting => theme::Hue::Amber,
            ProjectTab::Camera => theme::Hue::Violet,
            ProjectTab::Image => theme::Hue::Orange,
            ProjectTab::Studios => theme::Hue::Sky,
            ProjectTab::Scripting => theme::Hue::Slate,
        }
    }

    /// What the tab is for, in a line: under its title, and on its rail
    /// icon's tooltip.
    fn hint(self) -> &'static str {
        match self {
            ProjectTab::Scene => "The parts of your model, and where they sit",
            ProjectTab::Material => "What the selected part is made of",
            ProjectTab::Environment => "Light around the model, backdrop and floor",
            ProjectTab::Lighting => "How light is worked out: faster or truer",
            ProjectTab::Camera => "Saved views, the lens and what is in focus",
            ProjectTab::Image => "Brightness, colour and finish of the picture",
            ProjectTab::Studios => "Saved shots, to switch between",
            ProjectTab::Scripting => "Scripts and AI apps driving Tequila",
        }
    }
}

/// A unit's name, spelled out rather than abbreviated.
///
/// "Millimetres" rather than "mm" in the one place the unit is being *chosen*:
/// the abbreviation is right on a field, where it follows a number and the
/// context is obvious, and ambiguous in a list where the reader is deciding.
fn unit_label(unit: tequila_core::units::LengthUnit) -> &'static str {
    use tequila_core::units::LengthUnit;
    match unit {
        LengthUnit::Unspecified => "Unspecified",
        LengthUnit::Millimetre => "Millimetres",
        LengthUnit::Centimetre => "Centimetres",
        LengthUnit::Metre => "Metres",
        LengthUnit::Inch => "Inches",
        LengthUnit::Foot => "Feet",
    }
}

/// What the Import dialog's Models filter offers: every model format the
/// importer reads, and KeyShot scenes, which an import brings in too.
fn importable() -> Vec<&'static str> {
    tequila_import::MODEL_EXTENSIONS.iter().copied().chain(["ksp", "bip"]).collect()
}

/// The notice when the viewport could not use Cycles: what happened, what
/// it does instead, and what usually fixes it, with Cycles' own words last.
fn fallback_notice(engine: tequila_scene::render::RenderEngine, why: &str) -> String {
    if engine == tequila_scene::render::RenderEngine::TequilaGpu {
        // Tequila's renderer on the card hands the view to the processor:
        // the same picture, drawn more slowly.
        return format!("The Rendered view is drawn on the processor: {why}.");
    }
    format!(
        "The graphics card could not render with Cycles, so the viewport uses Tequila's own renderer on the \
         processor. Updating the graphics driver usually fixes this; NVIDIA cards older than the GTX 16 and RTX 20 \
         series are not supported. Final renders fall back the same way. (Cycles: {why})"
    )
}

/// The viewport badge while Cycles has shown nothing yet: its own status,
/// shortened, and a word on why the first time is slow.
fn preparing_label(doing: &str) -> String {
    let doing = doing.trim();
    let lower = doing.to_lowercase();
    if lower.contains("kernel") || lower.contains("compil") {
        "preparing the graphics card (first time only, can take a few minutes)".to_string()
    } else if doing.is_empty() {
        "starting Cycles".to_string()
    } else {
        let mut short: String = doing.chars().take(60).collect();
        if doing.chars().count() > 60 {
            short.push('…');
        }
        short.to_lowercase()
    }
}

/// What the path prompt is collecting a path for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Import,
    Open,
    SaveAs,
}

/// Where the journal and auto-save snapshots live (§4.5): `.tequila/journal`
/// in the person's home, or in a portable copy's data folder.
fn journal_directory() -> std::path::PathBuf {
    // Disposable QA sessions must not rewrite the user's persisted queue.
    if let Some(directory) = std::env::var_os("TEQUILA_JOURNAL_DIR") {
        return directory.into();
    }
    tequila_format::library::home_directory().join("journal")
}

/// Hide the selection, and show everything again. A Mac's Cmd+H hides the
/// application, and never reaches Tequila: there it is Control+H.

/// What of the render settings the viewport's request reads: its denoise
/// switch and the denoiser's settings, the clamps, the engine.
type ViewportReads = (bool, u32, u32, bool, bool, Option<u32>, tequila_scene::render::RenderEngine, (usize, usize));

fn viewport_reads(settings: &tequila_scene::render::RenderSettings) -> ViewportReads {
    (
        settings.preview_denoise,
        settings.denoise_strength.to_bits(),
        settings.denoise_cadence,
        settings.prefilter_guides,
        settings.reject_fireflies,
        settings.clamp_indirect.map(f32::to_bits),
        settings.engine,
        // The render's size, which the preview's pixels are held to.
        (settings.width, settings.height),
    )
}

/// The part a click in the viewport landed on, and its triangle, or `None`
/// for a click on empty space.
///
/// A ray that meets something has not always met a part. The floor - the
/// shadow catcher under the product, which Material Preview and Rendered
/// trace - and an area light's stand-in are geometry in the scene the
/// renderer traces with no part of their own in the document. A click on
/// them is a click on empty space, and deselects: taken as "something was
/// hit", it left the selection as it was, and clicking beside a product
/// never deselected anything, since beside a product is the floor.
fn clicked_part(mapping: &tequila_scene::snapshot::SnapshotMapping, hit: &tequila_render_core::intersect::Hit) -> Option<(tequila_scene::tree::NodeId, u32)> {
    mapping.node_of(hit.instance).map(|node| (node, hit.primitive))
}

/// The group a double-click on `node` selects: the one it is in, or - when
/// the selection before the click was one of its groups - the group around
/// that, up to the outermost. `None` for a part in no group.
fn enclosing_group(
    document: &tequila_scene::SceneDocument,
    node: tequila_scene::tree::NodeId,
    before: &[tequila_scene::tree::NodeId],
) -> Option<tequila_scene::tree::NodeId> {
    let enclosing = document.tree.ancestors(node);
    let parent = *enclosing.first()?;
    let next = match before {
        [level] => enclosing.iter().position(|n| n == level).map(|at| enclosing[(at + 1).min(enclosing.len() - 1)]),
        _ => None,
    };
    Some(next.unwrap_or(parent))
}

/// How many frames the window waits to learn its screen's size before it is
/// maximized without being fitted (`TequilaApp::fit_to_screen`).
const FIT_WAITS_AT_MOST: u32 = 30;

/// What the window is told once its screen's size is known: the size that
/// fits the screen, if `inner` does not, and then, for a workspace,
/// maximized - in that order, so the size is the one it goes back to.
///
/// Maximized as the window was made and fitted a frame later, a window too
/// big for its screen - 1440 x 900 points on a laptop at 125% or 150% - was
/// given its fitted size after Windows had maximized it, and kept it: half
/// the screen, at the top left, with Windows calling it maximized.
fn startup_window(inner: egui::Vec2, monitor: egui::Vec2, maximize: bool) -> Vec<egui::ViewportCommand> {
    let mut commands: Vec<egui::ViewportCommand> = fitted_window(inner, monitor).map(egui::ViewportCommand::InnerSize).into_iter().collect();
    if maximize {
        commands.push(egui::ViewportCommand::Maximized(true));
    }
    commands
}

/// The window's size on a screen of `monitor` points, if `inner` does not
/// fit: room is left for the menu bar, title bar and Dock or taskbar.
fn fitted_window(inner: egui::Vec2, monitor: egui::Vec2) -> Option<egui::Vec2> {
    let room = egui::vec2(monitor.x * 0.94, monitor.y * 0.86);
    (inner.x > room.x || inner.y > room.y).then(|| inner.min(room).max(egui::vec2(640.0, 480.0)))
}

/// Render pixels per point of viewport.
///
/// A screen with more than one pixel per point - a Mac's Retina screen, a
/// Windows screen set above 100% - takes egui's pixels per point, the text
/// size's zoom included, so a pixel of the picture is a pixel of the screen.
/// Rendered a pixel per point, it was a half-size picture stretched over a
/// Retina viewport: soft beside the panels around it, drawn at the screen's
/// own resolution.
///
/// A screen of one pixel per point keeps one, whatever the text size: its
/// picture, and what it costs, stay as they always were.
fn render_scale(native_pixels_per_point: Option<f32>, pixels_per_point: f32) -> f32 {
    if native_pixels_per_point.unwrap_or(1.0) > 1.0 { pixels_per_point } else { 1.0 }
}

/// The viewport's size as the status bar gives it, in pixels: the picture's
/// own, `picture`, where the renderer draws the view. Where the graphics
/// card draws Solid (`card_draws`) it draws straight to the window and
/// leaves no picture to measure, so the size is the view's, `points` at
/// `pixels_per_point` - whatever picture the renderer put up last, the
/// Rendered view's from before Solid, or none.
fn view_size_shown(card_draws: bool, picture: (usize, usize), points: (usize, usize), pixels_per_point: f32) -> (usize, usize) {
    if !card_draws && picture.0 > 0 && picture.1 > 0 {
        return picture;
    }
    let pixels = |n: usize| (n as f32 * pixels_per_point).round() as usize;
    (pixels(points.0), pixels(points.1))
}

/// The render's size, in pixels, for a viewport `points` across.
fn render_pixels(points: (usize, usize), scale: f32) -> (usize, usize) {
    let pixels = |n: usize| ((n as f32 * scale).round() as usize).max(1);
    (pixels(points.0), pixels(points.1))
}

/// The preview's size in pixels for a viewport `points` across at `scale`
/// pixels a point, and its pixels a point: the viewport's own pixels
/// (`render_pixels`), but no more of them than the final render, `render`,
/// has, in the viewport's own shape, drawn stretched over the rest. On a big
/// monitor the preview was the window's size: a 27-inch Retina screen's
/// viewport was 13 million pixels, traced and denoised, for a 1920 x 1080
/// render of two, and the bigger the monitor the slower the preview. Held to
/// the render's pixels it shows the detail the render will have and costs
/// what that costs. A viewport with fewer pixels than the render keeps its
/// own.
fn preview_pixels(points: (usize, usize), scale: f32, render: (usize, usize)) -> ((usize, usize), f32) {
    let (width, height) = render_pixels(points, scale);
    let (have, cap) = ((width * height) as f64, (render.0.max(1) * render.1.max(1)) as f64);
    if have <= cap {
        return ((width, height), scale);
    }
    let shrink = (cap / have).sqrt();
    let size = (((width as f64 * shrink) as usize).max(1), ((height as f64 * shrink) as usize).max(1));
    (size, scale * size.0 as f32 / width as f32)
}

/// The guides on the Help menu: title, the file beside a packaged Tequila,
/// its source in `docs`, and what it is about.
const GUIDES: [(&str, &str, &str, &str); 3] = [
    ("Scripting and AI apps", "SCRIPTING.md", "SCRIPTING.md", "Driving Tequila from Python, the console and AI apps"),
    ("Writing plugins", "PLUGINS.md", "plugins.md", "Panels, commands and automations of your own, in Python"),
    ("Making materials", "MATERIALS.md", "materials-authoring.md", "Library materials, recipes and material packages"),
];

/// A file shipped beside the application (`packaged`), or - run from a
/// checkout - `source` in the checkout it was built from.
fn shipped_file(packaged: &str, source: &str) -> Option<std::path::PathBuf> {
    shipped_file_from(std::env::current_exe().ok()?.parent()?, packaged, source)
}

/// The same, for a program in `folder`.
fn shipped_file_from(folder: &std::path::Path, packaged: &str, source: &str) -> Option<std::path::PathBuf> {
    shipped_in(folder, packaged).or_else(|| folder.ancestors().map(|a| a.join(source)).find(|p| p.is_file()))
}

/// A file shipped with the application: beside the executable, or in a Mac
/// app bundle - whose executable is in `Contents/MacOS`, where only code may
/// go - in the bundle's `Contents/Resources`.
pub(crate) fn beside_application(name: &str) -> Option<std::path::PathBuf> {
    shipped_in(std::env::current_exe().ok()?.parent()?, name)
}

fn shipped_in(folder: &std::path::Path, name: &str) -> Option<std::path::PathBuf> {
    let beside = folder.join(name);
    if beside.is_file() {
        return Some(beside);
    }
    let resources = folder.parent()?.join("Resources").join(name);
    (folder.file_name()? == "MacOS" && resources.is_file()).then_some(resources)
}

/// What `BUILD.txt` beside a packaged Tequila says: when it was built, and
/// from which revision. `None` for a build run from its checkout.
/// This build, in a line: when and from what it was built.
fn build_line() -> String {
    match build_note() {
        Some((built, source)) => {
            let date = built.get(..16).unwrap_or(&built).replace('T', " ");
            match source.get(..10) {
                Some(short) => format!("built {date} · source {short}"),
                None => format!("built {date}"),
            }
        }
        None => format!("development build {}", env!("CARGO_PKG_VERSION")),
    }
}

fn build_note() -> Option<(String, String)> {
    read_build_note(&std::fs::read_to_string(beside_application("BUILD.txt")?).ok()?)
}

fn read_build_note(text: &str) -> Option<(String, String)> {
    // Windows PowerShell writes it with a byte-order mark.
    let text = text.trim_start_matches('\u{feff}');
    let field = |key: &str| text.lines().find_map(|l| l.strip_prefix(key)).map(|v| v.trim().to_string());
    let built = field("Built:")?;
    let source = field("Source:").unwrap_or_default();
    Some((built, source))
}

/// The scene every session starts from.
///
/// Opening on an empty document would show a blank viewport, which says
/// nothing about whether the renderer works. The demo scene is a real
/// document — importable, selectable, saveable — so the first frame
/// exercises the same path everything else does. A crashed session that was
/// never saved is recovered onto it too, since its journal starts from it.
/// What Frame selection (or Frame all, or with nothing selected) frames:
/// the selected parts' bounds in the world, or everything shown.
fn framing_bounds(project: &Project, everything: bool) -> tequila_core::math::Aabb {
    use tequila_core::math::Aabb;
    let document = project.document();
    if everything || project.selection.is_empty() {
        return tequila_scene::snapshot::visible_bounds(document);
    }
    let mut bounds = Aabb::EMPTY;
    for node in project.selection.nodes() {
        for id in document.tree.descendants_and_self(node) {
            let Some(part) = document.tree.get(id) else {
                continue;
            };
            let tequila_scene::tree::NodeKind::Part { mesh } = part.kind else {
                continue;
            };
            if let Some(source) = document.geometry.get(mesh) {
                bounds.extend(&source.bounds().transformed(&document.tree.world_transform(id)));
            }
        }
    }
    bounds
}

/// What a 3D mouse turns the view about: the selection's centre, or the
/// model's when nothing is selected; `None` for an empty scene, which
/// turns about the view's own centre.
fn navigation_pivot(project: &Project) -> Option<Vec3> {
    let bounds = framing_bounds(project, false);
    (!bounds.is_empty()).then(|| bounds.center())
}

fn starter_document() -> tequila_scene::SceneDocument {
    tequila_scene::demo::demo_document_sized(tequila_scene::demo::DemoMaterial::Plastic, 0.18, tequila_scene::demo::STARTER_RADIUS)
}

/// Unique per run, so two open windows cannot interleave into one journal.
fn session_id() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("{}-{now}", std::process::id())
}

/// The materials the library shows, read from their files. Its thumbnails
/// have a studio of their own, lit to tell materials apart at ninety pixels
/// rather than to light a product.
fn read_library() -> LibraryTab {
    LibraryTab::new(Arc::new(tequila_scene::demo::preview_environment()))
}

impl TequilaApp {
    fn new(library: LibraryTab) -> Self {
        let environment = Arc::new(tequila_scene::demo::studio_environment());
        let mut project = Project::with_document(starter_document(), environment);

        // Skies and environment images are built off the UI thread, so a sky
        // slider can be dragged without stalling every frame.
        project.set_environment_asynchronous(true);

        let directory = journal_directory();
        let id = session_id();
        // Scanned *before* this session's own journal is created, so the list
        // cannot include the session doing the scanning.
        let recoverable = tequila_format::journal::recoverable(&directory, &id);
        project.begin_session(&directory, &id);

        let mut app = TequilaApp::assemble(project, recoverable, library);
        let recent_file = recent::file();
        app.recent = recent::read(&recent_file);
        app.recent_file = Some(recent_file);
        app.updates = update::Updates::with_preferences(update::Preferences::load());
        app.spacemouse = spacemouse::SpaceMouse::load();
        app.screenshots = screenshot::Preferences::load();
        let guides_file = composition::Guides::file();
        app.guides = composition::Guides::load(&guides_file);
        app.guides_file = Some(guides_file);
        let sections_file = sections::Store::file();
        app.sections = sections::Store::load(&sections_file);
        app.sections_file = Some(sections_file);
        // The session starts as the person's settings say.
        app.load_preferences(preferences::file());
        // The graphics card's Cycles kernels, built while the person opens
        // and sets up a scene rather than when the Rendered view first asks
        // for them (`tequila_render_cycles::prepare`): seconds where they
        // are built already, minutes after an update. After the window is
        // up, and on a thread of its own.
        let devices = app.prefs.view_devices.clone();
        let _ = std::thread::Builder::new().name("tequila-cycles-kernels-start".to_string()).spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(3));
            if tequila_render_cycles::available().is_ok() && tequila_render_cycles::prepare::can_prepare() {
                let plan = render_devices::cycles_plan(tequila_scene::render::RenderEngine::CyclesGpu, &devices, tequila_render_core::devices::Use::View);
                let _ = tequila_render_cycles::prepare::readiness(&plan.device);
            }
        });
        // Renders from earlier sessions, beside the queue and the journal.
        app.render_window.remember_in(&directory);
        // The AI providers the person has connected, beside the other state.
        if let Some(home) = directory.parent() {
            app.assistant.load(home.join("assistant.json"));
        }
        let finished = app.project.queue().jobs().to_vec();
        app.render_window.remember_finished(&finished);
        app.start_up();
        app.updates.start_up();
        app
    }

    /// An application around a document, with nothing else: no journal, no
    /// socket, no file from the command line. What the scripting handler's
    /// tests drive, so they exercise the real handler on a real application
    /// without touching the user's home directory or opening a port.
    #[cfg(test)]
    pub(crate) fn for_tests() -> Self {
        let project = Project::with_document(
            tequila_scene::demo::demo_document(tequila_scene::demo::DemoMaterial::Plastic, 0.18),
            Arc::new(tequila_scene::demo::studio_environment()),
        );
        TequilaApp::assemble(project, Vec::new(), read_library())
    }

    fn assemble(project: Project, recoverable: Vec<tequila_format::journal::Recoverable>, library: LibraryTab) -> Self {
        let mut app = TequilaApp {
            orchestrator: Orchestrator::new(),
            camera: OrbitCamera::framing(
                Vec3::new_y(tequila_scene::demo::STARTER_RADIUS),
                tequila_scene::demo::STARTER_RADIUS * 1.25,
                16.0 / 9.0,
            ),
            texture: None,
            image: DisplayImage::default(),
            seen_generation: 0,
            project,
            scene_tab: SceneTab::default(),
            material_tab: MaterialTab::default(),
            // A test application finds none of the person's tools.
            substance: if cfg!(test) { substance::Renders::default() } else { substance::Renders::for_this_computer() },
            library,
            // A test application has no plugins of the person's.
            plugins: if cfg!(test) {
                plugins::Plugins::load_from(Vec::new(), std::env::temp_dir().join(format!("tequila-test-plugins-{}.json", std::process::id())))
            } else {
                plugins::Plugins::load()
            },
            plugins_window: Default::default(),
            plugin_selection: Vec::new(),
            recent: Vec::new(),
            recent_file: None,
            start_screen: Default::default(),
            start_screen_after_recovery: false,
            updates: Default::default(),
            outline_key: None,
            channel_wakes: false,
            dragging: None,
            show_library: true,
            show_axis_legend: true,
            show_project: true,
            full_viewport: false,
            presenting: None,
            show_model_edges: false,
            show_render_frame: true,
            fullscreen_request: None,
            batch_plan: None,
            web_plan: None,
            web_export: None,
            spin_plan: None,
            spin_pending: Vec::new(),
            toasts: toast::Toasts::default(),
            context_target: None,
            material_clipboard: Default::default(),
            drag_highlight: Vec::new(),
            project_tab: ProjectTab::Scene,
            pending_unit: None,
            imports: Vec::new(),
            import_dialogs: Default::default(),
            script_imports: Vec::new(),
            view_left: None,
            view_moves_by_hand: 0,
            update_report: None,
            model_units: None,
            lighting_offer: None,
            improve_model: None,
            shading: orchestrator::Shading::default(),
            view_mode: view_mode::ViewMode::default(),
            pending_look: None,
            keep_pending_look: false,
            prefs: preferences::Prefs::default(),
            shortcuts: shortcuts::Shortcuts::default(),
            prefs_file: None,
            preferences: preferences::Window::default(),
            open_look: None,
            last_preview_mode: view_mode::ViewMode::default(),
            channel: None,
            channel_record: None,
            pending_screenshot: None,
            screenshots: screenshot::Preferences::default(),
            guides: composition::Guides::default(),
            guides_file: None,
            sections: sections::Store::default(),
            sections_file: None,
            open_guides_menu: None,
            screenshot_waiting: false,
            screenshot_drawn: false,
            last_screenshot: None,
            pending_window_size: None,
            pending_inspector_scroll: None,
            inspector_scrolled: [0.0; 5],
            console: console::Console::default(),
            graph_editor: graph_editor::GraphEditor::default(),
            solid: solid_gpu::SolidView::new(false),
            gpu_solid_submitted: false,
            cpu_checker_submitted: None,
            settings_submitted: None,
            outlined: Vec::new(),
            uv_link_seen: None,
            assistant: assistant::Assistant::default(),
            quit_requested: false,
            close_approved: false,
            fitted: false,
            maximize_on_fit: false,
            fit_waits: 0,
            selected_before_click: Vec::new(),
            box_drawing: None,
            viewport_rect: egui::Rect::NOTHING,
            screenshot_viewport: false,
            screenshot_window: None,
            native_windows: false,
            title_bar_dark: None,
            activity: scripting_tab::Activity::default(),
            screenshot_requested: false,
            screenshot_settle: None,
            gizmo: gizmo_ui::GizmoUi::default(),
            label_gizmo: label_gizmo::LabelGizmo::default(),
            mapping_gizmo: mapping_gizmo::MappingGizmo::default(),
            material_gizmo: material_gizmo::MaterialGizmo::default(),
            pin_gizmo: pin_gizmo::PinGizmo::default(),
            measure: measure_tool::MeasureTool::default(),
            focus_pick: focus_pick::FocusPick::default(),
            sketch: sketch::Sketch::default(),
            studio_tab: studio_tab::StudioTab::default(),
            templates_panel: templates_panel::TemplatesPanel::default(),
            spacemouse: spacemouse::SpaceMouse::default(),
            spacemouse_studio: None,
            environment_tab: Default::default(),
            camera_tab: Default::default(),
            image_tab: Default::default(),
            lighting_tab: Default::default(),
            published_style: ImageStyle::default(),
            viewport_size: (0, 0),
            render_scale: 1.0,
            submitted_generation: 0,
            interacting: false,
            show_help: false,
            show_about: false,
            menu_buttons: Vec::new(),
            menu_click: None,
            scripted_drag: None,
            scripted_drop: None,
            final_render_running: false,
            answers: view_timing::Answers::default(),
            uv_editor: uv_editor::UvEditor::default(),
            crash_window: crash::CrashWindow::default(),
            self_test: self_test::SelfTest::default(),
            noted_status: String::new(),
            show_hud: false,
            show_selection_outline: true,
            show_gizmo: true,
            readout: readout::Readout::default(),
            frame_before: None,
            graphics_card: String::new(),
            viewport_paused: false,
            window_title: String::new(),
            engine_note: None,
            told_fallback: None,
            ui_capture: Default::default(),
            render_window: Default::default(),
            batch: batch::BatchRenderer::new(),
            recoverable,
            seen_epoch: 0,
        };

        // A file on the command line replaces the demo scene. Done after the
        // app is otherwise built so it goes through exactly the same path a
        // dialog would, framing and status line included.
        // The opening view is document state like any other camera, so it goes
        // through the bus — and then the document is declared clean, because
        // nobody has edited anything yet.
        app.sync_viewport_camera();
        app.project.mark_clean();
        app
    }

    /// Everything a real launch does beyond building the application: the
    /// file on the command line, the scripting channel, capture hooks.
    fn start_up(&mut self) {
        let app = self;
        // Named on the command line, or - on a Mac - sent by Finder as the
        // application launched.
        let given: Vec<std::path::PathBuf> = file_from_arguments().into_iter().chain(mac::take_opened()).collect();
        if given.iter().any(|path| {
            matches!(texture_pack::classify_drop(path), texture_pack::Dropped::Model | texture_pack::Dropped::Project | texture_pack::Dropped::Scene)
        }) {
            // Start from nothing, not from the demo. Importing alongside it
            // leaves a 40-metre ground plane in the scene, and framing the
            // camera on everything then makes a pair of glasses 140 mm across
            // a speck in the middle of the screen — which reads as "the model
            // did not load".
            app.project.reset();
        }
        let told = !given.is_empty();
        for path in given {
            app.open_given(path);
        }
        // The start screen, unless the launch said what to open, a crashed
        // session waits to be recovered, or nobody is there to see it.
        let due = !told
            && !theme::appearance().start_screen_hidden
            && std::env::var_os("TEQUILA_UI_CAPTURE").is_none()
            && std::env::var_os("TEQUILA_NO_START_SCREEN").is_none();
        app.start_screen.open = due && app.recoverable.is_empty();
        app.start_screen_after_recovery = due && !app.recoverable.is_empty();
        // Last, and never fatal: an application that would not open
        // because a port was busy is a worse tool than one that is simply not
        // scriptable this session. `TEQUILA_NO_CHANNEL` turns it off for
        // anyone who would rather not have a socket at all.
        if std::env::var_os("TEQUILA_NO_CHANNEL").is_none() {
            match tequila_scripting::server::Channel::start_with(tequila_scripting::document::APP_OWN_OPERATIONS) {
                Ok(open) => {
                    let file = if tequila_format::library::portable_directory().is_some() {
                        "data/channel.json beside the program"
                    } else {
                        "~/.tequila/channel.json"
                    };
                    app.project.status = format!("Scripting channel ready on port {} — see {file}", open.port());
                    app.channel = Some(open);
                }
                Err(error) => app.project.status = error,
            }
        }

        if std::env::var_os("TEQUILA_UI_CAPTURE").is_some() && std::env::var_os("TEQUILA_UI_MATERIAL").is_some() {
            let part = app.project.document().tree.iter().find_map(|node| node.material.map(|_| node.id));
            if let Some(part) = part {
                app.project.selection.select_many([part], tequila_scene::selection::SelectionMode::Replace);
                app.project_tab = ProjectTab::Material;
                app.camera_tab.show_grid = std::env::var_os("TEQUILA_UI_GRID").is_some();
                // TEQUILA_UI_LABEL=<png> adds a label to the selected part
                // and arms its placement, so a capture can show the frame and
                // the mode banner. A label otherwise arrives only through a
                // file dialog, which a screenshot run cannot open.
                if let Some(artwork) = std::env::var_os("TEQUILA_UI_LABEL") {
                    app.add_capture_label(part, std::path::PathBuf::from(artwork));
                }
                // TEQUILA_UI_TAB picks the inspector tab, so a capture can
                // show a panel other than Material.
                if let Some(tab) = std::env::var_os("TEQUILA_UI_TAB") {
                    if tab.to_string_lossy().eq_ignore_ascii_case("scripting") {
                        app.project_tab = ProjectTab::Scripting;
                        app.console.show_and_focus();
                    }
                    if tab.to_string_lossy().eq_ignore_ascii_case("environment") {
                        app.project_tab = ProjectTab::Environment;
                    }
                }
                // TEQUILA_UI_PINS=<preset> applies a lighting preset, so a
                // capture can show the pin controls and what they do to the
                // render. Pins otherwise arrive by clicking a button.
                // Pins light the scene through the environment, which Solid
                // mode does not use — it shades from a fixed rig. A capture
                // meant to show what a pin does has to be in Rendered mode.
                if std::env::var_os("TEQUILA_UI_RENDERED").is_some() {
                    app.view_mode = view_mode::ViewMode::Rendered;
                    app.shading = orchestrator::Shading::Rendered;
                }
                // TEQUILA_UI_SKY=<time of day> turns the sky on, so a
                // capture can show what it does.
                if let Some(when) = std::env::var_os("TEQUILA_UI_SKY") {
                    let sky = sky_panel::preset(&when.to_string_lossy());
                    let _ = app.project.apply(Command::SetSky {
                        sky: Box::new(Some(sky)),
                    });
                }
                if let Some(name) = std::env::var_os("TEQUILA_UI_PINS") {
                    let wanted = name.to_string_lossy().to_ascii_lowercase();
                    if let Some((_, _, pins)) = pin_panel::studio_presets()
                        .into_iter()
                        .find(|(preset, _, _)| preset.to_ascii_lowercase() == wanted)
                    {
                        let _ = app
                            .project
                            .apply(Command::SetEnvironmentPins { pins });
                    }
                }
            }
        }
    }

    /// The viewport's aspect ratio, for every control that is stated against
    /// the frame rather than against the sensor.
    fn aspect(&self) -> f32 {
        let (width, height) = self.viewport_size;
        if height == 0 {
            return 16.0 / 9.0;
        }
        width as f32 / height as f32
    }

    fn submit(&mut self) {
        if self.viewport_size.0 == 0 || self.viewport_size.1 == 0 {
            return;
        }
        let settings = self.project.render_settings().clone();
        // No more pixels than the final render has (`preview_pixels`).
        let ((width, height), pixels_per_point) = preview_pixels(self.viewport_size, self.render_scale, (settings.width, settings.height));
        // The UV editor's checker, where the processor draws Solid: the
        // graphics card's Solid is handed it as it draws.
        let checker = self.cpu_checker();
        self.cpu_checker_submitted = checker.as_ref().map(|c| c.0);
        self.settings_submitted = Some(viewport_reads(&settings));
        let now = std::time::Instant::now();
        self.orchestrator.submit(RenderRequest {
            camera: self.camera.camera,
            width,
            height,
            config: self.project.integrator_config(),
            scene: self.project.scene(),
            scene_generation: self.project.generation(),
            // The viewport and the final render denoise with the same
            // strength, cadence and guides, from the document: a preview
            // denoised otherwise than its render would not look like it.
            // Whether to denoise at all is the viewport's own switch, on its
            // toolbar - to see the noise, or to see it clean while the render
            // is kept raw - saved with the project as the render's is.
            denoise: settings.preview_denoise,
            denoise_strength: settings.denoise_strength,
            denoise_cadence: settings.denoise_cadence,
            prefilter_guides: Some(settings.prefilter_guides),
            reject_fireflies: settings.reject_fireflies,
            clamp_indirect: settings.clamp_indirect,
            clamp_direct: settings.clamp_direct,
            interacting: self.interacting,
            gpu_solid: self.gpu_solid(),
            shading: self.shading,
            engine: settings.engine,
            devices: self.prefs.view_devices.clone(),
            pixels_per_point,
            checker,
            submitted: now,
        });
        self.answers.asked(self.camera.camera, now);
        self.gpu_solid_submitted = self.gpu_solid();
    }

    /// The UV editor's checker for the processor's Solid: only while the
    /// processor draws it, and not in a presentation.
    fn cpu_checker(&mut self) -> Option<(u64, Arc<tequila_render_core::preview::PreviewChecker>)> {
        if self.shading == orchestrator::Shading::Fast && !self.gpu_solid() && self.presenting.is_none() {
            self.uv_editor.cpu_checker(&self.project)
        } else {
            None
        }
    }

    /// Show `mode` in the viewport.
    fn set_view_mode(&mut self, mode: view_mode::ViewMode) {
        if self.view_mode == mode {
            return;
        }
        self.view_mode = mode;
        self.shading = mode.shading();
        self.submit();
    }

    /// Whether Solid is drawn by the GPU this frame.
    fn gpu_solid(&self) -> bool {
        self.shading == orchestrator::Shading::Fast
            && self.solid.usable()
            && !matches!(self.camera.camera.projection, tequila_render_core::camera::Projection::Equirectangular)
    }
}

impl TequilaApp {
    /// Write the viewport's view into the active saved camera.
    ///
    /// The orbit controls and the Camera tab edit the same camera, so one of
    /// them has to be the writer and the other the reader on any given frame.
    /// Orbiting writes here; the tab reads what it finds and writes back only
    /// when a control actually moved. Without this the tab would show the
    /// camera as it was when it was saved, and the first touch of any slider
    /// would teleport the view back there.
    ///
    /// One command per changed frame, which `Command::can_merge_with` folds
    /// into a single undo entry for the whole drag.
    fn sync_viewport_camera(&mut self) {
        let saved = self.project.camera();
        if saved.camera == self.camera.camera && saved.target == self.camera.target {
            return;
        }
        let index = self.project.document().cameras.active_index();
        let name = saved.name.clone();
        let _ = self.project.apply(Command::SetCamera {
            index,
            camera: Box::new(self.camera.to_saved(name)),
        });
    }

    /// Undo, with the view following the document's camera.
    ///
    /// The viewport writes its own camera into the document every frame
    /// ([`TequilaApp::sync_viewport_camera`]), so an undone orbit, studio
    /// switch or rescale that moved the camera was written straight back, as
    /// a new step that also threw the redo away. The scripting channel has
    /// always followed the camera after an undo; the menu and the keys did
    /// not.
    fn undo(&mut self) {
        let before = self.project.camera().clone();
        self.project.undo();
        self.follow_camera(&before);
    }

    /// Redo, likewise.
    fn redo(&mut self) {
        let before = self.project.camera().clone();
        self.project.redo();
        self.follow_camera(&before);
    }

    fn follow_camera(&mut self, before: &tequila_scene::lighting::SavedCamera) {
        if self.project.camera() != before {
            self.camera.adopt(self.project.camera());
            self.submit();
        }
    }
}

/// What an import's own thread hands over.
enum Arrived {
    /// A model read, for an update to match against what is in the scene.
    Read(tequila_import::ReadModel),
    /// A new model, prepared there up to needing the document: the slow
    /// part of an import, kept off the window's thread.
    Prepared(project::PreparedImport),
    /// A scene from another renderer, opened as a document of its own.
    Opened(Box<(tequila_scene::SceneDocument, tequila_import::ImportReport)>),
}

/// A model file being read on another thread.
struct PendingImport {
    document_epoch: u64,
    /// The file's name, for the status line.
    name: String,
    /// The file, for the plugins told it was imported.
    path: std::path::PathBuf,
    /// The model it updates, by its top nodes; `None` for a new import.
    update: Option<Vec<tequila_scene::tree::NodeId>>,
    receiver: std::sync::mpsc::Receiver<Result<Arrived, tequila_import::ImportError>>,
    /// When it started, for the status line's running time.
    started: std::time::Instant,
    /// What the import dialog asked for once it is in; `None` frames the
    /// camera on the scene, as an import always did.
    plan: Option<import_dialog::Plan>,
}

/// What Presentation mode put aside, to put back.
struct Presentation {
    full_viewport: bool,
    view_mode: view_mode::ViewMode,
    show_hud: bool,
    show_axis_legend: bool,
}

/// The spin viewer's choices.
#[derive(Clone)]
struct SpinPlan {
    options: tequila_format::spin::SpinOptions,
    transparent: bool,
}

/// A spin viewer whose frames are rendering.
struct SpinPending {
    folder: std::path::PathBuf,
    title: String,
    options: tequila_format::spin::SpinOptions,
    width: usize,
    height: usize,
    jobs: Vec<u64>,
}

/// The web export's choices.
#[derive(Clone)]
struct WebPlan {
    live: bool,
    photos: bool,
}

/// A batch of configurations, waiting for a yes.
#[derive(Clone)]
struct BatchPlan {
    combinations: usize,
    capped: bool,
    /// Seconds for one, if anything says.
    each: Option<f64>,
    summary: String,
}

/// Files a script drags onto the window, at a place in it.
struct ScriptedDrop {
    paths: Vec<std::path::PathBuf>,
    at: egui::Pos2,
    /// Held over the window rather than let go of.
    hold: bool,
    dropped: bool,
}

impl ScriptedDrop {
    fn frame(&mut self, input: &mut egui::RawInput) {
        if self.hold {
            input.hovered_files = self.paths.iter().map(|path| egui::HoveredFile { path: Some(path.clone()), ..Default::default() }).collect();
        } else if !std::mem::replace(&mut self.dropped, true) {
            input.dropped_files.extend(self.paths.iter().map(|path| egui::DroppedFile { path: Some(path.clone()), ..Default::default() }));
        }
    }
}

impl eframe::App for TequilaApp {
    /// A script's click on a menu (`menu_click`), as the mouse would give
    /// it: pressed on one frame, released on the next.
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        if let Some(drag) = self.scripted_drag.as_mut() {
            if !drag.frame(self.viewport_rect, std::time::Instant::now(), raw_input) {
                self.scripted_drag = None;
            }
            ctx.request_repaint();
        }
        if let Some(drop) = self.scripted_drop.as_mut() {
            drop.frame(raw_input);
            ctx.request_repaint();
        }
        screen::before_frame(!raw_input.events.is_empty());
        let Some((pos, pressed)) = self.menu_click else { return };
        let modifiers = egui::Modifiers::default();
        if pressed {
            raw_input.events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers });
            self.menu_click = None;
        } else {
            raw_input.events.push(egui::Event::PointerMoved(pos));
            raw_input.events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers });
            self.menu_click = Some((pos, true));
        }
        ctx.request_repaint();
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // A window the desktop is not showing - covered by another, or on
        // another space - is not held to the screen's rate, and a view kept
        // moving there was drawn as fast as the processor went: 518 frames
        // a second orbiting a large model, one and a half cores for a
        // picture nobody saw. No screen shows more than a frame every 4 ms.
        if let Some(pause) = frame_pause(self.frame_before.map(|before| before.elapsed())) {
            std::thread::sleep(pause);
        }
        let frame_started = std::time::Instant::now();
        self.frame_before = Some(frame_started);
        self.readout.frame(frame_started);
        struct FrameTimer(std::time::Instant);
        impl Drop for FrameTimer {
            fn drop(&mut self) {
                let ms = self.0.elapsed().as_secs_f64() * 1000.0;
                profile::record("ui: frame", ms);
                view_timing::frame_took(ms);
            }
        }
        let _frame = FrameTimer(frame_started);
        // The palette follows egui's theme — the desktop's, in Auto. A look
        // asked for over the scripting channel is applied here, where the
        // context is, and not kept: a script trying themes should not
        // change the person's own choice.
        if let Some(look) = self.pending_look.take() {
            theme::set_appearance(ctx, look, std::mem::take(&mut self.keep_pending_look));
        }
        self.apply_preferences(ctx);
        // What was chosen in a Mac's own menu bar since the last frame.
        for command in mac::take_commands() {
            self.menu_command(ctx, command);
        }
        theme::sync(ctx);
        // The title bar in the interface's mode, not the desktop's.
        let dark = theme::p().dark;
        if self.title_bar_dark != Some(dark) {
            ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(if dark {
                egui::SystemTheme::Dark
            } else {
                egui::SystemTheme::Light
            }));
            self.title_bar_dark = Some(dark);
        }
        self.native_windows = !ctx.embed_viewports();
        // Last frame's navigation, recorded before any panel reads the camera.
        profile::time("ui: sync camera", || self.sync_viewport_camera());

        // An environment being built in the background: pick it up when it
        // lands, and keep frames coming until it does.
        if self.project.poll_environment() {
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }
        if self.poll_imports() {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        if channel::poll_imports(self) {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        // Substance materials' maps: renders that finished, and renders to
        // start now that settings have settled.
        for message in self.substance.poll(&mut self.project) {
            self.project.status = message.clone();
            self.toasts.info(message);
        }
        if self.substance.busy() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        // Another document: material keys start again at one in each, so
        // the graph editor would carry on editing whichever material of the
        // new one had its old key, and the assistant's "Undo request" would
        // reach into a history that is not its own.
        if self.seen_epoch != self.project.document_epoch() {
            self.seen_epoch = self.project.document_epoch();
            self.graph_editor.forget_document();
            self.uv_editor.forget_document();
            self.assistant.forget_turn();
        }

        // Scripted work, before the panels read the document, so a change
        // that arrived over the channel is drawn on the same frame it landed
        // rather than the one after.
        //
        // Taken out of `self` for the duration because the handler needs the
        // whole application and the channel is part of it; it goes straight
        // back afterwards.
        self.serve_channel(ctx);
        // Plugins: their code, their messages, their window and panels.
        self.plugins_frame(ctx);
        self.serve_screenshot(ctx);
        self.finish_screenshot();
        self.dropped_files(ctx);
        // The assistant's tool calls, carried out between frames like the
        // scripting channel's.
        let mut assistant = std::mem::take(&mut self.assistant);
        assistant.pump(self, ctx);
        self.assistant = assistant;

        if self.quit_requested {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if ctx.input(|i| i.viewport().close_requested()) {
            if self.quit_requested || self.confirm_close() {
                self.close_approved = true;
            } else {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
        }
        if !self.fitted {
            self.fit_to_screen(ctx);
        }
        if let Some(size) = self.pending_window_size.take() {
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
        }

        let name = self
            .project
            .path
            .as_ref()
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.project.document().meta.name.clone());
        let title = format!(
            "{}{} — Tequila",
            name,
            if self.project.has_unsaved_changes() {
                " *"
            } else {
                ""
            }
        );
        if title != self.window_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.window_title = title;
        }

        // Pull the newest finished image, if there is one. Never blocks: if
        // the renderer has nothing new, the previous texture is redrawn
        // (§9.1).
        let upload_started = std::time::Instant::now();
        self.engine_note = self.orchestrator.engine_note();
        if let Some(orchestrator::EngineNote::FellBack { engine, why }) = &self.engine_note {
            if self.told_fallback.as_deref() != Some(why.as_str()) {
                self.told_fallback = Some(why.clone());
                self.toasts.warn(fallback_notice(*engine, why));
            }
        }
        if let Some(image) = self.orchestrator.take_image(&mut self.seen_generation) {
            profile::record("ui: images shown", 0.0);
            self.answers.shown(image.asked, (image.width, image.height), image.samples, image.denoised);
            if image.width > 0 && image.height > 0 {
                let color_image = egui::ColorImage::from_rgba_unmultiplied(
                    [image.width, image.height],
                    &image.pixels,
                );
                match &mut self.texture {
                    Some(texture) => texture.set(color_image, egui::TextureOptions::LINEAR),
                    None => {
                        self.texture = Some(ctx.load_texture(
                            "viewport",
                            color_image,
                            egui::TextureOptions::LINEAR,
                        ))
                    }
                }
                self.image = image;
            }
            profile::record("ui: upload", upload_started.elapsed().as_secs_f64() * 1000.0);
        }

        if let Some(full) = self.fullscreen_request.take() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(full));
        }
        if self.presenting.is_some() {
            // Nothing but the view, whatever a shortcut toggled.
            self.full_viewport = true;
        } else {
            egui::TopBottomPanel::top("menu")
                .exact_height(44.0)
                .show_separator_line(true)
                .frame(egui::Frame::none().fill(theme::p().chrome).inner_margin(egui::Margin::symmetric(12.0, 0.0)))
                .show(ctx, |ui| profile::time("ui: menu", || self.menu_bar(ui)));
        }
        // Across the whole width, under the side panels as well as the
        // viewport: it is the window's frame, not the viewport's.
        if !self.full_viewport {
            egui::TopBottomPanel::bottom("status")
                .exact_height(26.0)
                .frame(egui::Frame::none().fill(theme::p().chrome).inner_margin(egui::Margin::symmetric(12.0, 0.0)))
                .show(ctx, |ui| profile::time("ui: status", || self.status_bar(ui)));
            egui::SidePanel::right("rail")
                .exact_width(RAIL)
                .resizable(false)
                .frame(egui::Frame::none().fill(theme::p().chrome))
                .show(ctx, |ui| profile::time("ui: rail", || self.inspector_rail(ui)));
        }
        // The inspector against its rail, so it opens and closes in one
        // place; the conversation, when it is open, between it and the
        // viewport.
        if !self.full_viewport && self.show_project {
            self.inspector_panel(ctx);
        }

        // The Project window, with the tabs `docs/04` §1.1 lists — the scene
        // tree among them. It was a panel of its own until people had three
        // columns of controls around a viewport that had what was left: the
        // tree and the material editor are never both being read at the same
        // moment, and a tab strip says so where two panels insist otherwise.
        self.assistant.panel.rect = None;
        self.sketch_ends();
        self.assistant.panel.drawing = self.sketch.on();
        if self.assistant.open && (self.assistant.detached || !self.full_viewport) {
            let can_undo = self.assistant.can_undo_turn(self.project.bus());
            let around = self.around();
            let mut assistant = std::mem::take(&mut self.assistant);
            let things = || self.assistant_things();
            let scene = || self.assistant_facts();
            let action = if assistant.detached {
                // A window of its own, to put beside Tequila or on another
                // display; closing it closes the Assistant.
                let mut open = true;
                let spec = windows::Spec {
                    kind: windows::Kind::Assistant,
                    title: "Assistant".into(),
                    size: egui::vec2(440.0, 680.0),
                    min_size: egui::vec2(320.0, 360.0),
                    resizable: true,
                    margin: 0.0,
                };
                let shown = windows::show(ctx, spec, &mut open, |window| window.default_width(420.0).default_height(560.0).resizable(true), |ui| assistant.show(ui, can_undo, &around, &things, &scene));
                match (shown.inner, open) {
                    (_, false) => assistant::Action::Close,
                    (Some(action), true) => action,
                    (None, true) => assistant::Action::None,
                }
            } else {
                egui::SidePanel::right("assistant")
                    .resizable(true)
                    .default_width(400.0)
                    .width_range(320.0..=680.0)
                    .frame(egui::Frame::none().fill(theme::p().panel))
                    .show(ctx, |ui| assistant.show(ui, can_undo, &around, &things, &scene))
                    .inner
            };
            match action {
                assistant::Action::Send => assistant.send(&around),
                assistant::Action::Ask { text, context } => assistant.ask(text, &context, Default::default(), &around),
                assistant::Action::Bring(path) => self.open_given(path),
                assistant::Action::Stop => assistant.stop(),
                assistant::Action::UndoTurn => assistant.undo_turn(self),
                assistant::Action::Answer { question, allow } => assistant.answer(self, question, allow),
                assistant::Action::NewChat => assistant.new_chat(),
                assistant::Action::OpenChat(id) => assistant.open_chat(&id),
                assistant::Action::DeleteChat(id) => assistant.delete_chat(&id),
                assistant::Action::SendViewport => assistant.send_viewport(self),
                assistant::Action::Draw if self.sketch.on() => self.sketch.put_away(),
                assistant::Action::Draw => {
                    self.sketch.start();
                    // The keys are the drawing's now, not the message box's.
                    ctx.memory_mut(|m| if let Some(field) = m.focused() { m.surrender_focus(field) });
                    // From a window of its own, the view may be behind it.
                    ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Focus);
                }
                assistant::Action::Detach(detached) => assistant.detached = detached,
                assistant::Action::Close => assistant.open = false,
                assistant::Action::None => {}
            }
            self.assistant = assistant;
        }
        {
            let mut assistant = std::mem::take(&mut self.assistant);
            assistant.providers_window(ctx);
            self.assistant = assistant;
        }

        if self.show_library
            && !self.full_viewport
            && (ctx.screen_rect().width() >= 1100.0 || !self.show_project)
        {
            // Its edge drags it wider, for more across; it is told its width
            // every frame, so nothing inside it can widen it as it once did,
            // a hundred points a frame (`library_tab::panel`).
            let (panel, shown) = library_tab::panel(ctx, self.library.width);
            let drawn = panel
                .frame(egui::Frame::none().fill(theme::p().panel).inner_margin(egui::Margin { left: 12.0, right: 12.0, top: 0.0, bottom: 0.0 }))
                .show(ctx, |ui| {
                    // Named for the section showing: the materials, or the
                    // Studios - whole studio setups.
                    let (title, about) = match self.library.section {
                        library_tab::Section::Materials => ("Materials", "Drag a finish onto your model"),
                        library_tab::Section::Studios => ("Studios", "A whole studio on your model in one step"),
                    };
                    panel_title(ui, icons::Icon::Library, theme::hue(theme::Hue::Pink), title, about, || {
                        self.show_library = false;
                    }, "Hide the library · M");
                    profile::time("ui: library", || self.library_panel(ui));
                })
                .response
                .rect;
            library_tab::keep_dragged_width(ctx, &mut self.library.width, drawn, shown);
        }

        // Plugins' panels docked to an edge, next to the view.
        if !self.full_viewport {
            self.plugin_docks(ctx);
        }

        // Under the viewport and between the side panels, as a terminal sits
        // under an editor: the scene stays in view while you type at it.
        if self.console.open && !self.full_viewport {
            egui::TopBottomPanel::bottom("console")
                .resizable(true)
                .default_height(240.0)
                .height_range(96.0..=900.0)
                .frame(egui::Frame::none().fill(console::background()))
                .show(ctx, |ui| self.console_panel(ui));
        }

        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(theme::p().panel))
            .show(ctx, |ui| profile::time("ui: viewport", || self.viewport(ui)));

        if self.presenting.is_some() {
            self.presentation_overlay(ctx);
        }
        if self.batch_plan.is_some() {
            self.batch_plan_window(ctx);
        }
        if self.web_plan.is_some() {
            self.web_plan_window(ctx);
        }
        if self.spin_plan.is_some() {
            self.spin_plan_window(ctx);
        }
        self.finish_spins();
        if self.web_export.as_ref().is_some_and(|job| job.is_finished()) {
            if let Some(job) = self.web_export.take() {
                self.project.status = match job.join() {
                    Ok(Ok(report)) => {
                        let note = if report.warnings.is_empty() { String::new() } else { format!(" ({})", report.warnings.join("; ")) };
                        format!("Exported the configurator to {}{note}", report.index.display())
                    }
                    Ok(Err(error)) => format!("The web export failed: {error}"),
                    Err(_) => "The web export failed".into(),
                };
            }
        } else if self.web_export.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
        }
        if self.show_help {
            self.help_window(ctx);
        }
        if self.show_about {
            self.about_window(ctx);
        }
        // A 3D mouse is read from the first frame, and set up here.
        self.spacemouse.start(ctx);
        self.preferences_window(ctx);
        // A label's UV editor button, from the Labels tab.
        let request = ctx.data_mut(|d| {
            let id = egui::Id::new(uv_editor::OPEN);
            let request = d.get_temp::<(tequila_scene::MaterialKey, usize)>(id);
            d.remove::<(tequila_scene::MaterialKey, usize)>(id);
            request
        });
        if let Some((material, label)) = request {
            self.uv_editor.edit(material, label);
        }
        uv_editor::show(ctx, &mut self.uv_editor, &mut self.project);
        self.start_screen_window(ctx);
        self.updates_window(ctx);
        // TEQUILA_CRASH_TEST: crash on purpose, once the window is up, to
        // see the report the next launch shows.
        crash::test_crash(ctx);
        // What the person sees happen, kept for a crash report.
        if self.project.status != self.noted_status {
            self.noted_status = self.project.status.clone();
            crash::note(&self.noted_status);
        }
        let fresh = crash::take_fresh();
        if !fresh.is_empty() {
            self.toasts.info("Something went wrong in the background. Help, Crash reports has what happened".to_string());
            self.crash_window.show_after_crash(fresh);
            self.crash_window.browsing = true;
        }
        // After the work is recovered or let go: that matters more.
        if self.recoverable.is_empty() {
            self.crash_window.ui(ctx);
        }
        self.self_test.ui(ctx);
        self.import_dialog_window(ctx);
        self.update_report_window(ctx);
        self.model_units_window(ctx);
        self.lighting_offer_window(ctx);
        self.improve_model_window(ctx);
        profile::time("ui: queue", || self.pump_queue(ctx));
        let mut window = std::mem::take(&mut self.render_window);
        window.follow(&self.batch);
        profile::time("ui: render window", || window.show(ctx, &mut self.project));
        window.act_on(&self.batch);
        let frames = window.frames_requested.take();
        self.render_window = window;
        if let Some((first, last)) = frames {
            self.queue_frames(first, last, None);
        }
        if !self.recoverable.is_empty() {
            self.recovery_window(ctx);
        }
        {
            let mut editor = std::mem::take(&mut self.graph_editor);
            let library = graph_editor::Library { entries: self.library.entries(), picture: &|index| self.library.small_picture(index) };
            profile::time("ui: graph", || editor.show(ctx, &mut self.project, &library));
            self.graph_editor = editor;
        }

        profile::time("ui: hotkeys", || self.global_hotkeys(ctx));

        // The document owns the image style; the display pipeline is told
        // about it when it changes. Sending it every frame would be harmless
        // but would lock a mutex the render thread reads, sixty times a second,
        // for nothing.
        let style = self.project.developed_style(&self.camera.camera);
        if style != self.published_style {
            self.published_style = style;
            self.orchestrator.set_style(style);
        }
        self.refresh_outline();
        // A GPU failure hands Solid back to the CPU: tell the renderer, once.
        if self.gpu_solid_submitted && !self.gpu_solid() {
            if let Some(error) = self.solid.error() {
                self.project.status = format!("Solid is drawing on the CPU: {error}");
            }
            self.submit();
        }
        // The UV editor's checker turned on, off or changed, where the
        // processor draws Solid.
        if self.cpu_checker().map(|c| c.0) != self.cpu_checker_submitted {
            self.submit();
        }
        // The render settings the viewport reads, changed from elsewhere:
        // its denoise switch undone, or set by a script.
        if Some(viewport_reads(self.project.render_settings())) != self.settings_submitted {
            self.submit();
        }

        // And the display pipeline, which the built-in transform is part of —
        // so choosing a different tone map goes through here too rather than
        // being read out of the style on the render thread.
        let display = self.project.display_pipeline();
        self.orchestrator.set_display(display);

        self.project.maybe_autosave();

        // The scene may have changed from the panels this frame.
        if self.project.generation() != self.submitted_generation {
            self.submitted_generation = self.project.generation();
            self.submit();
        }

        // A released pointer ends whatever interaction it was driving, for
        // every slider and field that does not say so itself. At the end of
        // the frame, so this frame's own commands still merge into it.
        if ctx.input(|i| i.pointer.any_released()) {
            self.project.end_interaction();
        }

        // The renderer runs continuously, so the UI must keep repainting to
        // show it converging. This is the one place a UI framework's "only
        // repaint on input" default is wrong for this application.
        //
        // The exception is a finished fast preview. That image cannot change
        // until something is edited, and repainting it sixty times a second
        // burns a core to display a static picture — in the one mode a person
        // chose *because* the machine was busy.
        // And while Help > Test this computer runs, which times the
        // processor and the graphics cards: the viewport's render would be
        // racing it for both.
        let suspended = self.viewport_paused
            || self.self_test.running()
            || (self.batch.is_running() && self.shading != orchestrator::Shading::Fast)
            || ctx.input(|i| i.viewport().minimized.unwrap_or(false));
        self.orchestrator.set_paused(suspended);
        // A final render begun: the viewport lets go of its Cycles session
        // and its denoiser on the graphics card, for the render's own.
        let rendering = self.batch.is_running();
        if rendering && !self.final_render_running {
            self.orchestrator.let_go();
        }
        self.final_render_running = rendering;
        // On the GPU a Solid frame is finished the moment it is drawn; on the
        // CPU, once the renderer has reached its sample cap. Waiting for the
        // cap in GPU mode — which never traces, so never reaches it — kept the
        // whole UI polling at 60 Hz over a picture that could not change.
        let settled = self.shading == orchestrator::Shading::Fast
            && (self.gpu_solid() || self.image.samples >= orchestrator::Shading::FAST_SAMPLE_CAP)
            && !self.interacting;
        if suspended || settled {
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
        } else {
            // Input still repaints immediately, and each picture the render
            // thread finishes wakes the window itself (`Orchestrator::
            // set_waker`), so this is only for what changes with neither -
            // Cycles saying what it prepares. Polled at 60 Hz, as it was,
            // a still view drew the window sixty times a second over a
            // picture that changed a few times, and each window of its own
            // open with it: the material graph's took 7-8 ms to draw each
            // time, on the processor and the graphics card Cycles was using.
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
        self.ui_capture.update(ctx);
    }

    /// A clean shutdown discards the journal (§4.5). Without this every exit
    /// looks like a crash, and the next launch offers to recover work that was
    /// never lost — which trains the user to dismiss the prompt that matters.
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.end_session();
        crash::finish();
        // Before the window is gone, so a client asking in the meantime is
        // pointed at a Tequila that will still be there to answer.
        if let Some(channel) = &mut self.channel {
            channel.retire();
        }
    }
}

impl TequilaApp {
    fn viewport(&mut self, ui: &mut egui::Ui) {
        let available = ui.available_size();
        let (area, response) = ui.allocate_exact_size(available, egui::Sense::click_and_drag());
        // The picture: all of the area, or with the render frame on, the
        // render's own shape inside it. Everything about the picture -
        // drawing, picking, the gizmos - works in `rect`; the controls laid
        // over the view stay where they always are, in `area`. Navigation
        // takes drags anywhere in the area.
        let rect = self.picture_rect(area);
        let size = (
            (rect.width().max(1.0) as usize).max(16),
            (rect.height().max(1.0) as usize).max(16),
        );
        // A window dragged to another screen, or a new text size, changes
        // the pixels behind the same points.
        let scale = render_scale(ui.ctx().native_pixels_per_point(), ui.ctx().pixels_per_point());
        let resized = size != self.viewport_size || scale != self.render_scale;
        self.viewport_size = size;
        self.render_scale = scale;
        self.viewport_rect = rect;

        // ---- Navigation (`TEQUILA_SPEC.md` §1.7) -----------------------
        let mut moved = resized;
        // Being drawn on, the view holds still, and its own tools and
        // handles wait: the pointer is the pen's (`sketch`).
        let drawn_on = self.sketch.on();
        let height = rect.height().max(1.0);
        let aspect = rect.width().max(1.0) / height;
        let modifiers = ui.input(|i| i.modifiers);

        // The gizmo is consulted first, and takes the drag when the cursor is
        // over a handle. Orbiting instead would make the gizmo unusable: every
        // attempt to move a part would spin the camera.
        // Label placement is consulted before the transform gizmo: while it
        // is armed the primary button belongs to it, and two things claiming
        // the same drag is how a gizmo becomes unusable.
        let mut pin_gizmo = std::mem::take(&mut self.pin_gizmo);
        let aiming_pin = !drawn_on && pin_gizmo.interact(
            ui,
            rect,
            &self.camera.camera,
            &mut self.project,
            &self.orchestrator,
            &response,
        );
        self.pin_gizmo = pin_gizmo;

        // Measuring takes clicks only, so the view can still be turned
        // between placing one end and the other.
        let mut measure = std::mem::take(&mut self.measure);
        let measuring = !drawn_on && measure.interact(
            ui,
            rect,
            &self.camera.camera,
            &mut self.project,
            &self.orchestrator,
            &response,
        );
        self.measure = measure;

        // Picking a focus point (the Camera tab's Pick focus) takes clicks
        // only, as measuring does. Armed, the gizmo takes nothing: a press
        // on a handle turns the view rather than moving the part.
        let picking_focus = self.focus_pick.armed();
        let blur_shown = self.view_mode == view_mode::ViewMode::Rendered;
        let focused = !drawn_on && self.focus_pick.interact(ui, rect, &mut self.camera, &mut self.project, &self.orchestrator, &response, &mut self.toasts, blur_shown);

        let mut label_gizmo = std::mem::take(&mut self.label_gizmo);
        let placing_label = !drawn_on && label_gizmo.interact(
            ui,
            rect,
            &self.camera.camera,
            &mut self.project,
            &self.orchestrator,
            &response,
        );
        self.label_gizmo = label_gizmo;
        let mut mapping_gizmo = std::mem::take(&mut self.mapping_gizmo);
        let placing_mapping = !drawn_on && mapping_gizmo.interact(ui, rect, &self.camera.camera, &mut self.project, &self.orchestrator, &response);
        self.mapping_gizmo = mapping_gizmo;
        let mut material_gizmo = std::mem::take(&mut self.material_gizmo);
        let placing_material = !drawn_on && material_gizmo.interact(ui, rect, &self.camera.camera, &mut self.project, &self.orchestrator, &response);
        self.material_gizmo = material_gizmo;

        let mut gizmo = std::mem::take(&mut self.gizmo);
        let taken = placing_label || placing_mapping || placing_material || aiming_pin || measuring || focused;
        // Hidden (Shift+G), the gizmo takes no drag either: a click where
        // a handle would be selects or turns the view, as anywhere else. A
        // drag under way as it was hidden is let finish.
        let gizmo_shown = self.show_gizmo || gizmo.is_dragging();
        let over_gizmo = taken
            || picking_focus
            || (gizmo_shown && !drawn_on && gizmo.interact(ui, rect, &self.camera.camera, &mut self.project, &response));
        let gizmo_dragging = taken || gizmo.is_dragging();
        self.gizmo = gizmo;

        // ---- A material being dragged in (§04 §3.1) ---------------------
        //
        // Handled before navigation, so a drag that started in the library is
        // never taken for an orbit. It suppresses navigation and picking for
        // this frame, but the frame is still drawn: a viewport that goes blank
        // the moment a material is picked up hides the very thing the drop is
        // being aimed at.
        let dropping = self.dragging.is_some();
        if dropping {
            self.material_drag(ui, rect, &response);
        }
        // From here on, whatever holds the view holds it the same way.
        let dropping = dropping || drawn_on;

        // ---- The axis legend (§2.2) --------------------------------------
        //
        // Consulted before picking and before navigation, for the same reason
        // the gizmo is: it sits on top of the image, so a click on it is a
        // click on it and not on whatever is behind.
        let over_legend = self.show_axis_legend
            && !drawn_on
            && response
                .hover_pos()
                .is_some_and(|at| axis_legend::contains(area, at));

        // ---- Picking (§4.1) ---------------------------------------------
        let presenting = self.presenting.is_some();
        if !dropping && !over_legend && response.clicked() && !over_gizmo && !presenting {
            // §5 binds pivot placement to Insert. Held down, a click puts the
            // pivot on the surface under the cursor rather than selecting —
            // which is what makes "rotate about *that* corner" a single
            // gesture instead of typing three numbers.
            if ui.input(|i| i.key_down(egui::Key::Insert)) {
                self.set_pivot_at(rect, response.interact_pointer_pos());
            } else {
                if !response.double_clicked() {
                    self.selected_before_click = self.project.selection.nodes().collect();
                }
                self.pick_at(ui.input(|i| i.modifiers), rect, response.interact_pointer_pos());
                if response.double_clicked() && !ui.input(|i| i.modifiers.any()) {
                    self.select_enclosing(rect, response.interact_pointer_pos());
                }
            }
        }

        // Which button orbits, pans and zooms is the person's choice
        // (`navigation`; Preferences › Navigation): KeyShot's unless they
        // chose another. The left button is the gizmo's and the axis
        // legend's first, whatever it does here.
        let scheme = self.prefs.navigation();

        // ---- A box (§4.1, `box_select`) ---------------------------------
        //
        // Shift and a left drag draws a box rather than turning the view,
        // unless the person's own navigation asks for a key with the left
        // button (`Scheme::leaves_to_box`). Begun, the drag is the box's
        // until the button is let go, whatever keys are let go first, and
        // Esc puts it away taking nothing.
        if self.box_drawing.is_none()
            && !dropping
            && !over_legend
            && !over_gizmo
            && !gizmo_dragging
            && !presenting
            && response.drag_started_by(egui::PointerButton::Primary)
            && scheme.leaves_to_box(navigation::Button::Left, &modifiers)
        {
            let from = ui.input(|i| i.pointer.press_origin()).or_else(|| response.interact_pointer_pos());
            if let Some(from) = from {
                self.box_drawing = Some(box_select::Drawing { from, to: from });
            }
        }
        if let Some(drawing) = &mut self.box_drawing {
            if let Some(to) = ui.input(|i| i.pointer.interact_pos()) {
                drawing.to = to;
            }
            let cancelled = ui.input_mut(|i| i.consume_key(i.modifiers, egui::Key::Escape));
            if cancelled {
                self.box_drawing = None;
            } else if !ui.input(|i| i.pointer.primary_down()) {
                let drawing = *drawing;
                self.box_drawing = None;
                profile::time("ui: box select", || self.select_in_box(drawing, rect, modifiers));
            }
        }

        for button in navigation::Button::ALL {
            if dropping || !response.dragged_by(button.pointer()) {
                continue;
            }
            if button == navigation::Button::Left && (over_legend || gizmo_dragging || self.box_drawing.is_some()) {
                continue;
            }
            match scheme.move_for(button, &modifiers) {
                Some(navigation::Move::Orbit) => {
                    let d = response.drag_delta() * self.prefs.orbit_speed;
                    self.camera.orbit((d.x, d.y), height);
                    moved = true;
                }
                Some(navigation::Move::Pan) => {
                    let d = response.drag_delta() * self.prefs.pan_speed;
                    self.camera.pan((d.x, d.y), height, aspect);
                    moved = true;
                }
                Some(navigation::Move::Zoom) => {
                    self.camera.dolly(response.drag_delta().y * self.prefs.zoom_speed);
                    moved = true;
                }
                None => {}
            }
        }

        // A trackpad's swipes and pinches (`orbit::Gestures`): a MacBook's
        // only way to pan and zoom.
        let mut gestures = if !dropping && response.hovered() && !self.label_gizmo.takes_scroll(modifiers) && !self.mapping_gizmo.takes_scroll(modifiers) && !self.material_gizmo.takes_scroll(modifiers) {
            ui.input(|i| orbit::Gestures::read(&i.events))
        } else {
            orbit::Gestures::default()
        };
        // The person's own speeds, zoom direction and what a swipe does
        // (Preferences › Navigation).
        gestures.tuned(&self.prefs);
        if gestures.moves() {
            if gestures.pan != egui::Vec2::ZERO {
                self.camera.pan((gestures.pan.x, gestures.pan.y), height, aspect);
            }
            if gestures.orbit != egui::Vec2::ZERO && !gizmo_dragging {
                self.camera.orbit((gestures.orbit.x, gestures.orbit.y), height);
            }
            if gestures.zoom != 0.0 {
                self.camera.zoom(gestures.zoom);
            }
            if gestures.focal_length != 0.0 {
                self.camera.change_focal_length(gestures.focal_length);
            }
            moved = true;
        }
        if !dropping && response.hovered() && !gestures.swiped {
            let scroll = ui.input(|i| i.raw_scroll_delta.y);
            // A label being placed takes Ctrl and Shift + scroll for its
            // size and turn.
            if scroll != 0.0 && !self.label_gizmo.takes_scroll(modifiers) && !self.mapping_gizmo.takes_scroll(modifiers) && !self.material_gizmo.takes_scroll(modifiers) {
                // Alt + scroll changes focal length rather than distance —
                // the binding from §1.7.
                if modifiers.alt {
                    self.camera.change_focal_length(scroll / orbit::POINTS_PER_NOTCH);
                } else {
                    self.camera.zoom(scroll / orbit::POINTS_PER_NOTCH * self.prefs.zoom_factor());
                }
                moved = true;
            }
        }

        // ---- A 3D mouse (`spacemouse`) ---------------------------------
        //
        // Whatever the pointer is doing: the other hand turns, pans and
        // zooms. A motion that comes to rest is one step to undo, as a drag
        // is.
        if !dropping {
            let dt = ui.input(|i| i.stable_dt);
            let project = &self.project;
            let step = self.spacemouse.frame(ui.ctx(), &mut self.camera, dt, aspect, || navigation_pivot(project));
            moved |= step.moved;
            if step.ended {
                self.project.end_interaction();
            }
            if let Some(action) = step.action {
                moved |= self.spacemouse_button(action);
            }
        }

        // §2.3's context menu. A right-click, not a right-drag: the drag is
        // already Alt+dolly, and a menu that appeared at the end of a dolly
        // would be a menu nobody asked for.
        if !dropping && response.secondary_clicked() {
            let at = response.interact_pointer_pos();
            self.context_target = at.and_then(|at| self.node_at(rect, at));
            // Right-clicking a part that is not selected selects it first.
            // Acting on something other than what was clicked is the way a
            // context menu loses people's trust.
            if let Some(node) = self.context_target {
                if !self.project.selection.contains(node) {
                    let mut selection = std::mem::take(&mut self.project.selection);
                    selection.click(
                        self.project.document(),
                        node,
                        tequila_scene::selection::SelectionMode::Replace,
                    );
                    self.project.selection = selection;
                }
            }
        }
        // egui's own menu, not a hand-rolled popup.
        //
        // The hand-rolled one had a bug that made a whole class of entries
        // unreachable. A submenu opens as its own area, so the "the click
        // landed outside the menu, dismiss it" test counted every click
        // *inside* a submenu as a click away and closed the lot before the
        // action could run. Everything under "Standard view" — Isometric
        // included — could be opened, hovered and clicked, and did nothing.
        // Nesting and dismissal are precisely the parts of a menu that have to
        // be right, and egui already has them.
        if !presenting && !drawn_on {
            response.context_menu(|ui| {
                ui.set_min_width(190.0);
                if self.context_target.is_some() {
                    self.part_context_items(ui);
                } else {
                    self.background_context_items(ui);
                }
            });
        }

        // The UV editor, open on a part: the face of it under the pointer
        // is lit on its layout. One ray a frame, and only then.
        if self.uv_editor.open {
            let pointed = self.uv_editor.shown_part().filter(|_| !response.dragged() && !presenting).and_then(|part| {
                let at = response.hover_pos()?;
                let ray = gizmo_ui::ray_through(&self.camera.camera, rect, at)?;
                let hit = self.orchestrator.pick(&ray)?;
                (self.project.mapping().node_of(hit.instance) == Some(part)).then(|| uv_editor::link::hover_of(&self.project, part, hit.primitive, hit.position)).flatten()
            });
            self.uv_editor.viewport_hover = pointed;
        }

        // A box being drawn moves nothing: the picture goes on settling
        // under it.
        let dragging = (response.dragged() && self.box_drawing.is_none() && !drawn_on) || gestures.moves() || ui.input(|i| i.raw_scroll_delta.y != 0.0 && !drawn_on);
        if dragging != self.interacting {
            self.interacting = dragging;
            moved = true;
        }
        if moved || dragging {
            self.readout.moved(std::time::Instant::now());
        }
        if moved {
            self.submit();
        }

        // ---- Draw -------------------------------------------------------
        if self.gpu_solid() {
            // A frame read back for P's Screenshot is drawn without the
            // selection's outline, which is the viewport's and not the
            // picture's; the frames on either side of it keep it.
            let capture = self.screenshot_waiting;
            let frame = solid_gpu::Frame {
                scene: self.project.scene(),
                camera: self.camera.camera,
                selected: if capture { Vec::new() } else { self.outlined.clone() },
                pixels_per_point: ui.ctx().pixels_per_point(),
                mode: self.view_mode.gpu().unwrap_or_default(),
                exposure: 2f32.powf(self.project.developed_style(&self.camera.camera).exposure),
                model_edges: self.show_model_edges && self.presenting.is_none(),
                checker: self.uv_editor.checker_frame(&self.project).filter(|_| self.presenting.is_none()),
                capture,
            };
            ui.painter().add(self.solid.paint(rect, frame));
            if capture {
                self.screenshot_drawn = true;
                ui.ctx().request_repaint();
            }
        } else if let Some(texture) = &self.texture {
            // The render buffer is smaller than the viewport while
            // interacting; stretching it is exactly the "upsampled for
            // display" step of §9.2.
            ui.painter().image(
                texture.id(),
                rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        }

        // The grid goes over the image and under the HUD: it is a measure of
        // the scene, so it belongs on the picture, but it must never sit on top
        // of the numbers.
        if self.camera_tab.show_grid {
            grid::draw(
                &ui.painter_at(rect),
                rect,
                &self.camera.camera,
                self.camera.target,
                self.camera.distance,
                self.project.document().units.shown(),
            );
        }

        // The composition guides: over the picture and the grid, under the
        // tools, in the render's own frame so they divide what the render
        // will hold. With the render frame off, that is where the render
        // falls in the view, which can run past its top and bottom. Never
        // while presenting, and never in a Screenshot, which is the picture
        // alone.
        if self.guides.visible() && self.presenting.is_none() {
            let frame = if self.show_render_frame {
                rect
            } else {
                composition::render_region(rect, self.render_aspect(), composition::Keeps::of(&self.camera.camera.projection))
            };
            composition::draw(&ui.painter_at(rect), frame, &self.guides);
        }

        // Above the image and the grid, below the HUD. Anything painted before
        // the image is painted *under* it: egui draws in call order within a
        // layer, and the image covers the whole viewport.
        // A presentation shows the product and nothing of the tools.
        let presenting = self.presenting.is_some();
        if !presenting && !drawn_on {
            cutaway_panel::draw_outlines(ui, rect, &self.camera.camera, &self.project);
            self.draw_light_outlines(ui, rect);
            self.measure.draw(ui, rect, &self.camera.camera, &self.project);
            // Not over the material's handles while they are out: the part's
            // own take no drag then, and two sets in one place read as one.
            if (self.show_gizmo || self.gizmo.is_dragging()) && self.material_gizmo.armed().is_none() {
                self.gizmo.draw(ui, rect, &self.camera.camera);
            }
            self.label_gizmo.draw(ui, rect, &self.camera.camera, &self.project);
            self.mapping_gizmo.draw(ui, rect, &self.camera.camera, &self.project);
            self.material_gizmo.draw(ui, rect, &self.camera.camera, &self.project);
            self.pin_gizmo.draw(ui, rect, &self.project);
            self.focus_pick.draw(ui, rect, &self.camera.camera);
            if let Some(drawing) = self.box_drawing {
                let modifiers = ui.input(|i| i.modifiers);
                let groups = modifiers.alt || self.project.selection.level() == tequila_scene::selection::SelectionLevel::Object;
                drawing.draw(&ui.painter_at(rect), modifiers.command, groups);
            }
            // What the UV editor points at, lit on the part; what the part
            // itself or another part hides found again only when that or
            // the view changes.
            if let Some(hint) = self.uv_editor.viewport_hint() {
                let key = hint.sight_key(self.project.rebuilds(), &self.camera.camera, rect);
                if self.uv_link_seen.as_ref().map(|(k, _)| *k) != Some(key) {
                    let (picker, mapping) = (self.orchestrator.picker(), self.project.mapping());
                    let sight = uv_editor::link::sight(&self.project, &self.camera.camera, rect, hint, |ray| picker.as_ref()?.pick(ray).map(|h| (mapping.node_of(h.instance), h.primitive, h.t)));
                    // Not kept until there is geometry to look through.
                    if picker.is_some() {
                        self.uv_link_seen = Some((key, sight.clone()));
                    }
                    uv_editor::link::draw(ui, rect, &self.camera.camera, &self.project, hint, &sight);
                } else if let Some((_, sight)) = &self.uv_link_seen {
                    uv_editor::link::draw(ui, rect, &self.camera.camera, &self.project, hint, sight);
                }
            }
        }

        if rect != area {
            render_frame::draw(ui.painter(), area, rect);
        }

        if self.show_axis_legend && !drawn_on {
            if let Some(view) = axis_legend::show(ui, area, &self.camera.camera, Vec3::Y) {
                self.camera.set_standard_view(view);
                self.submit();
            }
        }

        if drawn_on {
            self.sketch_frame(ui, area, rect, &response);
        } else if !presenting {
            self.viewport_overlays(ui, area);
            self.size_chip(ui, area);
            if self.show_hud {
                self.hud(ui, area);
            }
        }

        let mut toasts = std::mem::take(&mut self.toasts);
        toasts.show(ui.ctx(), area);
        if let Some(toast::Action::Reveal(path)) = toasts.take_action() {
            library_tab::reveal(&path.to_string_lossy());
        }
        self.toasts = toasts;
    }

    /// Where the picture goes in the viewport's `area`: all of it, or with
    /// the render frame on, the render's shape inside it. Not while
    /// presenting, which is the product full screen and not a render.
    fn picture_rect(&self, area: egui::Rect) -> egui::Rect {
        let settings = self.project.render_settings();
        if !self.show_render_frame || self.presenting.is_some() {
            return area;
        }
        render_frame::fit(area, settings.width, settings.height)
    }

    /// The node under a viewport point, or `None` for empty space.
    fn node_at(&self, rect: egui::Rect, at: egui::Pos2) -> Option<tequila_scene::tree::NodeId> {
        let ray = gizmo_ui::ray_through(&self.camera.camera, rect, at)?;
        let hit = self.orchestrator.pick(&ray)?;
        self.project.mapping().node_of(hit.instance)
    }

    /// The entries for a right-click on geometry.
    fn part_context_items(&mut self, ui: &mut egui::Ui) {
        let selected: Vec<tequila_scene::tree::NodeId> = self.project.selection.nodes().collect();
        let name = self
            .context_target
            .and_then(|n| self.project.document().tree.get(n))
            .map(|n| n.name.clone())
            .unwrap_or_default();
        ui.label(egui::RichText::new(name).strong());
        ui.separator();

        // Split leads, because it is what somebody is hunting for when a
        // model that should be three parts arrived as one, and the viewport is
        // where they noticed.
        let parts = self.split_count(self.context_target);
        if parts > 1 {
            if ui
                .button(format!("Split into {parts} parts"))
                .on_hover_text(
                    "Separate the mesh into its disconnected shells, so each can \
                     take its own material.",
                )
                .clicked()
            {
                if let Some(node) = self.context_target {
                    let name = self
                        .project
                        .document()
                        .tree
                        .get(node)
                        .map(|n| n.name.clone())
                        .unwrap_or_default();
                    match self.project.apply(Command::SplitIntoParts { node }) {
                        Ok(_) => {
                            self.toasts
                                .info(format!("Split `{name}` into {parts} parts"));
                            // Select the new children, so the next thing a
                            // person does — assign a material to one — starts
                            // from the parts rather than from nothing.
                            let children = self
                                .project
                                .document()
                                .tree
                                .get(node)
                                .map(|n| n.children.clone())
                                .unwrap_or_default();
                            let mut selection = std::mem::take(&mut self.project.selection);
                            selection.select_many(
                                children,
                                tequila_scene::selection::SelectionMode::Replace,
                            );
                            self.project.selection = selection;
                        }
                        Err(error) => self.toasts.warn(error.to_string()),
                    }
                }
                ui.close_menu();
            }
            ui.separator();
        }

        // Edit, Copy and Paste material, and Unlink (`part_material`): the
        // Scene tree's menu has the same.
        if let Some(node) = self.context_target {
            let offer = self.material_offer();
            if let Some(action) = part_material::menu_items(ui, self.project.document(), &self.project.selection, &offer, node) {
                self.part_material(action);
                ui.close_menu();
            }
            ui.separator();
        }

        // The group it is in: a CAD body that came as a piece per face
        // colour, or a sub-assembly, to take a material or a move as one.
        let document = self.project.document();
        let group = self.context_target.and_then(|n| document.tree.get(n)).and_then(|n| n.parent);
        if let Some((group, group_name)) = group.and_then(|g| document.tree.get(g).map(|n| (g, n.name.clone()))) {
            if ui
                .button(format!("Select `{group_name}`"))
                .on_hover_text("The group this part is in, so a material or a move takes all of it. Double-clicking the part does the same.")
                .clicked()
            {
                self.project.selection.select_many([group], SelectionMode::Replace);
                ui.close_menu();
            }
        }

        if ui.button("Frame selection").clicked() {
            self.frame(false);
            ui.close_menu();
        }
        if ui
            .button("Select similar")
            .on_hover_text("Every part sharing this material")
            .clicked()
        {
            if let Some(node) = self.context_target {
                let material = self
                    .project
                    .document()
                    .tree
                    .get(node)
                    .and_then(|n| n.material);
                if let Some(material) = material {
                    let users =
                        tequila_scene::selection::users_of(self.project.document(), material);
                    let mut selection = std::mem::take(&mut self.project.selection);
                    selection.select_many(users, tequila_scene::selection::SelectionMode::Replace);
                    self.project.selection = selection;
                }
            }
            ui.close_menu();
        }
        ui.separator();
        if ui.button("Hide").on_hover_text(self.key_text(shortcuts::Action::HideSelection)).clicked() {
            self.hide_selection();
            ui.close_menu();
        }
        if ui.button("Isolate").on_hover_text(self.key_text(shortcuts::Action::Isolate)).clicked() {
            self.isolate_selection();
            ui.close_menu();
        }
        if ui.button("Unhide all").on_hover_text("Alt+H").clicked() {
            self.unhide_all();
            ui.close_menu();
        }
        ui.separator();
        ui.menu_button("Standard view", |ui| {
            for view in StandardView::ALL {
                if ui.button(view.label()).clicked() {
                    self.camera.set_standard_view(view);
                    self.submit();
                    ui.close_menu();
                }
            }
        });
        if ui.button("Rename…").clicked() {
            // The tree owns renaming, so this takes the person to it rather
            // than growing a second in-place editor that would drift from the
            // first.
            self.project_tab = ProjectTab::Scene;
            self.show_project = true;
            self.toasts.info("Press F2 in the Scene tree to rename");
            ui.close_menu();
        }
        if ui.button("Set pivot here").clicked() {
            self.toasts
                .info("Hold Insert and click the model to place a pivot");
            ui.close_menu();
        }
        ui.separator();
        if ui.button("Duplicate").on_hover_text(self.key_text(shortcuts::Action::Duplicate)).clicked() {
            self.duplicate_selection();
            ui.close_menu();
        }
        ui.menu_button("Pattern", |ui| pattern_panel::menu_items(ui, &mut self.project));
        let count = selected.len();
        if ui
            .button(if count > 1 {
                format!("Delete {count} parts")
            } else {
                "Delete".to_string()
            })
            .clicked()
        {
            if !selected.is_empty() {
                let _ = self.project.apply(Command::DeleteNodes { nodes: selected });
            }
            ui.close_menu();
        }
    }

    /// Edit › Duplicate (Ctrl+D): the selection copied in place, each copy
    /// sharing its original's mesh and material (`tequila_scene::duplicate`),
    /// in one step to undo, and selected, so the gizmo moves the copies off
    /// the originals.
    fn duplicate_selection(&mut self) {
        let nodes: Vec<tequila_scene::tree::NodeId> = self.project.selection.nodes().collect();
        let Some((payload, copies)) = tequila_scene::duplicate::payload(self.project.document(), &nodes) else {
            return;
        };
        match self.project.apply(Command::Import { payload: Box::new(payload) }) {
            Ok(()) => {
                self.project.selection.select_many(copies.clone(), tequila_scene::selection::SelectionMode::Replace);
                self.project.status = if copies.len() == 1 { "Duplicated: the copy is selected".to_string() } else { format!("Duplicated {}: the copies are selected", copies.len()) };
            }
            Err(error) => self.project.status = format!("Could not duplicate: {error}"),
        }
    }

    /// And for a right-click on empty space.
    fn background_context_items(&mut self, ui: &mut egui::Ui) {
        if ui.button("Frame all").on_hover_text(self.key_text(shortcuts::Action::FrameAll)).clicked() {
            self.frame(true);
            ui.close_menu();
        }
        if ui.button("Deselect all").on_hover_text(self.key_text(shortcuts::Action::DeselectAll)).clicked() {
            self.project.selection.clear();
            ui.close_menu();
        }
        ui.separator();
        ui.menu_button("Standard view", |ui| {
            for view in StandardView::ALL {
                if ui.button(view.label()).clicked() {
                    self.camera.set_standard_view(view);
                    self.submit();
                    ui.close_menu();
                }
            }
        });
        ui.separator();
        if ui.button("Environment…").clicked() {
            self.project_tab = ProjectTab::Environment;
            self.show_project = true;
            ui.close_menu();
        }
        if ui.button("Camera…").clicked() {
            self.project_tab = ProjectTab::Camera;
            self.show_project = true;
            ui.close_menu();
        }
        if ui.button("Render…").clicked() {
            self.render_window.open = true;
            ui.close_menu();
        }
    }

    /// How many shells the node's mesh is made of, or 0 when it is not a part.
    fn split_count(&self, node: Option<tequila_scene::tree::NodeId>) -> usize {
        let Some(node) = node else { return 0 };
        let document = self.project.document();
        let Some(node) = document.tree.get(node) else {
            return 0;
        };
        let tequila_scene::tree::NodeKind::Part { mesh } = node.kind else {
            return 0;
        };
        document.geometry.get(mesh).map(scene_tab::pieces).unwrap_or(0)
    }

    /// §3's scene units, and the two ways of changing them.
    ///
    /// Lengths are stored in metres whatever the unit, which is how they are
    /// shown and typed. Changing it asks a question, because the two answers
    /// are not a preference: one leaves the scene alone and the other
    /// rescales it, and picking the wrong one silently ruins either how the
    /// numbers read or the size of the model. So the control asks it in
    /// words, with the size the model comes out at under each answer, rather
    /// than offering the mode names, which mean nothing until you already
    /// know the answer.
    fn units_panel(&mut self, ui: &mut egui::Ui) {
        use tequila_core::units::LengthUnit;
        use tequila_scene::units::{ConversionMode, ConversionPlan};

        let units = self.project.document().units;
        let current = units.unit;
        let mut chosen = current;

        crate::field::row(ui, "Lengths in", |ui| {
            let shown = if current == LengthUnit::Unspecified { "Not chosen" } else { unit_label(current) };
            crate::field::combo(ui, "scene-units", shown, |ui| {
                for candidate in [
                    LengthUnit::Millimetre,
                    LengthUnit::Centimetre,
                    LengthUnit::Metre,
                    LengthUnit::Inch,
                    LengthUnit::Foot,
                ] {
                    ui.selectable_value(&mut chosen, candidate, unit_label(candidate));
                }
            });
        });
        if current == LengthUnit::Unspecified {
            theme::note(
                ui,
                "No unit chosen yet, so lengths show in metres. Sizes are real either way: materials, lights and \
                 focus are physical whatever the unit.",
            );
        }

        if chosen != current {
            self.pending_unit = Some(chosen);
        }

        let Some(wanted) = self.pending_unit else {
            return;
        };
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new(format!(
                "Changing to {}. Which is true?",
                unit_label(wanted)
            ))
            .strong(),
        );
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);

        // The model's size now, and what reading its numbers in the new unit
        // would make it: the right answer is the one that reads as the right
        // size.
        let bounds = tequila_scene::snapshot::visible_bounds(self.project.document());
        let size = (!bounds.is_empty()).then(|| bounds.max - bounds.min);
        let rescale = ConversionPlan::compute(units, wanted, ConversionMode::ScaleScene).geometry_scale as f32;
        let unit = unit_label(wanted).to_lowercase();
        let outcome = |ui: &mut egui::Ui, text: String| {
            ui.label(egui::RichText::new(text).small().color(theme::dim()));
        };

        // Asked as the two things a person actually knows, rather than as
        // "Keep Scene Size" and "Scale Scene" — mode names that describe the
        // mechanism and tell you nothing about which one you want.
        let mut picked = None;
        if ui
            .button("The model is the right size")
            .on_hover_text(format!(
                "Nothing in the scene changes. Lengths are shown and typed in {unit}."
            ))
            .clicked()
        {
            picked = Some(ConversionMode::KeepSceneSize);
        }
        if let Some(size) = size {
            outcome(ui, format!("Stays {}", model_units::real_size(size)));
        }
        if ui
            .button(format!("The model is the wrong size: its numbers are {unit}"))
            .on_hover_text(
                "It came in at the wrong unit. Its numbers stay as they read and \
                 are taken as the new unit, so the scene is rescaled, with its \
                 lights and cameras, and the shot looks as it did. Materials keep \
                 their real sizes, so their patterns come out right on it.",
            )
            .clicked()
        {
            picked = Some(ConversionMode::ScaleScene);
        }
        if let Some(size) = size {
            outcome(ui, format!("Becomes {}", model_units::real_size(size * rescale)));
        }
        if let Some(mode) = picked {
            if self.project.apply(Command::SetUnits { unit: wanted, mode }).is_ok() {
                if mode == ConversionMode::ScaleScene {
                    // The cameras moved with the scene. The view goes with
                    // them, or the next frame writes the old one back.
                    self.camera.adopt(self.project.camera());
                    self.submit();
                    self.toasts.info(format!("Rescaled the scene, read in {unit}"));
                } else {
                    self.toasts.info(format!("Lengths are shown in {unit}"));
                }
            }
            self.pending_unit = None;
        }
        if ui.small_button("Cancel").clicked() {
            self.pending_unit = None;
        }
    }

    /// §6.1's Frame selection / Frame all.
    fn frame(&mut self, everything: bool) {
        let bounds = framing_bounds(&self.project, everything);
        if bounds.is_empty() {
            self.toasts.warn("Nothing to frame");
            return;
        }
        let radius = (bounds.diagonal().length() * 0.5).max(1e-3);
        let aspect = self.aspect();
        let framed = orbit::OrbitCamera::framing(bounds.center(), radius, aspect);
        // Keep the direction the user is looking from and take only the
        // distance and the target. Reframing that also spun the camera back to
        // a default three-quarter view would undo the shot they had set up.
        self.camera.frame_at(framed.target, framed.distance);
        self.submit();
    }

    /// A 3D mouse's button: fit the view, or step through the Studios -
    /// through the saved cameras when there are none. True when the view
    /// moved.
    fn spacemouse_button(&mut self, action: spacemouse::navigate::ButtonAction) -> bool {
        use spacemouse::navigate::ButtonAction;
        let step = match action {
            ButtonAction::Nothing => return false,
            ButtonAction::FitView => {
                self.frame(false);
                return true;
            }
            ButtonAction::NextStudio => 1,
            ButtonAction::PreviousStudio => -1,
        };
        let document = self.project.document();
        let studios = document.studios.len();
        if studios > 0 {
            let index = match self.spacemouse_studio.filter(|&i| i < studios) {
                Some(last) => (last as isize + step).rem_euclid(studios as isize) as usize,
                None if step > 0 => 0,
                None => studios - 1,
            };
            if self.project.apply(Command::ApplyStudio { index }).is_ok() {
                self.spacemouse_studio = Some(index);
                self.project.status = format!("Applied {}", self.project.document().studios[index].name);
                self.camera.adopt(self.project.camera());
                return true;
            }
            return false;
        }
        let cameras = document.cameras.len();
        if cameras > 1 {
            let index = (document.cameras.active_index() as isize + step).rem_euclid(cameras as isize) as usize;
            if self.project.apply(Command::SelectCamera { index }).is_ok() {
                self.camera.adopt(self.project.camera());
                self.project.status = format!("Camera: {}", self.project.camera().name);
                return true;
            }
        } else {
            self.toasts.info("No Snapshots or other cameras to step through");
        }
        false
    }

    /// §6.2's `E` / `C` / `B` background bindings.
    fn set_background(&mut self, mode: tequila_scene::document::BackgroundMode) {
        use tequila_scene::command::{EnvParam, EnvValue, EnvironmentParameter};
        if self.project.document().environment.background == mode {
            return;
        }
        let _ = self.project.apply(Command::SetEnvironmentParameter {
            parameter: EnvironmentParameter::new(EnvParam::Background, EnvValue::Mode(mode)),
        });
        self.toasts.info(format!("Background: {}", mode.label()));
    }

    fn hide_selection(&mut self) {
        let states: Vec<_> = self
            .project
            .selection
            .nodes()
            .flat_map(|n| self.project.document().tree.descendants_and_self(n))
            .map(|n| (n, false))
            .collect();
        if states.is_empty() {
            return;
        }
        let count = states.len();
        let _ = self.project.apply(Command::SetVisibility { states });
        self.project.selection.clear();
        self.toasts.info(format!(
            "Hid {count} part{}",
            if count == 1 { "" } else { "s" }
        ));
    }

    /// Show the selection and hide everything else — one command, so one undo
    /// step (which is why `SetVisibility` takes a flag per node).
    fn isolate_selection(&mut self) {
        let keep: std::collections::BTreeSet<_> = self
            .project
            .selection
            .nodes()
            .flat_map(|n| self.project.document().tree.descendants_and_self(n))
            .collect();
        if keep.is_empty() {
            self.toasts.warn("Select something to isolate");
            return;
        }
        // Ancestors of a kept node stay visible too, or isolating a part
        // inside a group hides the group and with it the part.
        let document = self.project.document();
        let states: Vec<_> = document
            .tree
            .iter()
            .map(|node| {
                let visible = keep.contains(&node.id)
                    || document
                        .tree
                        .descendants_and_self(node.id)
                        .iter()
                        .any(|d| keep.contains(d));
                (node.id, visible)
            })
            .collect();
        let hidden = states.iter().filter(|(_, v)| !*v).count();
        let _ = self.project.apply(Command::SetVisibility { states });
        self.toasts.info(format!("Isolated — {hidden} hidden"));
    }

    fn unhide_all(&mut self) {
        let states: Vec<_> = self
            .project
            .document()
            .tree
            .iter()
            .filter(|n| !n.visible)
            .map(|n| (n.id, true))
            .collect();
        if states.is_empty() {
            self.toasts.info("Nothing is hidden");
            return;
        }
        let count = states.len();
        let _ = self.project.apply(Command::SetVisibility { states });
        self.toasts.info(format!("Unhid {count}"));
    }

    /// Select what is under the cursor, through the same BVH the renderer
    /// traced (§4.1's viewport-to-tree synchronization).
    /// The library browser, and what the user does with it.
    fn library_panel(&mut self, ui: &mut egui::Ui) {
        // Which library materials are already in the document, for §9's
        // "used in this project" shelf.
        let in_project: std::collections::BTreeSet<String> = self
            .project
            .document()
            .materials
            .iter()
            .map(|(_, d)| d.name.clone())
            .collect();

        // A preset saved into the folder from outside shows up by itself.
        self.library.watch();
        let selected = self.selected_material().map(|(_, s)| s);
        if let Some(action) = self.library.show(ui, &in_project, selected.as_ref()) {
            self.library_action(action);
        }
    }

    /// Hover preview and drop for a material dragged over the viewport
    /// (§04 §3.1).
    ///
    /// The label is computed from the same planner the drop uses, so it cannot
    /// promise something the drop will not do — two code paths would eventually
    /// disagree, and a label that lies is worse than no label.
    fn material_drag(&mut self, ui: &mut egui::Ui, rect: egui::Rect, response: &egui::Response) {
        use tequila_scene::apply::{plan_drop_in, DropModifiers};

        let Some(entry) = self.dragging.clone() else {
            return;
        };
        let pointer = ui
            .input(|i| i.pointer.hover_pos())
            .or_else(|| response.interact_pointer_pos());
        let keys = ui.input(|i| i.modifiers);
        let modifiers = DropModifiers {
            alt: keys.alt,
            shift: keys.shift,
            ctrl: keys.command,
        };

        let mut plan = None;
        self.drag_highlight.clear();
        if let Some(at) = pointer.filter(|p| rect.contains(*p)) {
            if let Some(ray) = gizmo_ui::ray_through(&self.camera.camera, rect, at) {
                if let Some(hit) = self.orchestrator.pick(&ray) {
                    if let Some(node) = self.project.mapping().node_of(hit.instance) {
                        let selected: Vec<_> = self.project.selection.nodes().collect();
                        plan = plan_drop_in(self.project.document(), node, modifiers, &selected);
                        // Everything the drop would touch, not just the part
                        // under the cursor: with Shift or Ctrl held that is a
                        // whole group or every part sharing a material, and
                        // the label says so in words while this says it in the
                        // picture.
                        if let Some(plan) = &plan {
                            self.drag_highlight = plan
                                .affected
                                .iter()
                                .flat_map(|n| self.project.document().tree.descendants_and_self(*n))
                                .filter_map(|n| self.project.mapping().instance_of(n))
                                .map(|i| i.0)
                                .collect();
                        }
                    }
                }
            }

            // The floating label: what the drop will affect, updating live with
            // the modifiers.
            let text = match &plan {
                Some(plan) => format!("{}\n{}", entry.name, plan.description),
                None => format!("{}\nDrop on a part to apply", entry.name),
            };
            egui::show_tooltip_at(
                ui.ctx(),
                ui.layer_id(),
                egui::Id::new("material_drop"),
                at + egui::vec2(18.0, 18.0),
                |ui| {
                    ui.label(text);
                    ui.label(
                        egui::RichText::new(format!(
                            "Shift: whole group · {}: same material · {}: this part only, unlinked",
                            theme::keys("Ctrl"),
                            theme::keys("Alt"),
                        ))
                        .small()
                        .weak(),
                    );
                },
            );
        }

        // Releasing anywhere ends the drag; releasing over a part applies it.
        if ui.input(|i| i.pointer.any_released()) {
            self.dragging = None;
            if let Some(plan) = plan {
                self.apply_library_material(&entry, &plan.affected, plan.unlink);
            }
        }
    }

    /// Assign a library material, as one undo step (§3.1 step 5).
    fn apply_library_material(
        &mut self,
        entry: &tequila_format::library::LibraryEntry,
        nodes: &[tequila_scene::tree::NodeId],
        unlink: bool,
    ) {
        if nodes.is_empty() {
            return;
        }

        // The recipe every way in shares (`library::apply_commands`): an
        // existing instance of the same library material is reused rather
        // than a second copy added - otherwise dropping "ABS White" on five
        // parts leaves five identical materials in the project, and editing
        // one changes a fifth of what the user expects (§8.2).
        for command in tequila_format::library::apply_commands(entry, self.project.document(), nodes, unlink) {
            if self.project.apply(command).is_err() {
                return;
            }
        }
        self.project.end_interaction();
        self.library.note_used(&entry.name);

        // §3.1 step 4: select what was affected, so the Material tab shows the
        // new material immediately.
        self.project.selection.select_many(
            nodes.iter().copied(),
            tequila_scene::selection::SelectionMode::Replace,
        );
    }


    /// Double-click: the group around what was clicked - a CAD body that
    /// came as a piece per face colour, a sub-assembly - so a material or a
    /// move takes all of it; double-clicked again, the group around that.
    fn select_enclosing(&mut self, rect: egui::Rect, at: Option<egui::Pos2>) {
        let Some(node) = at.and_then(|at| self.node_at(rect, at)) else {
            return;
        };
        if let Some(group) = enclosing_group(self.project.document(), node, &self.selected_before_click) {
            self.project.selection.select_many([group], SelectionMode::Replace);
        }
    }

    /// What a box drawn over the view takes (`box_select`), joined to the
    /// selection or taken from it with the keys a click uses: Shift adds,
    /// Ctrl+Shift takes away, and Alt (or the Object level) takes whole
    /// groups - a window a group wholly inside, a crossing any group it
    /// touches. At the Material level each part taken brings the parts
    /// sharing its material, as a click does. Hidden and locked parts are
    /// not taken. Selecting is not a step to undo, a box no more than a
    /// click.
    fn select_in_box(&mut self, drawing: box_select::Drawing, rect: egui::Rect, modifiers: egui::Modifiers) {
        use tequila_scene::selection::{resolve, top_level_ancestor, SelectionLevel};
        use tequila_scene::tree::NodeId;
        let kind = drawing.kind();
        let window = kind == box_select::Kind::Window;
        // Only what is in the picture: with the render frame on, the view
        // around it shows nothing to take.
        let on_screen = drawing.rect().intersect(rect);
        if !on_screen.is_positive() {
            return;
        }
        let Some(reach) = box_select::Reach::new(&self.camera.camera, rect, on_screen) else {
            self.project.status = "A 360° camera's view has no edges to draw a box between".into();
            return;
        };
        let Some(picker) = self.orchestrator.picker() else {
            return;
        };
        let level = if modifiers.alt { SelectionLevel::Object } else { self.project.selection.level() };
        let chosen: Vec<NodeId> = {
            let scene = picker.scene();
            let document = self.project.document();
            let mapping = self.project.mapping();
            // The parts on screen: not a light's stand-in, not a part's
            // fibres (the part itself is judged), not one hidden or locked.
            let mut nodes = Vec::new();
            let mut parts = Vec::new();
            for instance in &scene.instances {
                let Some(node) = mapping.node_of(instance.id) else {
                    continue;
                };
                if mapping.is_grown(instance.id) || !document.tree.is_effectively_visible(node) || document.tree.is_effectively_locked(node) {
                    continue;
                }
                let mesh = scene.mesh(instance.mesh);
                nodes.push(node);
                parts.push(box_select::Part { positions: &mesh.positions, indices: &mesh.indices, bounds: mesh.bounds(), to_world: &instance.transform.matrix });
            }
            let taken = reach.taken(kind, &parts);
            // A window takes a part, or a group, only when all of it is
            // inside; a crossing when any of it is touched.
            let gather = |into: &mut std::collections::BTreeMap<NodeId, bool>, id: NodeId, took: bool| {
                let all = into.entry(id).or_insert(window);
                *all = if window { *all && took } else { *all || took };
            };
            let mut by_part = std::collections::BTreeMap::new();
            for (node, took) in nodes.iter().zip(taken) {
                gather(&mut by_part, *node, took);
            }
            match level {
                SelectionLevel::Object => {
                    let mut by_group = std::collections::BTreeMap::new();
                    for (node, took) in &by_part {
                        gather(&mut by_group, top_level_ancestor(document, *node), *took);
                    }
                    by_group.into_iter().filter(|(_, took)| *took).map(|(group, _)| group).collect()
                }
                SelectionLevel::Material => {
                    let mut out = std::collections::BTreeSet::new();
                    for (node, _) in by_part.iter().filter(|(_, took)| **took) {
                        out.extend(resolve(document, SelectionLevel::Material, *node));
                    }
                    out.into_iter().collect()
                }
                SelectionLevel::Part | SelectionLevel::Face => by_part.into_iter().filter(|(_, took)| *took).map(|(part, _)| part).collect(),
            }
        };
        if chosen.is_empty() {
            self.project.status = if window {
                "Nothing was wholly inside the box. Drawn right to left, a box takes whatever it touches".into()
            } else {
                "The box touched nothing".into()
            };
            return;
        }
        let remove = modifiers.command;
        let count = chosen.len();
        self.project.selection.select_many(chosen, if remove { SelectionMode::Remove } else { SelectionMode::Add });
        let what = match (level, count) {
            (SelectionLevel::Object, 1) => "1 group".to_string(),
            (SelectionLevel::Object, n) => format!("{n} groups"),
            (_, 1) => "1 part".to_string(),
            (_, n) => format!("{n} parts"),
        };
        self.project.status = match (window, remove) {
            (true, false) => format!("Selected {what} wholly inside the box"),
            (false, false) => format!("Selected {what} the box touched"),
            (true, true) => format!("Took {what} wholly inside the box out of the selection"),
            (false, true) => format!("Took {what} the box touched out of the selection"),
        };
    }

    fn pick_at(&mut self, modifiers: egui::Modifiers, rect: egui::Rect, at: Option<egui::Pos2>) {
        let Some(at) = at else { return };
        let Some(ray) = gizmo_ui::ray_through(&self.camera.camera, rect, at) else {
            return;
        };
        let mode = if modifiers.shift && modifiers.command {
            SelectionMode::Remove
        } else if modifiers.shift {
            SelectionMode::Add
        } else {
            SelectionMode::Replace
        };
        // §4.1's modifier bindings for the *level*, which are separate from
        // the ones that combine with the existing selection.
        let level = if modifiers.alt {
            Some(tequila_scene::selection::SelectionLevel::Object)
        } else if modifiers.command && !modifiers.shift {
            Some(tequila_scene::selection::SelectionLevel::Material)
        } else {
            None
        };
        let restore = self.project.selection.level();
        if let Some(level) = level {
            self.project.selection.set_level(level);
        }

        match self.orchestrator.pick(&ray).and_then(|hit| clicked_part(self.project.mapping(), &hit)) {
            Some((node, primitive)) => {
                let mut selection = std::mem::take(&mut self.project.selection);
                if selection.level() == tequila_scene::selection::SelectionLevel::Face {
                    selection.click_face(node, primitive, mode);
                } else {
                    selection.click(self.project.document(), node, mode);
                }
                self.project.selection = selection;
            }
            // Clicking empty space deselects, which is what every DCC does and
            // what makes "click away to finish" work. Empty space is
            // whatever is not a part: the background, and the floor - which
            // in Material Preview and Rendered is a surface the click meets,
            // and which is where most clicks around a product land.
            None if mode == SelectionMode::Replace => self.project.selection.clear(),
            None => {}
        }

        if level.is_some() {
            self.project.selection.set_level(restore);
        }
    }

    /// Add a label to a part and arm its placement. Capture runs only.
    ///
    /// Not a feature: the only way a label reaches a scene in normal use is
    /// through the file dialog in the Labels panel, and a screenshot run
    /// cannot open one. Gated on TEQUILA_UI_CAPTURE like the rest of the
    /// capture facility.
    fn add_capture_label(&mut self, part: tequila_scene::tree::NodeId, artwork: std::path::PathBuf) {
        let Some(material) = self
            .project
            .document()
            .tree
            .get(part)
            .and_then(|node| node.material)
        else {
            return;
        };
        if self
            .project
            .apply(Command::AddDecal {
                material,
                source: tequila_scene::textures::TextureSource::new(
                    artwork,
                    tequila_texture::texture::MapRole::Color,
                ),
                name: "Logo".into(),
            })
            .is_err()
        {
            return;
        }
        // Switched to projected placement, which is what the "Project flat"
        // button does: the demo part has UV coordinates, so a label added to
        // it keeps them, and a capture of the placement mode would show no
        // frame because a UV label has none to show.
        if let Some(fit) = tequila_scene::decal_fit::fit_projected(self.project.document(), material)
        {
            let mut decals = self
                .project
                .document()
                .materials
                .get(material)
                .map(|m| m.graph.decals.clone())
                .unwrap_or_default();
            if let Some(decal) = decals.first_mut() {
                decal.mapping = fit;
                let _ = self.project.apply(Command::SetDecals { material, decals });
            }
        }
        self.label_gizmo
            .arm(label_gizmo::Target { material, index: 0 });
    }

    /// Put the active node's pivot on the surface under the cursor (§5).
    ///
    /// Stored in the node's own local space, so it travels with the part; a
    /// world-space pivot would be left behind the first time the part moved.
    fn set_pivot_at(&mut self, rect: egui::Rect, at: Option<egui::Pos2>) {
        let Some(node) = self.project.selection.active() else {
            self.project.status =
                "Select a part first, then Insert-click to place its pivot".into();
            return;
        };
        let Some(at) = at else { return };
        let Some(ray) = gizmo_ui::ray_through(&self.camera.camera, rect, at) else {
            return;
        };
        let Some(hit) = self.orchestrator.pick(&ray) else {
            self.project.status = "Insert-click on the model to place a pivot".into();
            return;
        };

        let local = self
            .project
            .document()
            .tree
            .world_transform(node)
            .inverted()
            .point(hit.position);
        if self
            .project
            .apply(Command::set_pivot(node, Some(local)))
            .is_ok()
        {
            self.gizmo.pivot_mode = PivotMode::Custom;
            self.project.status = "Pivot placed".into();
        }
    }

    /// The real-time view HUD.
    ///
    /// Placement, contents and the `H` toggle follow `docs/04-UX-SPEC.md`
    /// §2.1. Two of its entries are worth calling out:
    ///
    /// - **Percentage converged** is listed there as "a better progress signal
    ///   than sample count and worth showing prominently", so it leads.
    /// - **Whether the view is at reduced interactive resolution** — without
    ///   it, a user who has just stopped dragging sees a soft image and has no
    ///   way to tell whether that is the renderer catching up or the render
    ///   itself.
    ///
    /// Under them, the window's speed and Tequila's memory: frames drawn in
    /// the last second and the slowest of them, and the memory Tequila holds
    /// of what the computer has, as its own monitor counts it - what to
    /// look at when a large model makes the computer slow. The views the
    /// graphics card draws have no samples to count, so they say which card
    /// draws them instead.
    fn hud(&mut self, ui: &egui::Ui, rect: egui::Rect) {
        let lines = self.hud_lines(std::time::Instant::now());
        // Kept current while shown, even when nothing else asks for a frame:
        // one a second, which is also what the frame rate then says.
        ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));

        // Top-right, per §2.1, under the shading island. One plate for the
        // lot rather than one per line: light text over a bright render is
        // unreadable, and a render is exactly where the bright parts are.
        let painter = ui.painter();
        let galleys: Vec<_> = lines
            .into_iter()
            .map(|line| painter.layout_no_wrap(line, egui::FontId::monospace(11.5), theme::p().text))
            .collect();
        let width = galleys.iter().map(|g| g.size().x).fold(0.0, f32::max);
        let line_height = 17.0;
        let plate = egui::Rect::from_min_size(
            egui::pos2(rect.right() - 12.0 - width - 20.0, rect.top() + OVERLAY_INSET + ISLAND + 8.0),
            egui::vec2(width + 20.0, galleys.len() as f32 * line_height + 12.0),
        );
        icons::island(painter, plate);
        let mut y = plate.top() + 6.0;
        for galley in galleys {
            // Right-aligned so the numbers do not jitter horizontally as
            // their width changes.
            painter.galley(egui::pos2(plate.right() - 10.0 - galley.size().x, y), galley, egui::Color32::PLACEHOLDER);
            y += line_height;
        }
    }

    /// The statistics' lines, top to bottom.
    fn hud_lines(&mut self, now: std::time::Instant) -> Vec<String> {
        use tequila_scene::render::RenderEngine;
        let mut lines = Vec::new();
        if self.gpu_solid() {
            let scene = self.project.scene();
            lines.push(format!("{}   graphics card", self.view_mode.label()));
            lines.push(format!("{} tris   {} instances", scene.triangle_count(), scene.instances.len()));
            if !self.graphics_card.is_empty() {
                lines.push(self.graphics_card.clone());
            }
        } else {
            let image = &self.image;
            let resolution = if image.resolution_divisor > 1 {
                format!("{} x {} (1/{} interactive)", image.width, image.height, image.resolution_divisor)
            } else {
                format!("{} x {}", image.width, image.height)
            };
            let (engine, denoised) = (image.engine, image.denoised);
            // Cycles counts its samples but not which pixels have settled.
            lines.push(if engine.is_cycles() {
                format!("{} spp", image.samples)
            } else {
                format!("{:.0}% converged   {} spp", image.converged_fraction * 100.0, image.samples)
            });
            lines.push(format!("{:.1} s   {:.1} Mspp/s", image.elapsed_seconds, image.samples_per_second / 1.0e6));
            lines.push(resolution);
            lines.push(format!("{} tris   {} instances", image.triangles, image.instances));
            lines.push(format!("first pixels {:.0} ms", image.milliseconds_to_first_pixel));
            // The cards Cycles renders on, as the view chose them
            // (`render_devices`), or the processor by its name.
            let on = self.orchestrator.view_devices();
            let device = match engine {
                RenderEngine::CyclesGpu | RenderEngine::TequilaGpu if !on.is_empty() && on != "processor" => on,
                RenderEngine::CyclesGpu if on.is_empty() && cfg!(target_os = "macos") => "graphics card (Metal)".to_string(),
                RenderEngine::CyclesGpu if on.is_empty() => "graphics card".to_string(),
                _ => self.readout.processor().to_string(),
            };
            let name = if engine.is_cycles() { "Cycles" } else { "Tequila" };
            lines.push(format!("{name} · {device}{}", if denoised { " · denoised" } else { "" }));
        }
        lines.push(match self.readout.frames_per_second() {
            Some(fps) => {
                let slowest = self.readout.slowest_frame().map_or(String::new(), |d| format!("   slowest {:.0} ms", d.as_secs_f64() * 1000.0));
                format!("{fps} fps{slowest}")
            }
            None => "idle".to_string(),
        });
        if let Some(held) = self.readout.memory(now) {
            let of = self.readout.installed().map_or(String::new(), |all| format!(" of {}", readout::size(all)));
            lines.push(format!("memory {}{of}", readout::size(held)));
        }
        lines
    }

    /// The bar across the top of the window: the mark and the menus on the
    /// left, the document's name in the middle, and on the right the panels
    /// it can show and the two things a session is for — bringing a model
    /// in and rendering it out.
    /// A command from a Mac's own menu bar (`mac::add_menus`), done as the
    /// window's menu item for it does it.
    fn menu_command(&mut self, ctx: &egui::Context, command: mac::MenuCommand) {
        use mac::MenuCommand;
        match command {
            MenuCommand::NewProject => self.new_project(),
            MenuCommand::Open => self.ask_for_file(Action::Open),
            MenuCommand::Save => match self.project.path.clone() {
                Some(path) => self.save_to(&path),
                None => self.ask_for_file(Action::SaveAs),
            },
            MenuCommand::SaveAs => self.ask_for_file(Action::SaveAs),
            MenuCommand::Import => self.ask_for_file(Action::Import),
            MenuCommand::Undo => self.undo(),
            MenuCommand::Redo => self.redo(),
            MenuCommand::Preferences => self.preferences.show(),
            MenuCommand::Inspector => self.show_project = !self.show_project,
            MenuCommand::Library => self.toggle_library(ctx.screen_rect().width()),
            MenuCommand::FullViewport => self.full_viewport = !self.full_viewport,
            MenuCommand::FrameSelection => self.frame(false),
            MenuCommand::FrameAll => self.frame(true),
            MenuCommand::RenderWindow => self.render_window.open = true,
            MenuCommand::Shortcuts => self.show_help = true,
            MenuCommand::StartScreen => self.start_screen.open = true,
            MenuCommand::Updates => self.updates.open_window(),
            MenuCommand::About => self.show_about = true,
        }
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        let bar = ui.max_rect();
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let (mark, _) = ui.allocate_exact_size(egui::vec2(20.0, 20.0), egui::Sense::hover());
            icons::paint(ui.painter(), mark, icons::Icon::Aperture, theme::p().accent);
            ui.label(egui::RichText::new("Tequila").font(theme::strong(14.0)).color(theme::p().text));
            ui.add_space(12.0);
            egui::menu::bar(ui, |ui| {
                ui.visuals_mut().widgets.inactive.fg_stroke.color = theme::p().text;
                self.menu_buttons.clear();
                let file = ui.menu_button("File", |ui| {
                    // The project first, as every File menu has it: new, open, save.
                    // Then what comes in - the model, then materials - and what goes
                    // out. It opened with six kinds of import, and New, Open and Save
                    // were half way down.
                    if ui.add(egui::Button::new("New project").shortcut_text(self.key_text(shortcuts::Action::NewProject))).clicked() {
                        ui.close_menu();
                        self.new_project();
                    }
                    if ui.add(egui::Button::new("Open project...").shortcut_text(self.key_text(shortcuts::Action::OpenProject))).clicked() {
                        ui.close_menu();
                        self.ask_for_file(Action::Open);
                    }
                    let mut reopen = None;
                    let mut clear = false;
                    ui.add_enabled_ui(!self.recent.is_empty(), |ui| {
                        ui.menu_button("Open recent", |ui| {
                            for path in &self.recent {
                                if ui.button(recent::label(&self.recent, path)).on_hover_text(path.display().to_string()).clicked() {
                                    reopen = Some(path.clone());
                                    ui.close_menu();
                                }
                            }
                            ui.separator();
                            if ui.button("Clear the list").clicked() {
                                clear = true;
                                ui.close_menu();
                            }
                        });
                    });
                    if let Some(path) = reopen {
                        self.open_recent(path);
                    }
                    if clear {
                        self.forget_recent(None);
                    }
                    if ui.add(egui::Button::new("Save").shortcut_text(self.key_text(shortcuts::Action::Save))).clicked() {
                        match self.project.path.clone() {
                            Some(path) => self.save_to(&path),
                            None => self.ask_for_file(Action::SaveAs),
                        }
                        ui.close_menu();
                    }
                    if ui.add(egui::Button::new("Save as...").shortcut_text(self.key_text(shortcuts::Action::SaveAs))).clicked() {
                        ui.close_menu();
                        self.ask_for_file(Action::SaveAs);
                    }
                    ui.separator();
                    if ui.add(egui::Button::new("Import model...").shortcut_text(self.key_text(shortcuts::Action::Import))).clicked() {
                        ui.close_menu();
                        self.ask_for_file(Action::Import);
                    }
                    if let Some(said) = import_settings::ask_menu(ui) {
                        self.project.status = said;
                    }
                    ui.menu_button("Up axis of imports", |ui| {
                        ui.label(egui::RichText::new("Which way up your files are drawn: STEP, STL and OBJ do not say").weak().size(11.5));
                        if let Some(said) = import_settings::menu(ui) {
                            self.project.status = said;
                        }
                    })
                    .response
                    .on_hover_text("A model drawn Z up comes in lying on its back unless this says Z up");
                    ui.menu_button("Lights in Blender files", |ui| {
                        ui.label(egui::RichText::new("What to do with a Blender file's own lights, world and exposure").weak().size(11.5));
                        if let Some(said) = import_settings::blender_lights_menu(ui) {
                            self.project.status = said;
                        }
                    })
                    .response
                    .on_hover_text("Light a Blender model as Blender does, or keep Tequila's lighting");
                    let selected = self.project.selection.active();
                    if ui
                        .add_enabled(selected.is_some(), egui::Button::new("Reload model from file"))
                        .on_hover_text("Update the selected part's model from its file, keeping materials, labels and names")
                        .on_disabled_hover_text("Select a part of the model to reload")
                        .clicked()
                    {
                        ui.close_menu();
                        if let Some(node) = selected {
                            self.update_model(node, false);
                        }
                    }
                    ui.separator();
                    ui.menu_button("Import texture pack", |ui| {
                        if let Some(folder) = texture_pack::menu(ui) {
                            self.pick_texture_pack(folder);
                        }
                    });
                    if ui
                        .button("Import Substance material...")
                        .on_hover_text("An Adobe Substance material (.sbsar, or Designer's .sbs) with its settings, on the selected parts")
                        .clicked()
                    {
                        ui.close_menu();
                        self.pick_substance();
                    }
                    if ui.button("Import material file...").on_hover_text("A material somebody shared, into your library: a package (.fsmat), a preset (.json), a KeyShot package (.kmp) or a MaterialX document (.mtlx)").clicked() {
                        ui.close_menu();
                        if let Some(path) = library_dialogs::pick_material_file() {
                            self.import_material_file(&path);
                        }
                    }
                    if ui.button("New library material...").on_hover_text("Make a material for your library: from a type, the selected part, a texture pack or a file").clicked() {
                        ui.close_menu();
                        let selected = self.selected_material().map(|(_, s)| s);
                        self.library.new_material(selected.as_ref());
                    }
                    ui.separator();
                    ui.menu_button("Export", |ui| {
                        if ui.button("glTF (.glb)...").on_hover_text("What is shown, for other 3D software and the web: materials as glTF PBR, procedurals and labels baked").clicked() {
                            ui.close_menu();
                            let name = format!("{}.glb", crate::render_window::project_name(&self.project.document().meta.name, self.project.path.as_deref()));
                            if let Some(path) = rfd::FileDialog::new().add_filter("glTF binary", &["glb"]).set_file_name(&name).save_file() {
                                self.project.status = match self.export_glb(&path) {
                                    Ok((bytes, warnings)) => format!(
                                        "Exported {} ({:.1} MB){}",
                                        path.display(),
                                        bytes as f64 / 1e6,
                                        if warnings.is_empty() { String::new() } else { format!(" - {}", warnings.join("; ")) }
                                    ),
                                    Err(error) => error,
                                };
                            }
                        }
                        if ui.button("USD (.usda)...").on_hover_text("What is shown as a USD stage: a preview surface for every viewer, and the OpenPBR material whole for MaterialX renderers and Tequila").clicked() {
                            ui.close_menu();
                            let name = format!("{}.usda", crate::render_window::project_name(&self.project.document().meta.name, self.project.path.as_deref()));
                            if let Some(path) = rfd::FileDialog::new().add_filter("USD", &["usda"]).set_file_name(&name).save_file() {
                                self.project.status = match std::fs::write(&path, tequila_format::usd::export(self.project.document())) {
                                    Ok(()) => format!("Exported {}", path.display()),
                                    Err(error) => format!("Could not write {}: {error}", path.display()),
                                };
                            }
                        }
                        if ui.button("USDZ for AR (.usdz)...").on_hover_text("What is shown as one file an iPhone, iPad or Vision Pro opens, to see the product at its real size: materials baked to preview surfaces, standing on the ground").clicked() {
                            ui.close_menu();
                            let name = format!("{}.usdz", crate::render_window::project_name(&self.project.document().meta.name, self.project.path.as_deref()));
                            if let Some(path) = rfd::FileDialog::new().add_filter("USDZ", &["usdz"]).set_file_name(&name).save_file() {
                                self.project.status = match self.export_usdz(&path) {
                                    Ok((bytes, warnings)) => format!(
                                        "Exported {} ({:.1} MB){}",
                                        path.display(),
                                        bytes as f64 / 1e6,
                                        if warnings.is_empty() { String::new() } else { format!(" - {}", warnings.join("; ")) }
                                    ),
                                    Err(error) => error,
                                };
                            }
                        }
                        if ui.button("For the web...").on_hover_text("The configurator as a web page: live 3D, photos of every combination, or both").clicked() {
                            ui.close_menu();
                            self.web_plan = Some(WebPlan { live: true, photos: false });
                        }
                        if ui.button("Spin viewer...").on_hover_text("Renders all the way round the product, and a page to turn them with a finger - for a product page").clicked() {
                            ui.close_menu();
                            self.spin_plan = Some(SpinPlan { options: tequila_format::spin::SpinOptions::default(), transparent: false });
                        }
                    });
                });
                self.menu_buttons.push(("file", file.response.rect));

                // File, Edit, View: the order every menu bar has them in. Edit
                // came after View.
                let edit = ui.menu_button("Edit", |ui| {
                    let undo = self
                        .project
                        .bus()
                        .undo_name()
                        .map(|n| format!("Undo {n}"))
                        .unwrap_or_else(|| "Undo".into());
                    if ui
                        .add_enabled(self.project.can_undo(), egui::Button::new(undo).shortcut_text(self.key_text(shortcuts::Action::Undo)))
                        .clicked()
                    {
                        self.undo();
                        ui.close_menu();
                    }
                    let redo = self
                        .project
                        .bus()
                        .redo_name()
                        .map(|n| format!("Redo {n}"))
                        .unwrap_or_else(|| "Redo".into());
                    if ui
                        .add_enabled(self.project.can_redo(), egui::Button::new(redo).shortcut_text(self.key_text(shortcuts::Action::Redo)))
                        .clicked()
                    {
                        self.redo();
                        ui.close_menu();
                    }
                    ui.separator();
                    let any = self.project.selection.nodes().next().is_some();
                    if ui
                        .add_enabled(any, egui::Button::new("Duplicate").shortcut_text(self.key_text(shortcuts::Action::Duplicate)))
                        .on_hover_text("Copies of the selection, in place, sharing their meshes and materials")
                        .clicked()
                    {
                        self.duplicate_selection();
                        ui.close_menu();
                    }
                    ui.menu_button("Pattern", |ui| pattern_panel::menu_items(ui, &mut self.project));
                    // What the keys and the right-click menu did, and no
                    // menu said: a command with a key is still looked for
                    // in a menu first.
                    let several = self.project.selection.nodes().count() >= 2;
                    for (label, action, enabled) in [
                        ("Group", shortcuts::Action::Group, several),
                        ("Delete", shortcuts::Action::Delete, any),
                    ] {
                        if ui.add_enabled(enabled, egui::Button::new(label).shortcut_text(self.key_text(action))).clicked() {
                            self.perform(ui.ctx(), action);
                            ui.close_menu();
                        }
                    }
                    ui.separator();
                    self.material_menu_items(ui);
                    ui.separator();
                    for (label, action, enabled) in [
                        ("Select all", shortcuts::Action::SelectAll, true),
                        ("Deselect all", shortcuts::Action::DeselectAll, any),
                    ] {
                        if ui.add_enabled(enabled, egui::Button::new(label).shortcut_text(self.key_text(action))).clicked() {
                            self.perform(ui.ctx(), action);
                            ui.close_menu();
                        }
                    }
                    ui.separator();
                    for (label, action, enabled) in [
                        ("Hide the selection", shortcuts::Action::HideSelection, any),
                        ("Isolate the selection", shortcuts::Action::Isolate, any),
                        ("Show everything", shortcuts::Action::UnhideAll, true),
                    ] {
                        if ui.add_enabled(enabled, egui::Button::new(label).shortcut_text(self.key_text(action))).clicked() {
                            self.perform(ui.ctx(), action);
                            ui.close_menu();
                        }
                    }
                    ui.separator();
                    if ui.add(egui::Button::new("Preferences…").shortcut_text(self.key_text(shortcuts::Action::Preferences))).clicked() {
                        self.preferences.show();
                        ui.close_menu();
                    }
                });
                self.menu_buttons.push(("edit", edit.response.rect));

                let view = ui.menu_button("View", |ui| {
                    // The panels, each ticked while it shows. The library's
                    // was a button, "Toggle material library", among the
                    // tick boxes, and the console had none.
                    let width = ui.ctx().screen_rect().width();
                    let mut library = self.show_library && (width >= 1100.0 || !self.show_project);
                    if ui
                        .add(crate::field::Checkbox::new(&mut library, "Material library"))
                        .on_hover_text(self.key_text(shortcuts::Action::Library))
                        .changed()
                    {
                        self.toggle_library(width);
                    }
                    ui.add(crate::field::Checkbox::new(&mut self.show_project, "Inspector"))
                        .on_hover_text(self.key_text(shortcuts::Action::Inspector));
                    let mut console = self.console.open;
                    if ui
                        .add(crate::field::Checkbox::new(&mut console, "Console"))
                        .on_hover_text(self.key_text(shortcuts::Action::Console))
                        .changed()
                    {
                        self.console.toggle();
                    }
                    ui.add(crate::field::Checkbox::new(&mut self.full_viewport, "Full viewport"))
                        .on_hover_text(self.key_text(shortcuts::Action::FullViewport));
                    ui.separator();
                    // What is drawn over the view.
                    ui.add(crate::field::Checkbox::new(&mut self.show_hud, "Render statistics"))
                        .on_hover_text(self.key_text(shortcuts::Action::Statistics));
                    let mut outline = self.show_selection_outline;
                    if ui
                        .add(crate::field::Checkbox::new(&mut outline, "Selection outline"))
                        .on_hover_text(format!("{}. Hide it to see a selected part as it is, still selected", self.key_text(shortcuts::Action::SelectionOutline)))
                        .changed()
                    {
                        self.set_selection_outline(outline);
                    }
                    ui.add(crate::field::Checkbox::new(&mut self.show_gizmo, "Gizmo"))
                        .on_hover_text(format!("{}. The move, turn and scale handles on the selection", self.key_text(shortcuts::Action::Gizmo)));
                    ui.add(crate::field::Checkbox::new(&mut self.show_render_frame, "Render frame"))
                        .on_hover_text("Show the view at the render's size and shape, so what you see is what renders. Set the size with the chip in the view's bottom-right corner, or in the Render window.");
                    ui.add(crate::field::Checkbox::new(&mut self.show_axis_legend, "Axis legend"));
                    ui.add(crate::field::Checkbox::new(&mut self.camera_tab.show_grid, "Ground grid")).on_hover_text("XZ measurement guide at Y = 0. Does not appear in renders. Grid snapping is a separate transform option.");
                    ui.add(crate::field::Checkbox::new(&mut self.show_model_edges, "Model edges"))
                        .on_hover_text("Draw the parts' edges in Solid and Material Preview: a CAD part's own B-rep edges, or a mesh's creases and borders");
                    self.light_outlines_menu_item(ui);
                    let aspect = self.render_aspect();
                    ui.menu_button("Composition guides", |ui| {
                        ui.set_min_width(230.0);
                        if composition::menu(ui, &mut self.guides, aspect) {
                            self.guides_changed();
                        }
                    });
                    ui.separator();
                    ui.menu_button("Standard view", |ui| {
                        for view in StandardView::ALL {
                            if ui
                                .button(view.label())
                                .on_hover_text(self.key_text(shortcuts::ACTIONS.iter().filter(|info| info.group == shortcuts::Group::Camera).nth(1 + view.digit() as usize).map_or(shortcuts::Action::ViewFront, |info| info.action)))
                                .clicked()
                            {
                                self.camera.set_standard_view(view);
                                self.submit();
                                ui.close_menu();
                            }
                        }
                    });
                    ui.separator();
                    if ui.add(egui::Button::new("Frame selection").shortcut_text(self.key_text(shortcuts::Action::FrameSelection))).clicked() {
                        self.frame(false);
                        ui.close_menu();
                    }
                    if ui.add(egui::Button::new("Frame all").shortcut_text(self.key_text(shortcuts::Action::FrameAll))).clicked() {
                        self.frame(true);
                        ui.close_menu();
                    }
                    ui.separator();
                    if ui
                        .add(egui::Button::new("Screenshot").shortcut_text(self.key_text(shortcuts::Action::Screenshot)))
                        .on_hover_text(format!(
                            "Save the viewport's picture as a PNG, as it is now: no gizmos, outlines or statistics. Into {} - Preferences › Folders chooses where.",
                            self.screenshots.folder().display()
                        ))
                        .clicked()
                    {
                        ui.close_menu();
                        self.take_screenshot();
                    }
                    ui.separator();
                    if ui
                        .button("UV editor")
                        .on_hover_text("The selected part's surface laid out flat: unwrap it, and place labels and textures on it by hand")
                        .clicked()
                    {
                        self.uv_editor.open_on_selection();
                        ui.close_menu();
                    }
                });
                // For a script to open, as it opens File: View holds the
                // Screenshot.
                self.menu_buttons.push(("view", view.response.rect));

                ui.menu_button("Workspace", |ui| {
                    for (label, library, project, tab) in [
                        ("Studio", true, true, ProjectTab::Scene),
                        ("Materials", true, true, ProjectTab::Material),
                        ("Lighting", false, true, ProjectTab::Environment),
                        ("Camera & composition", false, true, ProjectTab::Camera),
                        ("Presentation", false, false, ProjectTab::Scene),
                    ] {
                        if ui.button(label).clicked() {
                            self.show_library = library;
                            self.show_project = project;
                            self.project_tab = tab;
                            self.full_viewport = !library && !project;
                            ui.close_menu();
                        }
                    }
                    // Labels and the layout side by side: the Material page
                    // beside the view, the UV editor open on the part.
                    if ui
                        .button("UV layout")
                        .on_hover_text("The UV editor open on the selected part, beside its Material page, to place labels and textures on its layout")
                        .clicked()
                    {
                        self.show_library = false;
                        self.show_project = true;
                        self.project_tab = ProjectTab::Material;
                        self.full_viewport = false;
                        self.uv_editor.open_on_selection();
                        ui.close_menu();
                    }
                    ui.separator();
                    if ui.button("Configurator").on_hover_text("Set up the product's options, rules and picker").clicked() {
                        self.reveal_configurator();
                        ui.close_menu();
                    }
                    if ui
                        .add(egui::Button::new("Present").shortcut_text(self.key_text(shortcuts::Action::Present)))
                        .on_hover_text("The configurator over the live view, full screen. Esc leaves.")
                        .clicked()
                    {
                        self.start_presentation();
                        ui.close_menu();
                    }
                });
                let mut plugin_action = None;
                ui.menu_button("Plugins", |ui| {
                    plugin_action = plugins_ui::menu(ui, &self.plugins, &mut self.plugins_window);
                });
                if let Some(action) = plugin_action {
                    self.plugin_action(action);
                }
                ui.menu_button("Help", |ui| {
                    if ui.button("Navigation and shortcuts").clicked() {
                        self.show_help = true;
                        ui.close_menu();
                    }
                    if ui.button("Start screen").on_hover_text("New, open and recent projects, the samples, and where to find us").clicked() {
                        self.start_screen.open = true;
                        ui.close_menu();
                    }
                    ui.menu_button("Guides", |ui| {
                        for (title, packaged, docs, about) in GUIDES {
                            let file = shipped_file(packaged, &format!("docs/{docs}"));
                            if ui.add_enabled(file.is_some(), egui::Button::new(title)).on_hover_text(about).clicked() {
                                if let Some(file) = file {
                                    crate::library_tab::open_folder(&file);
                                }
                                ui.close_menu();
                            }
                        }
                    });
                    ui.separator();
                    if ui.button("Crash reports").on_hover_text("What happened when Tequila stopped unexpectedly, to copy for Discord").clicked() {
                        self.crash_window.browse();
                        ui.close_menu();
                    }
                    if ui
                        .button("Test this computer...")
                        .on_hover_text("A few minutes of checks of the processor, the graphics cards, the denoisers and the viewport, with a report to share on Discord")
                        .clicked()
                    {
                        self.self_test.open = true;
                        ui.close_menu();
                    }
                    let label = self.updates.menu_label();
                    if ui.button(label).on_hover_text("Whether there is a newer Tequila, and installing it").clicked() {
                        self.updates.open_window();
                        ui.close_menu();
                    }
                    if ui.button("About Tequila").clicked() {
                        self.show_about = true;
                        ui.close_menu();
                    }
                });
            });
            let left_end = ui.min_rect().right();

            let right = ui
                .with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    self.render_button(ui);
                    if icons::tip(icons::labelled(ui, icons::Icon::Import, "Import", false), "Import a model", "STEP, IGES, Rhino, glTF, FBX, OBJ, STL, 3MF, PLY, USD and IFC", &self.key(shortcuts::Action::Import))
                        .clicked()
                    {
                        self.ask_for_file(Action::Import);
                    }
                    if icons::tip(icons::button(ui, icons::Icon::Save, false, 30.0, egui::Sense::click()), "Save the project", "", &self.key(shortcuts::Action::Save))
                        .clicked()
                    {
                        match self.project.path.clone() {
                            Some(path) => self.save_to(&path),
                            None => self.ask_for_file(Action::SaveAs),
                        }
                    }
                    icons::vertical_divider(ui, 18.0);
                    // Light or dark, and the theme: the sun or the moon,
                    // whichever the interface is in now.
                    let look = icons::button(
                        ui,
                        if theme::p().dark { icons::Icon::Moon } else { icons::Icon::Sun },
                        false,
                        30.0,
                        egui::Sense::click(),
                    );
                    let popup = ui.id().with("appearance");
                    if look.clicked() {
                        ui.memory_mut(|m| m.toggle_popup(popup));
                    }
                    match self.open_look.take() {
                        Some(true) => ui.memory_mut(|m| m.open_popup(popup)),
                        Some(false) => ui.memory_mut(|m| m.close_popup()),
                        None => {}
                    }
                    let look = icons::tip(look, "Appearance", "Light or dark, the theme, and the size of everything", "");
                    egui::popup::popup_below_widget(ui, popup, &look, egui::PopupCloseBehavior::CloseOnClickOutside, appearance_popover);
                    icons::vertical_divider(ui, 18.0);
                    // The panels, in the order they sit across the window
                    // (laid out right to left), named when there is room.
                    let named = ui.ctx().screen_rect().width() >= 1280.0;
                    if icons::tip(
                        icons::toggle(ui, icons::Icon::Assistant, "Assistant", self.assistant.open, named),
                        "Assistant",
                        "Ask an AI to set up the scene: OpenAI, Claude, Gemini, a local model or your company's",
                        "",
                    )
                    .clicked()
                    {
                        self.assistant.toggle();
                    }
                    if icons::tip(
                        icons::toggle(ui, icons::Icon::Console, "Console", self.console.open, named),
                        "Console",
                        "Type commands at the scene, and watch scripts act on it",
                        &self.key(shortcuts::Action::Console),
                    )
                    .clicked()
                    {
                        self.console.toggle();
                    }
                    let library_visible = self.show_library
                        && (ui.ctx().screen_rect().width() >= 1100.0 || !self.show_project);
                    if icons::tip(
                        icons::toggle(ui, icons::Icon::Library, "Library", library_visible, named),
                        "Material library",
                        "Drag a finish onto any part of the model",
                        &self.key(shortcuts::Action::Library),
                    )
                    .clicked()
                    {
                        self.toggle_library(ui.ctx().screen_rect().width());
                    }
                    // A light, not a notification: something outside the
                    // application is changing this scene, and the person in
                    // front of it should be able to see that at a glance
                    // rather than by opening a panel.
                    if self.activity.active()
                        && icons::busy_pill(ui, "Scripting")
                            .on_hover_text("Something is driving this session over the scripting channel. Click to watch it.")
                            .clicked()
                    {
                        self.console.show_and_focus();
                    }
                })
                .response
                .rect;

            // The document, centred on the window where there is room for
            // it, and nudged into the gap between the clusters where there
            // is less.
            let name = self
                .project
                .path
                .as_ref()
                .and_then(|path| path.file_name())
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| self.project.document().meta.name.clone());
            let painter = ui.painter();
            let title = painter.layout_no_wrap(name, egui::FontId::proportional(13.0), theme::p().text_dim);
            let edited = self.project.has_unsaved_changes();
            let width = title.size().x + if edited { 14.0 } else { 0.0 };
            let (low, high) = (left_end + 24.0, right.left() - 24.0 - width);
            if high > low {
                let x = (bar.center().x - width * 0.5).clamp(low, high);
                let y = bar.center().y - title.size().y * 0.5;
                painter.galley(egui::pos2(x, y), title.clone(), egui::Color32::PLACEHOLDER);
                if edited {
                    painter.circle_filled(egui::pos2(x + title.size().x + 9.0, bar.center().y), 3.0, theme::p().text_dim);
                }
            }
        });
    }

    /// The one filled button in the window. While a render is running it
    /// says how far along it is, and opens its progress instead.
    fn render_button(&mut self, ui: &mut egui::Ui) {
        let progress = self
            .project
            .queue()
            .jobs()
            .iter()
            .find(|j| j.state == tequila_scene::render::JobState::Rendering)
            .map(render_window::progress);
        let label = match progress {
            Some(done) if self.batch.is_paused() => format!("Paused {:.0}%", done * 100.0),
            Some(done) => format!("Rendering {:.0}%", done * 100.0),
            None => "Render".to_string(),
        };
        let response = icons::labelled(ui, icons::Icon::Aperture, &label, true);
        if let Some(done) = progress {
            let rect = response.rect.shrink2(egui::vec2(8.0, 0.0));
            let track = egui::Rect::from_min_max(egui::pos2(rect.left(), rect.bottom() - 4.0), egui::pos2(rect.right(), rect.bottom() - 2.0));
            ui.painter().rect_filled(track, 1.0, theme::p().on_accent.gamma_multiply(0.25));
            ui.painter().rect_filled(
                egui::Rect::from_min_max(track.min, egui::pos2(track.left() + track.width() * done.clamp(0.0, 1.0), track.bottom())),
                1.0,
                theme::p().on_accent,
            );
        }
        let response = if progress.is_some() {
            icons::tip(response, "Rendering", "Show the render's live preview and progress", "")
        } else {
            icons::tip(response, "Render an image", "Output size, quality and file format", &self.key(shortcuts::Action::RenderWindow))
        };
        if response.clicked() {
            if progress.is_some() {
                self.render_window.show_progress();
            } else {
                self.render_window.open = true;
            }
        }
    }

    /// The tools that float over the picture, as islands rather than a
    /// toolbar across the top: the picture keeps the whole height of its
    /// panel, and each control sits beside what it acts on — shading and
    /// framing at the top right, as Blender has them, the transform tools
    /// down the left.
    ///
    /// Registered after the viewport's own response, so they are on top of
    /// it in egui's hit test, and sensing drags as well as clicks, so a drag
    /// that starts on one does not turn the camera.
    fn viewport_overlays(&mut self, ui: &mut egui::Ui, rect: egui::Rect) {
        use icons::{Icon, Tone};
        let sense = egui::Sense::click_and_drag();
        let has_selection = self.project.selection.active().is_some();
        let painter = ui.painter().clone();
        let button = |ui: &mut egui::Ui, at: egui::Rect, name: &str, icon: Icon, on: bool, enabled: bool| {
            let response = ui.interact(at, ui.id().with(("viewport-tool", name)), sense);
            icons::paint_button(ui, at, &response, icon, if on { Tone::On } else { Tone::Quiet }, enabled);
            response
        };

        // ---- What the viewport is showing: top left ---------------------
        let image = &self.image;
        let rendered = self.view_mode == view_mode::ViewMode::Rendered;
        let exporting = self.batch.is_running() && rendered;
        let (title, detail) = match self.view_mode {
            view_mode::ViewMode::Wireframe => ("Wireframe", String::new()),
            view_mode::ViewMode::Solid => ("Solid", "studio light".to_string()),
            view_mode::ViewMode::MaterialPreview => (
                "Material Preview",
                if self.gpu_solid() { "environment light, no shadows" } else { "studio light" }.to_string(),
            ),
            view_mode::ViewMode::Rendered => (
                "Rendered",
                if exporting {
                    "paused for the export".to_string()
                } else if self.viewport_paused {
                    "paused".to_string()
                } else if let Some(orchestrator::EngineNote::Preparing(doing)) = &self.engine_note {
                    preparing_label(doing)
                } else if matches!(&self.engine_note, Some(orchestrator::EngineNote::StandingIn(_))) {
                    format!("{} spp · card getting ready", image.samples)
                } else if matches!(&self.engine_note, Some(orchestrator::EngineNote::FellBack { engine, .. }) if engine.is_cycles()) {
                    format!("{} spp · standing in for Cycles, which could not render", image.samples)
                } else if image.converged_fraction >= 0.01 {
                    format!("{} spp · {:.0}% settled", image.samples, image.converged_fraction * 100.0)
                } else {
                    format!("{} spp", image.samples)
                },
            ),
        };
        let converged = image.converged_fraction >= 0.995;
        // What renders the view, named on the chip, which opens the choice:
        // the switch between the graphics card and the processor was only
        // in the Render window, where nobody looking at the viewport found it.
        // Fallen back, it is Tequila's renderer that draws whichever engine
        // was chosen, so that is the one named: the chosen engine beside the
        // fallback read as Cycles on the graphics card and the processor at
        // once.
        let engine = self.project.render_settings().engine;
        let fell_back = matches!(self.engine_note, Some(orchestrator::EngineNote::FellBack { .. }));
        // Cycles on a stand-in while the card's kernels are built: what
        // renders is named, not the card that will.
        let standing_in = match &self.engine_note {
            Some(orchestrator::EngineNote::StandingIn(on)) if on == "the processor" => Some("Cycles · processor"),
            Some(orchestrator::EngineNote::StandingIn(_)) => Some("Cycles · CUDA"),
            _ => None,
        };
        let detail = if rendered {
            let on = match engine {
                _ if standing_in.is_some() => standing_in.unwrap_or_default(),
                // Tequila's renderer on the card: the picture showing is the
                // card's, or the processor's while the card is got ready for
                // the scene or draws it otherwise (`docs/07` R4.3, R4.4).
                tequila_scene::render::RenderEngine::TequilaGpu if image.engine == tequila_scene::render::RenderEngine::TequilaGpu => "Tequila · graphics card",
                tequila_scene::render::RenderEngine::TequilaGpu => "Tequila · processor",
                _ if fell_back => "Tequila",
                tequila_scene::render::RenderEngine::Tequila => "Tequila",
                tequila_scene::render::RenderEngine::CyclesCpu => "Cycles · processor",
                tequila_scene::render::RenderEngine::CyclesGpu => "Cycles · graphics card",
            };
            format!("{on} · {detail}")
        } else {
            detail
        };
        let title = painter.layout_no_wrap(title.to_string(), theme::strong(12.0), theme::p().text);
        let detail = painter.layout_no_wrap(detail, egui::FontId::proportional(12.0), theme::p().text_dim);
        // Without its second half where the tools at the other end leave no
        // room for it: in a narrow view, or a large interface, it ran on
        // under them.
        let detail = if chip_has_room(rect.width(), title.size().x, detail.size().x, rendered) {
            detail
        } else {
            painter.layout_no_wrap(String::new(), egui::FontId::proportional(12.0), theme::p().text_dim)
        };
        let chip = egui::Rect::from_min_size(
            rect.min + egui::Vec2::splat(OVERLAY_INSET),
            // Room at the end, in the Rendered view, for the arrow that says
            // the chip opens a choice.
            egui::vec2(
                28.0 + title.size().x + if detail.is_empty() { 12.0 } else { 8.0 + detail.size().x + 12.0 } + if rendered { 12.0 } else { 0.0 },
                ISLAND - 8.0,
            ),
        );
        icons::island(&painter, chip);
        let dot = egui::pos2(chip.left() + 15.0, chip.center().y);
        if rendered {
            let colour = if exporting || self.viewport_paused {
                theme::p().text_faint
            } else if converged {
                theme::p().accent
            } else {
                theme::p().busy
            };
            painter.circle_filled(dot, 3.5, colour);
        } else {
            // Hollow: a preview, not the render — a material is not to be
            // judged by it, and the screen keeps saying so.
            painter.circle_stroke(dot, 3.0, egui::Stroke::new(1.5_f32, theme::p().text_dim));
        }
        let text_y = chip.center().y - title.size().y * 0.5;
        painter.galley(egui::pos2(chip.left() + 26.0, text_y), title.clone(), egui::Color32::PLACEHOLDER);
        if !detail.is_empty() {
            painter.galley(egui::pos2(chip.left() + 26.0 + title.size().x + 8.0, text_y), detail, egui::Color32::PLACEHOLDER);
        }
        if rendered {
            // A small arrow, drawn: the interface font has no glyph for one.
            let tip = egui::pos2(chip.right() - 13.0, chip.center().y + 2.5);
            painter.add(egui::Shape::convex_polygon(
                vec![tip, tip + egui::vec2(-3.5, -5.0), tip + egui::vec2(3.5, -5.0)],
                theme::p().text_dim,
                egui::Stroke::NONE,
            ));
            let response = ui
                .interact(chip, ui.id().with("viewport-engine"), egui::Sense::click())
                .on_hover_text(match &self.engine_note {
                    Some(orchestrator::EngineNote::StandingIn(on)) => format!(
                        "Cycles renders the view on {on} while the graphics card's programs are built, and moves to the card once they are: once after each update of Tequila, for a few minutes at most. Click to switch between the graphics card and the processor"
                    ),
                    _ => "What draws the view, and on what: click to switch between the graphics card and the processor".to_string(),
                });
            let popup = ui.id().with("viewport-engine-menu");
            if response.clicked() {
                ui.memory_mut(|m| m.toggle_popup(popup));
            }
            let mut picked = None;
            egui::popup::popup_below_widget(ui, popup, &response, egui::PopupCloseBehavior::CloseOnClick, |ui| {
                ui.set_min_width(260.0);
                for candidate in tequila_scene::render::RenderEngine::ALL {
                    if let Some(choice) = render_window::engine_choice(ui, engine, candidate) {
                        picked = Some(choice);
                    }
                }
            });
            if let Some(choice) = picked.filter(|c| *c != engine) {
                let mut settings = self.project.render_settings().clone();
                settings.engine = choice;
                let _ = self.project.apply(Command::SetRenderSettings { settings: Box::new(settings) });
                self.project.status = format!("The view and renders now use {}", choice.label());
            }
        }
        if rendered && !converged && !exporting && !self.viewport_paused {
            let track = egui::Rect::from_min_max(
                egui::pos2(chip.left() + 10.0, chip.bottom() - 3.0),
                egui::pos2(chip.right() - 10.0, chip.bottom() - 1.5),
            );
            painter.rect_filled(
                egui::Rect::from_min_max(track.min, egui::pos2(track.left() + track.width() * image.converged_fraction.clamp(0.0, 1.0), track.max.y)),
                1.0,
                theme::p().busy.gamma_multiply(0.8),
            );
        }

        // ---- Framing and guides, shading, denoise and pause, Screenshot: top right
        let (pad, gap) = (4.0, 9.0);
        let width = SHADING_ISLAND;
        let island = egui::Rect::from_min_size(
            egui::pos2(rect.right() - OVERLAY_INSET - width, rect.top() + OVERLAY_INSET),
            egui::vec2(width, ISLAND),
        );
        icons::island(&painter, island);
        let _ = ui.interact(island, ui.id().with("shading-island"), sense);
        let mut x = island.left() + pad;
        let y = island.top() + pad;
        let next = |x: &mut f32| {
            let at = egui::Rect::from_min_size(egui::pos2(*x, y), egui::Vec2::splat(TOOL));
            *x += TOOL;
            at
        };
        if icons::tip(button(ui, next(&mut x), "frame-all", Icon::FrameAll, false, true), "Frame all", "Fit the whole scene in the view", &self.key(shortcuts::Action::FrameAll))
            .clicked()
        {
            self.frame(true);
        }
        let response = button(ui, next(&mut x), "frame-selection", Icon::FrameSelected, false, has_selection);
        let response = icons::tip(
            response,
            "Frame the selection",
            if has_selection { "Fit the selected parts in the view" } else { "Select a part first" },
            &self.key(shortcuts::Action::FrameSelection),
        );
        if response.clicked() && has_selection {
            self.frame(false);
        }
        // The composition guides, lit while they show; a click opens their
        // menu, as View › Composition guides.
        let guides = button(ui, next(&mut x), "guides", Icon::Grid, self.guides.visible(), true);
        let popup = ui.id().with("guides-popup");
        if guides.clicked() {
            ui.memory_mut(|m| m.toggle_popup(popup));
        }
        match self.open_guides_menu.take() {
            Some(true) => ui.memory_mut(|m| m.open_popup(popup)),
            Some(false) if ui.memory(|m| m.is_popup_open(popup)) => ui.memory_mut(|m| m.close_popup()),
            _ => {}
        }
        let guides = icons::tip(guides, "Composition guides", "Rule of thirds, the golden section and spiral, triangles and diagonals, over the picture in the render's shape. Never in screenshots or renders.", "O");
        let aspect = self.render_aspect();
        let mut changed = false;
        egui::popup::popup_below_widget(ui, popup, &guides, egui::PopupCloseBehavior::CloseOnClickOutside, |ui| {
            ui.set_min_width(230.0);
            theme::section(ui, "Composition guides");
            changed = composition::menu(ui, &mut self.guides, aspect);
        });
        if changed {
            self.guides_changed();
        }
        self.light_outlines_button(ui, next(&mut x));
        icons::divider(&painter, egui::pos2(x + gap * 0.5, island.top() + 9.0), egui::pos2(x + gap * 0.5, island.bottom() - 9.0));
        x += gap;
        for mode in view_mode::ViewMode::ALL {
            let icon = match mode {
                view_mode::ViewMode::Wireframe => Icon::Wireframe,
                view_mode::ViewMode::Solid => Icon::Solid,
                view_mode::ViewMode::MaterialPreview => Icon::MaterialPreview,
                view_mode::ViewMode::Rendered => Icon::Rendered,
            };
            if icons::tip(button(ui, next(&mut x), mode.key(), icon, self.view_mode == mode, true), mode.label(), mode.hint(), "")
                .clicked()
            {
                self.set_view_mode(mode);
            }
        }
        icons::divider(&painter, egui::pos2(x + gap * 0.5, island.top() + 9.0), egui::pos2(x + gap * 0.5, island.bottom() - 9.0));
        x += gap;
        // The viewport's own denoising, apart from the final render's: lit
        // while it is on.
        let denoising = self.project.render_settings().preview_denoise;
        if icons::tip(
            button(ui, next(&mut x), "denoise", Icon::Denoise, denoising, true),
            if denoising { "Viewport denoising: on" } else { "Viewport denoising: off" },
            if denoising {
                "The Rendered view is denoised as it refines. Click to see its raw samples. This is the viewport's alone: the final render's denoising is in the Render window."
            } else {
                "The Rendered view shows its raw samples. Click to denoise it. This is the viewport's alone: the final render's denoising is in the Render window."
            },
            "",
        )
        .clicked()
        {
            self.set_preview_denoise(!denoising);
        }
        let paused = self.viewport_paused;
        if icons::tip(
            button(ui, next(&mut x), "pause", if paused { Icon::Play } else { Icon::Pause }, paused, true),
            if paused { "Resume" } else { "Pause" },
            if paused { "Carry on rendering the viewport" } else { "Stop rendering the viewport, keeping the samples so far" },
            &self.key(shortcuts::Action::PauseViewport),
        )
        .clicked()
        {
            self.viewport_paused = !paused;
        }
        icons::divider(&painter, egui::pos2(x + gap * 0.5, island.top() + 9.0), egui::pos2(x + gap * 0.5, island.bottom() - 9.0));
        x += gap;
        if icons::tip(
            button(ui, next(&mut x), "screenshot", Icon::Screenshot, false, true),
            "Screenshot",
            "Save the viewport's picture as a PNG, as it is now: no gizmos, outlines or statistics. Preferences › Folders chooses where.",
            &self.key(shortcuts::Action::Screenshot),
        )
        .clicked()
        {
            self.take_screenshot();
        }

        // ---- Transform tools: down the left -----------------------------
        let strip = egui::Rect::from_min_size(
            egui::pos2(rect.left() + OVERLAY_INSET, chip.bottom() + 10.0),
            egui::vec2(ISLAND, pad * 2.0 + TOOL * 7.0 + gap * 2.0),
        );
        icons::island(&painter, strip);
        let _ = ui.interact(strip, ui.id().with("tool-strip"), sense);
        let x = strip.left() + pad;
        let mut y = strip.top() + pad;
        let next = |y: &mut f32| {
            let at = egui::Rect::from_min_size(egui::pos2(x, *y), egui::Vec2::splat(TOOL));
            *y += TOOL;
            at
        };
        // Greyed out with nothing selected, because the handles have
        // nowhere to be: pressing them then did nothing at all, and a button
        // that does nothing when pressed reads as broken rather than as
        // inapplicable.
        for (mode, icon) in [(GizmoMode::Universal, Icon::Transform), (GizmoMode::Move, Icon::Move), (GizmoMode::Rotate, Icon::Rotate), (GizmoMode::Scale, Icon::Scale)] {
            let response = button(ui, next(&mut y), mode.label(), icon, has_selection && self.gizmo.mode == mode, has_selection);
            let response = icons::tip(
                response,
                mode.label(),
                match (has_selection, mode) {
                    (false, _) => "Select a part first",
                    (true, GizmoMode::Universal) => "Arrows move, rings turn, cubes scale",
                    (true, _) => "Drag a handle in the viewport",
                },
                &self.key(match mode {
                    GizmoMode::Universal => shortcuts::Action::GizmoAll,
                    GizmoMode::Move => shortcuts::Action::GizmoMove,
                    GizmoMode::Rotate => shortcuts::Action::GizmoRotate,
                    GizmoMode::Scale => shortcuts::Action::GizmoScale,
                }),
            );
            if response.clicked() && has_selection {
                self.gizmo.mode = mode;
            }
        }
        icons::divider(&painter, egui::pos2(strip.left() + 9.0, y + gap * 0.5), egui::pos2(strip.right() - 9.0, y + gap * 0.5));
        y += gap;
        let local = self.gizmo.local_space;
        if icons::tip(
            button(ui, next(&mut y), "space", if local { Icon::Local } else { Icon::World }, false, true),
            if local { "Local axes" } else { "World axes" },
            if local {
                "The handles follow the part's own axes. Click for the world's."
            } else {
                "The handles follow the world's axes. Click for the part's own."
            },
            "",
        )
        .clicked()
        {
            self.gizmo.local_space = !local;
        }
        let snapping = self.gizmo.snapping.grid.is_some()
            || self.gizmo.snapping.angle.is_some()
            || self.gizmo.snapping.vertex_within.is_some();
        let snap = button(ui, next(&mut y), "snapping", Icon::Magnet, snapping, true);
        let popup = ui.id().with("snapping-popup");
        if snap.clicked() {
            ui.memory_mut(|m| m.toggle_popup(popup));
        }
        let snap = icons::tip(snap, "Snapping", "To the grid, to angles, and to other parts' corners", "");
        egui::popup::popup_above_or_below_widget(
            ui,
            popup,
            &snap,
            egui::AboveOrBelow::Below,
            egui::PopupCloseBehavior::CloseOnClickOutside,
            |ui| {
                ui.set_min_width(190.0);
                theme::section(ui, "Snapping");
                self.snapping_controls(ui);
            },
        );

        // The material's own placement, under the part's: the same strip,
        // since it is the other thing a person moves on a part.
        icons::divider(&painter, egui::pos2(strip.left() + 9.0, y + gap * 0.5), egui::pos2(strip.right() - 9.0, y + gap * 0.5));
        y += gap;
        let active = self.project.selection.active();
        let wears = active.is_some_and(|node| part_material::material_of(self.project.document(), node).is_some());
        let placing = self.material_gizmo.armed().is_some();
        let response = button(ui, next(&mut y), "move-material", Icon::PlaceMaterial, placing, wears || placing);
        if icons::tip(
            response,
            "Move material",
            if placing {
                "Drag on the part to slide its material, the square sizes it, the circle turns it. Click to finish."
            } else if wears {
                "Slide, size and turn the selected part's material: every pattern and picture in it together"
            } else {
                "Select a part with a material first"
            },
            &self.key(shortcuts::Action::PlaceMaterial),
        )
        .clicked()
        {
            match (placing, active) {
                (true, _) => {
                    self.material_gizmo.disarm();
                    self.project.status = "Material placement finished".into();
                }
                (false, Some(node)) if wears => self.toggle_material_gizmo(node),
                _ => {}
            }
        }
    }

    /// Grid, angle and vertex snapping for the transform gizmo.
    fn snapping_controls(&mut self, ui: &mut egui::Ui) {
        let mut snap = self.gizmo.snapping.grid.is_some();
        if ui.add(crate::field::Checkbox::new(&mut snap, "Grid snap")).changed() {
            self.gizmo.snapping.grid = snap.then_some(1.0);
        }
        if let Some(step) = &mut self.gizmo.snapping.grid {
            ui.add(egui::DragValue::new(step).speed(0.1).range(0.001..=1000.0));
        }
        let mut angle = self.gizmo.snapping.angle.is_some();
        if ui.add(crate::field::Checkbox::new(&mut angle, "Angle snap")).changed() {
            self.gizmo.snapping.angle = angle.then_some(15f32.to_radians());
        }

        // §5's vertex snapping. The gizmo has implemented it since M1 —
        // resolved against the grabbed node and applied as one rigid shift
        // to the whole selection, so the parts do not come apart — and the
        // field was only ever `None`, so no drag ever snapped to anything.
        let mut vertex = self.gizmo.snapping.vertex_within.is_some();
        if ui
            .add(crate::field::Checkbox::new(&mut vertex, "Vertex snap"))
            .on_hover_text(
                "While dragging, land on the nearest vertex within the \
                 radius. The whole selection shifts together, so parts \
                 stay in their arrangement.",
            )
            .changed()
        {
            // A radius, not a toggle: "nearest vertex" with no bound would
            // teleport a part across the scene to whatever happened to be
            // closest. Scaled to the scene so it means the same thing on a
            // watch and on a car.
            let extent = tequila_scene::snapshot::visible_bounds(self.project.document())
                .diagonal()
                .length();
            let radius = if extent > 0.0 { extent * 0.02 } else { 0.1 };
            self.gizmo.snapping.vertex_within = vertex.then_some(radius);
        }
        if let Some(radius) = &mut self.gizmo.snapping.vertex_within {
            ui.add(
                egui::DragValue::new(radius)
                    .speed(0.01)
                    .range(1e-4..=1e6)
                    .max_decimals(4),
            )
            .on_hover_text("Snap radius, in metres.");
        }
    }

    /// §5's numeric entry, in absolute world coordinates.
    fn transform_panel(&mut self, ui: &mut egui::Ui) {
        let Some(node) = self.project.selection.active() else {
            return;
        };
        let Some(current) = self.project.document().tree.get(node).map(|n| n.transform) else {
            return;
        };
        let name = self
            .project
            .document()
            .tree
            .get(node)
            .map(|n| n.name.clone())
            .unwrap_or_default();

        // Whose it is, at the title's right: the page shows one part's
        // place at a time, and a selection of many moves by the gizmo.
        crate::field::Fold::new("Position").id_salt("scene-position").aside(name).default_open(true).show(ui, |ui| {

            // The fields take §1.2's units and expressions: a position
            // typed as `2.5in` from a drawing, or `= 120/2` when somebody
            // is halving a dimension. They read in the unit the scene
            // shows lengths in, so a suffix converts into that, and the
            // position itself is in metres, like every length.
            let shown = self.project.document().units.shown();
            let per_unit = shown.to_metres() as f32;
            let unit = numeric::Unit::from_scene(shown);
            let mut position = current.point(Vec3::ZERO) / per_unit;
            let before = position;
            let mut committed = false;
            // Each axis named in its field and in the gizmo's colour for it, the
            // three sharing the row: three bare numbers said neither which was
            // which nor what they were of.
            ui.horizontal(|ui| {
                let gap = ui.spacing().item_spacing.x;
                let width = ((ui.available_width() - gap * 2.0) / 3.0).max(40.0);
                for (axis, value) in ["X", "Y", "Z"].into_iter().zip([&mut position.x, &mut position.y, &mut position.z]) {
                    let field = ui
                        .add_sized([width, 26.0], numeric::drag_value(value, unit).speed(0.01).prefix(format!("{axis}  ")))
                        .on_hover_text(format!("Where the part is along {axis}, in the scene's unit. Drag, or click and type a number, a length with its unit (2.5in) or = and a sum."));
                    // Dragging the field is one interaction; releasing it,
                    // or committing a typed number, ends it. Without this
                    // two values typed in turn become one undo step and
                    // the first is silently lost.
                    committed |= field.drag_stopped() || field.lost_focus();
                }
            });
            if position != before {
                // From what changed, so an axis nobody touched does not
                // move by the rounding of a round trip through the unit.
                let offset = (position - before) * per_unit;
                if let Some(transform) = tequila_core::math::Transform::from_matrix(
                    tequila_core::math::Mat4::translation(offset) * current.matrix,
                ) {
                    let _ = self.project.apply(Command::set_transform(node, transform));
                }
            }
            if committed {
                self.project.end_interaction();
            }

            ui.horizontal(|ui| {
                if ui
                    .button("Drop to floor")
                    .on_hover_text("Lower or raise the part until it rests on the floor")
                    .clicked()
                {
                    if let Some(transform) = tequila_scene::gizmo::snap_to_ground(
                        self.project.document(),
                        node,
                        0.0,
                    ) {
                        let _ = self.project.apply(Command::set_transform(node, transform));
                    }
                }
                if ui
                    .button("Reset")
                    .on_hover_text("Put the part back where, and how, it came in: no move, turn or scale")
                    .clicked()
                {
                    let _ = self.project.apply(Command::set_transform(
                        node,
                        tequila_core::math::Transform::IDENTITY,
                    ));
                }
            });

            let options = [
                (PivotMode::BoundingBoxCenter, "Middle"),
                (PivotMode::Origin, "Origin"),
                (PivotMode::Corner, "Corner"),
                (PivotMode::Custom, "Custom"),
            ];
            crate::field::row(ui, "Turn about", |ui| theme::segmented(ui, &mut self.gizmo.pivot_mode, &options))
                .response
                .on_hover_text(
                    "The point the gizmo turns and scales the part about: the middle of its box, the model's own origin,                  a corner of its box, or a point you place.",
                );
            let has_custom = self
                .project
                .document()
                .tree
                .get(node)
                .is_some_and(|n| n.pivot.is_some());
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(has_custom, egui::Button::new("Clear"))
                        .on_hover_text("Forget the placed point")
                        .on_disabled_hover_text("No point has been placed")
                        .clicked()
                    {
                        let _ = self.project.apply(Command::set_pivot(node, None));
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        theme::note(ui, if has_custom {
                            "Hold Insert and click the model to move the point."
                        } else {
                            "Hold Insert and click the model to place a point."
                        });
                    });
                });
            });
        });
    }

    /// The window's bottom edge: what is selected and what just happened on
    /// the left, the viewport's engine and size on the right. Small and dim:
    /// it is read when looked for, and the viewport's own chip carries the
    /// render's state where the eye already is.
    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let small = |text: String, colour: egui::Color32| egui::RichText::new(text).size(11.5).color(colour);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            let image = &self.image;
            let engine = if image.shading != orchestrator::Shading::Fast {
                render_devices::path_traced(image.engine, &self.orchestrator.view_devices())
            } else if self.gpu_solid() {
                "Graphics card".to_string()
            } else {
                "CPU preview".to_string()
            };
            let (width, height) = view_size_shown(self.gpu_solid(), (image.width, image.height), self.viewport_size, ui.ctx().pixels_per_point());
            icons::tip(
                ui.label(small(format!("{engine} · {width} × {height}"), theme::p().text_faint)),
                "Rendering statistics",
                "Samples, timings and memory, over the viewport",
                &self.key(shortcuts::Action::Statistics),
            );
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                if let Some(job) = self.project.queue().jobs().iter().find(|j| j.state == tequila_scene::render::JobState::Rendering) {
                    let label = format!("Export {:.0}% · {}", render_window::progress(job) * 100.0, job.message);
                    if ui
                        .add(egui::Label::new(small(label, theme::p().busy)).sense(egui::Sense::click()))
                        .on_hover_text("Show the render's live preview and progress")
                        .clicked()
                    {
                        self.render_window.show_progress();
                    }
                }
                // §4.1 requires the selection level to be shown.
                let selection = self.project.selection.summary(self.project.document());
                ui.label(small(selection, theme::p().text_dim));
                if !self.project.status.is_empty() {
                    let status = self.project.status.clone();
                    ui.add(egui::Label::new(small(status.clone(), theme::p().text_dim)).truncate())
                        .on_hover_text(status);
                } else {
                    // Nothing to report: one of the things worth knowing,
                    // a new one every little while.
                    let tick = (ui.input(|i| i.time) / 40.0) as usize;
                    let tip = TIPS[tick % TIPS.len()];
                    ui.add(egui::Label::new(small(format!("Tip: {tip}"), theme::p().text_faint)).truncate());
                }
            });
        });
    }

    /// §4.5: "On crash, offer to replay the journal onto the last saved
    /// state." Offered, not done automatically — replaying onto the wrong
    /// document would make a mess the user did not ask for.
    fn recovery_window(&mut self, ctx: &egui::Context) {
        let sessions = self.recoverable.clone();
        let mut dismiss = false;
        let mut recovered = false;

        let p = theme::p();
        egui::Window::new("Recover unsaved work")
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .frame(egui::Frame::window(&ctx.style()).inner_margin(egui::Margin::same(18.0)))
            .show(ctx, |ui| {
                ui.set_width(440.0);
                ui.horizontal(|ui| {
                    let (badge, _) = ui.allocate_exact_size(egui::Vec2::splat(36.0), egui::Sense::hover());
                    theme::badge(ui.painter(), badge, icons::Icon::History, p.busy);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.label(egui::RichText::new("Recover unsaved work").font(theme::strong(15.0)).color(p.text));
                        ui.label(
                            egui::RichText::new("Tequila did not shut down cleanly, and kept what you had not saved.")
                                .size(12.0)
                                .color(p.text_dim),
                        );
                    });
                });
                ui.add_space(12.0);
                for session in &sessions {
                    // The person's project by name; the file recovery
                    // continues from can be an auto-save snapshot whose
                    // name means nothing to them.
                    let describes = match session.project.as_ref().or(session.document.as_ref()) {
                        Some(path) if session.project.is_some() => path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| path.display().to_string()),
                        _ => "an unsaved project".to_string(),
                    };
                    let later = match session.commands {
                        0 => String::new(),
                        1 => ", plus 1 later change".to_string(),
                        n => format!(", plus {n} later changes"),
                    };
                    let title = {
                        let mut chars = describes.chars();
                        chars.next().map(|c| c.to_uppercase().chain(chars).collect::<String>()).unwrap_or_default()
                    };
                    let detail = match session.snapshot_time {
                        Some(when) => format!("Auto-saved at {}{later}", crate::clock::clock_of(when)),
                        None => format!(
                            "{} unsaved change{}",
                            session.commands,
                            if session.commands == 1 { "" } else { "s" }
                        ),
                    };
                    egui::Frame::none()
                        .fill(p.card)
                        .stroke(egui::Stroke::new(1.0_f32, p.line))
                        .rounding(10.0)
                        .inner_margin(egui::Margin::symmetric(14.0, 12.0))
                        .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 1.0;
                                ui.label(egui::RichText::new(title).font(theme::strong(13.0)).color(p.text));
                                ui.label(egui::RichText::new(detail).size(12.0).color(p.text_dim));
                            });
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                if icons::labelled(ui, icons::Icon::History, "Recover", true).clicked() {
                                    dismiss = self.recover_session(session);
                                    recovered |= dismiss;
                                }
                                if icons::tip(
                                    icons::labelled(ui, icons::Icon::Close, "Discard", false),
                                    "Discard",
                                    "Forget these changes. Your saved project file is not touched.",
                                    "",
                                )
                                .clicked()
                                {
                                    // The journal and the auto-save snapshot only.
                                    // The user's own project file is never touched:
                                    // "discard the unsaved work" must not mean
                                    // "delete what was saved".
                                    if let Some(directory) = session.journal.parent() {
                                        tequila_format::journal::forget(directory, &session.id);
                                    }
                                    dismiss = true;
                                }
                            });
                        });
                    });
                    ui.add_space(6.0);
                }
                ui.add_space(2.0);
                // A row, not the rest of the window: a right-to-left layout
                // given the window's space takes all of its height.
                ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), 24.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(egui::Button::new(egui::RichText::new("Ignore for now").color(p.text_dim)).frame(false))
                        .on_hover_text("Ask again the next time Tequila starts")
                        .clicked()
                    {
                        dismiss = true;
                    }
                });
            });

        if dismiss {
            self.recoverable.clear();
            self.start_screen.open |= self.start_screen_after_recovery && !recovered;
            self.start_screen_after_recovery = false;
        }
    }

    /// Bring back a crashed session's work: open what its journal continues
    /// from, replay the journal onto that, and only then forget the crashed
    /// session's files. False, leaving the prompt up, when it could not be
    /// done; nothing is deleted then.
    fn recover_session(&mut self, session: &tequila_format::journal::Recoverable) -> bool {
        // Recovery replaces the open document: the prompt is not modal, and
        // a project opened since launch may have edits of its own.
        if !self.confirm_unsaved() {
            return false;
        }
        // The journal holds the commands since the last save or auto-save,
        // so they are replayed onto that same file. Onto anything else they
        // build a scene that never existed.
        let base = session.document.clone().or(session.snapshot.clone());
        match &base {
            Some(base) => {
                if let Err(error) = self.project.open(base) {
                    self.project.status = format!("Nothing was recovered: {} would not open ({error})", base.display());
                    self.toasts.warn(self.project.status.clone());
                    return false;
                }
            }
            // Never saved and never auto-saved: the session started from the
            // starter scene, as every session does - not from whatever this
            // one has open now.
            None => self.project.reset_to(starter_document()),
        }
        if let Err(error) = self.project.recover(&session.journal) {
            self.project.status = format!("Nothing was recovered: {error}");
            self.toasts.warn(self.project.status.clone());
            return false;
        }
        // Recovered into this session, which has snapshotted it: the crashed
        // session's files have done their job. Left in place, the same
        // session was offered again on the next launch.
        if let Some(directory) = session.journal.parent() {
            tequila_format::journal::forget(directory, &session.id);
        }
        if base.is_none() || base == session.snapshot {
            // An auto-save snapshot is not the file the person was editing:
            // Save asks where to put it rather than overwriting the snapshot,
            // and closing asks before throwing it away, however few commands
            // the journal added to it.
            self.project.path = None;
            self.project.mark_unsaved();
        }
        // The recovered document's camera, as opening a project adopts it;
        // the viewport would otherwise write the old view over it next frame.
        self.camera.adopt(self.project.camera());
        self.submit();
        true
    }

    /// §6's bindings that are not tied to the viewport.
    fn global_hotkeys(&mut self, ctx: &egui::Context) {
        // Undo, redo and save pressed in a window of its own: they mean the
        // same there as here, and only here is there a project to save.
        // But not the press that chose a shortcut's key in Preferences.
        let passed_on = windows::take_keys(ctx);
        let swallowed = self.preferences.swallows_keys();
        for key in passed_on.into_iter().filter(|_| !swallowed) {
            match key {
                windows::Shared::Undo => self.undo(),
                windows::Shared::Redo => self.redo(),
                windows::Shared::Save => match self.project.path.clone() {
                    Some(path) => self.save_to(&path),
                    None => self.ask_for_file(Action::SaveAs),
                },
            }
        }
        // Not while a text field has focus, or typing "w" in a rename box
        // switches the gizmo mode.
        if ctx.memory(|m| m.focused().is_some()) {
            return;
        }
        // A key being chosen in Preferences › Keyboard is that key, not
        // what it does.
        if self.preferences.choosing_key() {
            return;
        }
        // Over the graph editor or the UV editor, their own keys mean a node
        // or a label, not a part: only undo, redo and save reach through,
        // which mean the same everywhere. Undo stopped working altogether
        // over the graph editor before this.
        // The same while the view is drawn on, where a key is the drawing's.
        let elsewhere = self.graph_editor.hovered || self.uv_editor.hovered || self.sketch.on();
        // The actions this frame's keys give, as Preferences › Keyboard has
        // them (`shortcuts`).
        let mut actions = self.shortcuts.pressed(ctx);
        // §6.2 records this conflict and its resolution: one key is both
        // Rotate and "background = Environment" (`E`, unless changed). The
        // gizmo wins when there is something to rotate, because that is
        // what the key was pressed for in every case where both are possible.
        if actions.contains(&shortcuts::Action::GizmoRotate) && actions.contains(&shortcuts::Action::BackgroundEnvironment) {
            let loser = if self.project.selection.active().is_some() { shortcuts::Action::BackgroundEnvironment } else { shortcuts::Action::GizmoRotate };
            actions.retain(|action| *action != loser);
        }
        for action in actions {
            match action {
                shortcuts::Action::Undo if self.sketch.on() => self.sketch.undo(),
                shortcuts::Action::Redo if self.sketch.on() => self.sketch.redo(),
                _ if !elsewhere || action.info().everywhere => self.perform(ctx, action),
                _ => {}
            }
        }
    }

    /// An action's keys as they are now, for a tooltip's key caps.
    pub(crate) fn key(&self, action: shortcuts::Action) -> String {
        self.shortcuts.shown(action)
    }

    /// The same in this computer's words, for a line of text.
    pub(crate) fn key_text(&self, action: shortcuts::Action) -> String {
        theme::keys(&self.shortcuts.shown(action))
    }

    /// Carry out what a key asked for.
    pub(crate) fn perform(&mut self, ctx: &egui::Context, action: shortcuts::Action) {
        use shortcuts::Action as Key;
        match action {
            Key::Undo => self.undo(),
            Key::Redo => self.redo(),
            // Ctrl+A selects everything and Ctrl+Shift+A nothing, as in
            // Photoshop and Illustrator; Esc deselects too.
            Key::SelectAll => {
                let mut selection = std::mem::take(&mut self.project.selection);
                selection.select_all(self.project.document());
                self.project.selection = selection;
            }
            Key::DeselectAll => self.project.selection.clear(),
            Key::Duplicate => self.duplicate_selection(),
            Key::CopyMaterial => self.copy_selected_material(),
            Key::PasteMaterial => self.paste_onto_selection(),
            Key::Group => {
                let nodes: Vec<_> = self.project.selection.nodes().collect();
                if nodes.len() >= 2 {
                    let _ = self.project.apply(Command::Group { nodes, name: "Group".into() });
                }
            }
            Key::Delete => {
                let nodes: Vec<_> = self.project.selection.nodes().collect();
                if !nodes.is_empty() {
                    let _ = self.project.apply(Command::DeleteNodes { nodes });
                }
            }
            // On a Mac, Cmd+H is the system's: it hides the application
            // before Tequila sees it, so the default there is Control+H.
            Key::HideSelection => self.hide_selection(),
            Key::UnhideAll => self.unhide_all(),
            Key::Isolate => self.isolate_selection(),
            Key::GizmoAll => self.gizmo.mode = GizmoMode::Universal,
            Key::GizmoMove => self.gizmo.mode = GizmoMode::Move,
            Key::GizmoRotate => self.gizmo.mode = GizmoMode::Rotate,
            Key::GizmoScale => self.gizmo.mode = GizmoMode::Scale,
            Key::PlaceMaterial => match self.project.selection.active() {
                Some(node) => self.toggle_material_gizmo(node),
                None => self.toasts.info("Select a part first: its material is what moves"),
            },
            Key::FrameSelection => self.frame(false),
            Key::FrameAll => self.frame(true),
            Key::ViewFront | Key::ViewBack | Key::ViewLeft | Key::ViewRight | Key::ViewTop | Key::ViewBottom | Key::ViewIsometric => {
                let view = match action {
                    Key::ViewFront => StandardView::Front,
                    Key::ViewBack => StandardView::Back,
                    Key::ViewLeft => StandardView::Left,
                    Key::ViewRight => StandardView::Right,
                    Key::ViewTop => StandardView::Top,
                    Key::ViewBottom => StandardView::Bottom,
                    _ => StandardView::Isometric,
                };
                self.camera.set_standard_view(view);
                self.submit();
            }
            // Z steps through the four views, as Blender's pie offers them.
            Key::NextShading => {
                let next = self.view_mode.next();
                self.set_view_mode(next);
            }
            // D for display mode. Toggling rather than cycling: there are two,
            // and one key that goes back where it came from is what makes it
            // usable as a glance — hold the scene still, tap D, see the real
            // thing, tap D again.
            Key::RenderedAndBack => {
                let back = self.last_preview_mode;
                if self.view_mode == view_mode::ViewMode::Rendered {
                    self.set_view_mode(back);
                } else {
                    self.last_preview_mode = self.view_mode;
                    self.set_view_mode(view_mode::ViewMode::Rendered);
                }
            }
            Key::Statistics => self.show_hud = !self.show_hud,
            // The selection's outline and the gizmo, shown or hidden, to see
            // a selected part as it is. A notice says so, as nothing else on
            // screen would say why the gizmo has gone.
            Key::SelectionOutline => {
                let on = !self.show_selection_outline;
                self.set_selection_outline(on);
                let keys = theme::keys(&self.shortcuts.shown(action));
                self.toasts.info(if on { "Selection outline shown".to_string() } else { format!("Selection outline hidden: {keys} shows it again") });
            }
            Key::Gizmo => {
                let on = !self.show_gizmo;
                self.show_gizmo = on;
                let keys = theme::keys(&self.shortcuts.shown(action));
                self.toasts.info(if on { "Gizmo shown".to_string() } else { format!("Gizmo hidden: {keys} shows it again") });
            }
            // O shows and hides the composition guides and Shift+O turns the
            // one-sided ones, as a photo editor's crop overlay does.
            Key::Guides => {
                if self.presenting.is_none() {
                    self.guides.toggle();
                    self.guides_changed();
                }
            }
            Key::TurnGuides => {
                if self.presenting.is_none() && self.guides.turn() {
                    self.guides_changed();
                }
            }
            Key::FullViewport => self.full_viewport = !self.full_viewport,
            // P saves what the viewport shows, as KeyShot's P does; Shift+P
            // pauses it, which P did before.
            Key::PauseViewport => self.viewport_paused = !self.viewport_paused,
            Key::Screenshot => self.take_screenshot(),
            // F5 presents, as it does a slide show.
            Key::Present => {
                if self.presenting.is_none() {
                    self.start_presentation();
                }
            }
            Key::BackgroundEnvironment => self.set_background(tequila_scene::document::BackgroundMode::Environment),
            Key::BackgroundColour => self.set_background(tequila_scene::document::BackgroundMode::Color),
            Key::BackgroundBackplate => self.set_background(tequila_scene::document::BackgroundMode::Backplate),
            Key::Inspector => self.show_project = !self.show_project,
            Key::Library => self.toggle_library(ctx.screen_rect().width()),
            // §6's binding for Studios.
            Key::Snapshots => {
                self.project_tab = ProjectTab::Studios;
                self.show_project = true;
            }
            // The key every game and most editors open their console with.
            Key::Console => self.console.toggle(),
            Key::RenderWindow => self.render_window.open = true,
            Key::Preferences => self.preferences.show(),
            Key::NewProject => self.new_project(),
            Key::OpenProject => self.ask_for_file(Action::Open),
            Key::Save => match self.project.path.clone() {
                Some(path) => self.save_to(&path),
                None => self.ask_for_file(Action::SaveAs),
            },
            Key::SaveAs => self.ask_for_file(Action::SaveAs),
            Key::Import => self.ask_for_file(Action::Import),
        }
    }

    /// The outline the viewport rings, as the selection or a material being
    /// dragged in asks, told to the renderer when it changes.
    fn refresh_outline(&mut self) {
        // The outline follows the selection, and a selection change must not
        // restart the render — so it rides the same display-only channel the
        // image style does. Selecting a group outlines every part under it,
        // because the group is not itself anything the camera can see.
        if self.dragging.is_some() {
            // A drag in progress outlines what the drop would affect instead
            // of what is selected. Showing both at once would put two rings on
            // screen with no way to tell which one the mouse button is about
            // to act on.
            self.outline_key = None;
            self.outlined = self.drag_highlight.clone();
            self.orchestrator.set_selection(self.outlined.clone());
        } else {
            // Worked out when the selection or the scene changes, not every
            // frame: a selected group walked every part under it each time.
            let key = (self.project.selection.nodes().collect::<Vec<_>>(), self.project.rebuilds());
            if self.outline_key.as_ref() != Some(&key) {
                // Hidden (Shift+H), nothing is ringed, and the selection
                // stays. A material being dragged in, above, is still
                // outlined where it would land: that is the drop's, not the
                // selection's.
                self.outlined = if self.show_selection_outline {
                    key.0
                        .iter()
                        .flat_map(|&node| self.project.document().tree.descendants_and_self(node))
                        .filter_map(|node| self.project.mapping().instance_of(node))
                        .map(|instance| instance.0)
                        .collect()
                } else {
                    Vec::new()
                };
                self.orchestrator.set_selection(self.outlined.clone());
                self.outline_key = Some(key);
            }
        }
    }

    /// The selection's outline shown or hidden (Shift+H, View › Selection
    /// outline). The selection stays, and with it the material panel.
    pub(crate) fn set_selection_outline(&mut self, on: bool) {
        self.show_selection_outline = on;
        // Worked out again at the next frame.
        self.outline_key = None;
    }

    /// The viewport's own denoising on or off (its toolbar's switch): saved
    /// with the project, a step to undo as the render's switch is, and shown
    /// at once without a sample lost (`orchestrator`).
    fn set_preview_denoise(&mut self, on: bool) {
        let mut settings = self.project.render_settings().clone();
        if settings.preview_denoise == on {
            return;
        }
        settings.preview_denoise = on;
        let _ = self.project.apply(Command::SetRenderSettings { settings: Box::new(settings) });
        self.project.status = if on { "The viewport is denoised".into() } else { "The viewport shows its raw samples".into() };
        self.submit();
    }

    /// P, the viewport toolbar's camera and View › Screenshot: the
    /// viewport's picture as it shows now, saved as a PNG into the
    /// screenshot folder (`screenshot`). The renderer's image straight
    /// away, without the selection's outline; the graphics card's Solid as
    /// its next frame draws it.
    pub(crate) fn take_screenshot(&mut self) {
        if self.gpu_solid() {
            self.screenshot_waiting = true;
            self.screenshot_drawn = false;
            return;
        }
        let pixels = self.image.without_outline();
        let (width, height) = (self.image.width, self.image.height);
        self.save_screenshot(width, height, &pixels);
    }

    /// A Screenshot of the graphics card's Solid, once a frame drawn for it
    /// has been read back; or the renderer's picture, if the view stopped
    /// being the graphics card's before one was.
    fn finish_screenshot(&mut self) {
        if !self.screenshot_waiting {
            return;
        }
        if let Some(image) = self.solid.take_capture() {
            self.screenshot_waiting = false;
            let rgba: Vec<u8> = image.pixels.iter().flat_map(|p| p.to_array()).collect();
            self.save_screenshot(image.width(), image.height(), &rgba);
        } else if !self.gpu_solid() {
            self.screenshot_waiting = false;
            self.take_screenshot();
        } else if self.screenshot_drawn && !self.solid.usable() {
            // The card failed on the frame: the processor draws from now on.
            self.screenshot_waiting = false;
            self.toasts.warn("The screenshot could not be taken: the graphics card stopped drawing the view");
        }
    }

    fn save_screenshot(&mut self, width: usize, height: usize, rgba: &[u8]) {
        let project = crate::render_window::project_name(&self.project.document().meta.name, self.project.path.as_deref());
        let stem = screenshot::file_stem(&project, &today(), &now());
        let folder = self.screenshots.folder();
        match screenshot::save(&folder, &stem, width, height, rgba) {
            Ok(path) => {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                self.toasts.info_with(format!("Screenshot saved: {name}"), "Open folder", toast::Action::Reveal(path.clone()));
                self.last_screenshot = Some(path);
            }
            Err(error) => self.toasts.warn(format!("The screenshot could not be saved: {error}")),
        }
    }

    /// The composition guides as just changed, kept for the next session.
    pub(crate) fn keep_guides(&self) -> Result<(), String> {
        match &self.guides_file {
            Some(file) => self.guides.save(file),
            None => Ok(()),
        }
    }

    /// The inspector against its rail. The sections' order is lent to the
    /// frame, and kept the moment a drag or a menu changes it: written to
    /// `sections.txt` then, not when Tequila closes, so a crash keeps it as
    /// well as a restart does.
    fn inspector_panel(&mut self, ctx: &egui::Context) {
        sections::install(ctx, &self.sections);
        egui::SidePanel::right("project")
            .default_width(340.0)
            .width_range(320.0..=420.0)
            .frame(egui::Frame::none().fill(theme::p().panel).inner_margin(egui::Margin { left: 14.0, right: 10.0, top: 0.0, bottom: 0.0 }))
            .show(ctx, |ui| profile::time("ui: inspector", || self.project_panel(ui)));
        if let Some(store) = sections::take_changed(ctx) {
            self.sections = store;
            self.keep_sections();
        }
    }

    /// The inspector's section orders kept, or a warning.
    pub(crate) fn keep_sections(&mut self) {
        if let Some(file) = &self.sections_file {
            if let Err(error) = self.sections.save(file) {
                self.toasts.warn(format!("The order of the inspector's sections could not be kept: {error}"));
            }
        }
    }

    /// The composition guides changed by the person: kept, or a warning.
    fn guides_changed(&mut self) {
        if let Err(error) = self.keep_guides() {
            self.toasts.warn(format!("The composition guides could not be kept: {error}"));
        }
    }

    /// The render's shape, width over height, for the guides' pictures.
    fn render_aspect(&self) -> f32 {
        let settings = self.project.render_settings();
        settings.width.max(1) as f32 / settings.height.max(1) as f32
    }

    fn save_to(&mut self, path: &std::path::Path) {
        if let Err(error) = self.project.save_with_preview(path, start_screen::picture_of(&self.image)) {
            self.project.status = error.to_string();
            rfd::MessageDialog::new()
                .set_title("Could not save project")
                .set_description(&self.project.status)
                .set_level(rfd::MessageLevel::Error)
                .show();
            return;
        }
        self.remember_recent(path);
        self.start_screen.refresh(path);
        self.plugin_event("saved", path);
    }

    /// Put `path` first in File → Open recent.
    fn remember_recent(&mut self, path: &std::path::Path) {
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        self.recent = recent::with(&self.recent, &path, self.prefs.recent_projects);
        if let Some(file) = &self.recent_file {
            recent::write(file, &self.recent);
        }
    }

    /// Take `path` out of File → Open recent: it is gone, or asked to go.
    fn forget_recent(&mut self, path: Option<&std::path::Path>) {
        self.recent = match path {
            Some(path) => recent::without(&self.recent, path),
            None => Vec::new(),
        };
        if let Some(file) = &self.recent_file {
            recent::write(file, &self.recent);
        }
    }

    /// File → New project: the starter scene, as a launch has it, after
    /// asking about unsaved work.
    fn new_project(&mut self) {
        if !self.confirm_unsaved() {
            return;
        }
        self.start_new_project();
    }

    /// The starter scene, whatever there was: for File → New project once
    /// it has asked, and a script's `new` once it has settled unsaved work.
    pub(crate) fn start_new_project(&mut self) {
        self.imports.clear();
        self.project.start_new(starter_document());
        self.camera = OrbitCamera::framing(
            Vec3::new_y(tequila_scene::demo::STARTER_RADIUS),
            tequila_scene::demo::STARTER_RADIUS * 1.25,
            self.aspect(),
        );
        self.sync_viewport_camera();
        self.project.mark_clean();
        self.submit();
        self.project.status = "New project".into();
    }

    /// Open the project at `path`, whatever is open now: for File → Open
    /// once it has asked about unsaved work, and a script's `open`.
    pub(crate) fn open_project(&mut self, path: &std::path::Path) -> Result<(), String> {
        self.project.open(path).map_err(|e| e.to_string())?;
        // Opening a project restores its composition. Framing all geometry
        // here overwrote the saved active camera, especially badly for large
        // studio floors.
        self.camera.adopt(self.project.camera());
        self.submit();
        self.remember_recent(path);
        self.plugin_event("opened", path);
        Ok(())
    }

    /// A scene read from another renderer's file, put up as a new project:
    /// unsaved, with no file of its own yet, looking through the camera
    /// the scene was saved with. What came in approximated is said as an
    /// import's warnings are.
    fn adopt_scene(&mut self, pending: &PendingImport, document: tequila_scene::SceneDocument, report: &tequila_import::ImportReport) {
        let (parts, materials, cameras) = (
            document.tree.iter().filter(|n| matches!(n.kind, tequila_scene::tree::NodeKind::Part { .. })).count(),
            document.materials.len(),
            document.cameras.len(),
        );
        self.imports.clear();
        self.project.start_new(document);
        self.camera.adopt(self.project.camera());
        self.sync_viewport_camera();
        // Nothing has been done to it yet: closing it asks nothing, and the
        // scene's own file is still where it was.
        self.project.mark_clean();
        self.submit();
        self.plugin_event("opened", &pending.path);
        self.project.status = format!("Opened {}: {parts} parts, {materials} materials, {cameras} cameras", pending.name);
        if let Some(warning) = report.warnings.first() {
            self.project.status = format!("{}. {warning}", self.project.status);
        }
        if report.warnings.len() > 1 {
            self.console.notes(&format!("{} came in with these notes:", pending.name), &report.warnings);
            self.toasts.info(format!("{} came in with {} notes on what was approximated; the console lists them", pending.name, report.warnings.len()));
        }
    }

    /// The start screen while it is up, and what was chosen on it.
    fn start_screen_window(&mut self, ctx: &egui::Context) {
        if !self.start_screen.open {
            return;
        }
        let mut appearance = theme::appearance();
        let mut show = !appearance.start_screen_hidden;
        let newer = self.updates.newer();
        let choice = self.start_screen.show(ctx, &self.recent, &mut show, newer);
        if show == appearance.start_screen_hidden {
            appearance.start_screen_hidden = !show;
            theme::set_appearance(ctx, appearance, true);
        }
        match choice {
            Some(start_screen::Choice::New) => self.new_project(),
            Some(start_screen::Choice::Open) => self.ask_for_file(Action::Open),
            Some(start_screen::Choice::Import) => self.ask_for_file(Action::Import),
            Some(start_screen::Choice::Recent(path)) => self.open_recent(path),
            Some(start_screen::Choice::Forget(path)) => self.forget_recent(Some(&path)),
            Some(start_screen::Choice::Sample(path)) => self.open_sample(&path),
            Some(start_screen::Choice::Update) => self.updates.open_window(),
            None => {}
        }
    }

    /// Help > Check for updates while it is open, the quiet look's news,
    /// and an update to install.
    fn updates_window(&mut self, ctx: &egui::Context) {
        let act = self.updates.window(ctx);
        let platform = update::Platform::this();
        if let Some(version) = self.updates.found.take() {
            let does = if platform.install_closes() { "installs" } else { "fetches" };
            self.toasts.info(format!("Tequila {version} is out: Help, Update to {version} {does} it"));
        }
        if let Some(update::Act::Install(file)) = act {
            // Saved or let go first: the installer closes Tequila. Showing a
            // portable copy's zip does not.
            if platform.install_closes() && !self.confirm_unsaved() {
                return;
            }
            match update::install(&file, platform) {
                Ok(true) => self.quit_requested = true,
                Ok(false) => {
                    self.updates.open = false;
                    self.project.status = platform.install_label().1.to_string();
                }
                Err(error) => self.toasts.warn(format!("The update could not start: {error}")),
            }
        }
    }

    /// A sample, opened as a new project: saving it asks where, so the
    /// shipped file stays as it was, and it is not a recent project.
    fn open_sample(&mut self, path: &std::path::Path) {
        if !self.confirm_unsaved() {
            return;
        }
        match self.project.open(path) {
            Ok(()) => {
                self.project.path = None;
                self.camera.adopt(self.project.camera());
                self.submit();
                let name = path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                self.project.status = format!("The {name} sample, as a new project");
            }
            Err(error) => self.toasts.warn(format!("The sample could not be opened: {error}")),
        }
    }

    /// A recent project, opened - or, gone, taken off the list.
    fn open_recent(&mut self, path: std::path::PathBuf) {
        if !path.is_file() {
            self.toasts.warn(format!("{} is no longer there", path.display()));
            self.forget_recent(Some(&path));
            return;
        }
        self.handle_file(Action::Open, path);
    }

    /// A cancelled dialog or failed write must keep the current project open.
    /// The crash journal at the end: discarded when the close was agreed to
    /// or nothing was unsaved, kept otherwise. A Mac ends an application
    /// from the Dock's Quit, or on logging out, without its window ever
    /// being asked to close; the "Save your changes?" question never came,
    /// and discarding the journal then lost the work for good.
    fn end_session(&mut self) {
        if self.project.has_unsaved_changes() && !(self.close_approved || self.quit_requested) {
            self.project.keep_for_recovery();
        } else {
            self.project.close();
        }
    }

    /// Fit the window to its screen, once the screen's size is known: the
    /// first size suits a desktop monitor and runs off a 13-inch laptop's,
    /// title bar and Dock or taskbar included.
    fn fit_to_screen(&mut self, ctx: &egui::Context) {
        let (monitor, inner) = ctx.input(|i| (i.viewport().monitor_size, i.viewport().inner_rect));
        let (Some(monitor), Some(inner)) = (monitor, inner) else {
            // A screen whose size never comes is maximized all the same.
            self.fit_waits += 1;
            if self.fit_waits >= FIT_WAITS_AT_MOST {
                self.fitted = true;
                if self.maximize_on_fit {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
                }
            }
            return;
        };
        self.fitted = true;
        for command in startup_window(inner.size(), monitor, self.maximize_on_fit) {
            ctx.send_viewport_cmd(command);
        }
    }

    fn confirm_unsaved(&mut self) -> bool {
        if !self.project.has_unsaved_changes() {
            return true;
        }
        match rfd::MessageDialog::new()
            .set_title("Save your changes?")
            .set_description("Save changes to the current project?\n\nYes: save your work.\nNo: discard unsaved changes.\nCancel: keep working.")
            .set_buttons(rfd::MessageButtons::YesNoCancel)
            .set_level(rfd::MessageLevel::Warning)
            .show() {
                rfd::MessageDialogResult::Yes => {
                    match self.project.path.clone() {
                        Some(path) => self.save_to(&path),
                        None => self.ask_for_file(Action::SaveAs),
                    }
                    !self.project.has_unsaved_changes()
                }
                rfd::MessageDialogResult::No => true,
                _ => false,
            }
    }

    fn confirm_close(&mut self) -> bool {
        if self.batch.is_running()
            && rfd::MessageDialog::new()
                .set_title("A render is still running")
                .set_description("Closing Tequila will stop the current render. Close anyway?")
                .set_buttons(rfd::MessageButtons::YesNo)
                .set_level(rfd::MessageLevel::Warning)
                .show()
                != rfd::MessageDialogResult::Yes
        {
            return false;
        }
        self.confirm_unsaved()
    }

    /// Ask for a path with the platform's own file dialog, then act on it.
    ///
    /// Modal, and deliberately so: it blocks this frame while the dialog is
    /// open. A non-blocking dialog would need the result to arrive on a later
    /// frame through a channel, which is more machinery than an operation the
    /// user is already waiting on deserves. The renderer keeps running on its
    /// own thread throughout, so nothing stops converging.
    fn ask_for_file(&mut self, action: Action) {
        let dialog = rfd::FileDialog::new();
        let chosen = match action {
            Action::Import => dialog
                .set_title("Import model")
                .add_filter("Models", &importable())
                .add_filter("Rhino model", &["3dm"])
                .add_filter("KeyShot scene", &["ksp", "bip"])
                .add_filter("All files", &["*"])
                .pick_file(),
            Action::Open => dialog
                .set_title("Open project")
                .add_filter("Tequila project or KeyShot scene", &["tequila", "freeshot", "ksp", "bip"])
                .add_filter("Tequila project", &["tequila", "freeshot"])
                .add_filter("KeyShot scene", &["ksp", "bip"])
                .pick_file(),
            Action::SaveAs => dialog
                .set_title("Save project as")
                .add_filter("Tequila project", &["tequila"])
                .set_file_name("Untitled.tequila")
                .save_file(),
        };
        let Some(path) = chosen else {
            return;
        };

        self.handle_file(action, path);
    }

    /// Ask for a texture pack and load it onto the selected parts.
    fn pick_texture_pack(&mut self, folder: bool) {
        if let Some(source) = texture_pack::pick(folder) {
            self.load_texture_pack(&source);
        }
    }

    /// Ask for a Substance material and open it onto the selected parts.
    fn pick_substance(&mut self) {
        if let Some(source) = substance::pick() {
            self.load_substance(&source);
        }
    }

    /// A Substance file, as materials: the first on the selected parts, or
    /// only added to the project when nothing is selected.
    fn load_substance(&mut self, source: &std::path::Path) {
        let targets = tequila_scene::apply::parts_of(self.project.document(), self.project.selection.nodes());
        match substance::open(&mut self.project, &mut self.substance, source, targets, None) {
            Ok(opened) => {
                let status = substance::status(&opened);
                self.toasts.info(status.clone());
                self.project.status = status;
                // The Material tab shows its settings.
                if !opened.assigned.is_empty() {
                    self.show_project = true;
                    self.project_tab = ProjectTab::Material;
                }
            }
            Err(error) => {
                self.toasts.warn(error.clone());
                self.project.status = error;
            }
        }
    }

    /// A texture pack, as materials: the first on the selected parts, or
    /// only added to the project when nothing is selected.
    fn load_texture_pack(&mut self, source: &std::path::Path) {
        let targets = tequila_scene::apply::parts_of(self.project.document(), self.project.selection.nodes());
        match texture_pack::load(&mut self.project, source, targets) {
            Ok(loaded) => {
                let status = texture_pack::status(&loaded);
                self.toasts.info(status.clone());
                self.project.status = status;
                // The Material tab shows what was just made.
                if !loaded.assigned.is_empty() {
                    self.show_project = true;
                    self.project_tab = ProjectTab::Material;
                }
            }
            Err(error) => {
                self.toasts.warn(error.clone());
                self.project.status = error;
            }
        }
    }

    /// Files dropped on the window: a model is imported, a project opened
    /// and a texture pack loaded onto the selection. While they hover, a
    /// sign says which.
    fn dropped_files(&mut self, ctx: &egui::Context) {
        let hovering: Vec<std::path::PathBuf> =
            ctx.input(|i| i.raw.hovered_files.iter().filter_map(|f| f.path.clone()).collect());
        let dropped: Vec<std::path::PathBuf> =
            ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        // The Assistant takes what is let go of over its chat, and the
        // window the rest; only asked for while there is a drag.
        let pointer = match &self.scripted_drop {
            Some(drop) => Some(drop.at),
            None if hovering.is_empty() && dropped.is_empty() => None,
            None => drop_point::in_window(ctx),
        };
        let chat = self.assistant.takes_drop(pointer);
        if !hovering.is_empty() {
            // The window is told when a drag begins and ends, but not that
            // it has moved: looked at often enough to follow the hand.
            ctx.request_repaint_after(std::time::Duration::from_millis(33));
        }
        let sign = egui::LayerId::new(egui::Order::Foreground, egui::Id::new("file-drop"));
        if let (true, Some(rect), false) = (chat, self.assistant.panel.rect, hovering.is_empty()) {
            attachments_ui::drop_sign(&ctx.layer_painter(sign), rect, hovering.len(), true);
        } else if let Some(path) = hovering.first() {
            let parts = self.project.selection.nodes().count();
            let text = match texture_pack::classify_drop(path) {
                texture_pack::Dropped::Model => "Drop to import the model".to_string(),
                texture_pack::Dropped::Project => "Drop to open the project".to_string(),
                texture_pack::Dropped::Scene => "Drop to open the KeyShot scene as a new project".to_string(),
                texture_pack::Dropped::TexturePack if parts == 0 => {
                    "Drop to add the texture pack to the project\n(select parts first to put it on them)".to_string()
                }
                texture_pack::Dropped::TexturePack => format!(
                    "Drop to put the texture pack on the {parts} selected part{}",
                    if parts == 1 { "" } else { "s" }
                ),
                texture_pack::Dropped::Material => "Drop to add the material to your library".to_string(),
                texture_pack::Dropped::Substance if parts == 0 => {
                    "Drop to add the Substance material to the project\n(select parts first to put it on them)".to_string()
                }
                texture_pack::Dropped::Substance => format!(
                    "Drop to put the Substance material on the {parts} selected part{}",
                    if parts == 1 { "" } else { "s" }
                ),
                texture_pack::Dropped::Unknown => "Tequila does not open this kind of file".to_string(),
            };
            let painter = ctx.layer_painter(sign);
            let screen = ctx.screen_rect();
            painter.rect_filled(screen, 0.0, egui::Color32::from_black_alpha(150));
            painter.text(
                // Beside the chat rather than across its edge.
                match self.assistant.panel.rect {
                    Some(chat) => egui::pos2((screen.left() + chat.left()) / 2.0, screen.center().y),
                    None => screen.center(),
                },
                egui::Align2::CENTER_CENTER,
                text,
                egui::FontId::proportional(20.0),
                egui::Color32::WHITE,
            );
            if let Some(rect) = self.assistant.panel.rect {
                attachments_ui::drop_sign(&painter, rect, hovering.len(), false);
            }
        }

        if !dropped.is_empty() {
            self.scripted_drop = None;
            if chat {
                self.assistant.attach(dropped);
            } else {
                dropped.into_iter().for_each(|path| self.open_given(path));
            }
        }
        // And on a Mac, what Finder sent while Tequila was running: a file
        // opened with Tequila, wherever the pointer is.
        for path in mac::take_opened() {
            self.open_given(path);
        }
    }

    /// A file handed to Tequila - dropped on the window, named on the command
    /// line, sent by Finder: a model is imported, a project opened, a texture
    /// pack loaded onto the selection and a material added to the library.
    fn open_given(&mut self, path: std::path::PathBuf) {
        match texture_pack::classify_drop(&path) {
            texture_pack::Dropped::Model => self.handle_file(Action::Import, path),
            texture_pack::Dropped::Project | texture_pack::Dropped::Scene => self.handle_file(Action::Open, path),
            texture_pack::Dropped::TexturePack => self.load_texture_pack(&path),
            texture_pack::Dropped::Material => self.import_material_file(&path),
            texture_pack::Dropped::Substance => self.load_substance(&path),
            texture_pack::Dropped::Unknown => {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                self.toasts.warn(format!("Tequila does not open {name}"));
            }
        }
    }

    /// Act on a chosen file, however it was chosen.
    ///
    /// Split out from the dialog so that a path on the command line and a path
    /// picked in a dialog take exactly the same route — including the framing
    /// and the status line, which is the part that would otherwise quietly
    /// differ between the two.
    fn handle_file(&mut self, action: Action, path: std::path::PathBuf) {
        match action {
            // The import dialog, then the import on another thread, which
            // lands through `poll_imports`.
            Action::Import => self.begin_import(path),
            // A KeyShot scene opens as a new project: read and divided on
            // another thread, as an import is; `poll_imports` puts it up.
            Action::Open if tequila_import::is_scene_file(&path) => {
                if !self.confirm_unsaved() {
                    return;
                }
                let (sender, receiver) = std::sync::mpsc::channel();
                let reading = path.clone();
                std::thread::spawn(move || {
                    let opened = tequila_import::open_scene(&reading, tequila_import::step::Tessellation::default());
                    let _ = sender.send(opened.map(|opened| Arrived::Opened(Box::new(opened))));
                });
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                self.project.status = format!("Opening {name}\u{2026}");
                self.imports.push(PendingImport {
                    name,
                    path,
                    receiver,
                    document_epoch: self.project.document_epoch(),
                    update: None,
                    started: std::time::Instant::now(),
                    plan: None,
                });
            }
            Action::Open => {
                if self.confirm_unsaved() {
                    if let Err(error) = self.open_project(&path) {
                        self.project.status = error;
                    }
                }
            }
            // A save dialog does not always append the extension, and a
            // project saved as `Untitled` will not reopen through the filter
            // that only shows `.tequila`.
            Action::SaveAs => {
                let path = if path.extension().is_none() {
                    path.with_extension("tequila")
                } else {
                    path
                };
                self.save_to(&path);
            }
        }
    }

    /// Apply any import that has finished reading. True while some are
    /// still being read, so the frames keep coming until they land.
    fn poll_imports(&mut self) -> bool {
        // A CAD file's surfaces divide for a while: say how far it has got,
        // so a big assembly reads as working rather than stuck.
        // The running time too: OpenCASCADE's percentage can sit still for
        // half a minute on one big part.
        if let (Some(first), Some(progress)) = (self.imports.first(), tequila_import::step::progress()) {
            let seconds = first.started.elapsed().as_secs();
            self.project.status = if progress.total == 0 && progress.read == 0 {
                format!("Reading {}\u{2026} {seconds} s", first.name)
            } else if progress.total == 0 {
                format!("Reading {}: {}% \u{00b7} {seconds} s", first.name, progress.read)
            } else {
                format!(
                    "Importing {}: dividing surfaces, {} of {} faces ({}%) \u{00b7} {seconds} s",
                    first.name,
                    progress.done,
                    progress.total,
                    progress.done * 100 / progress.total.max(1)
                )
            };
        }
        let mut index = 0;
        while index < self.imports.len() {
            if self.imports[index].document_epoch != self.project.document_epoch() {
                let pending = self.imports.remove(index);
                self.project.status = format!("Discarded pending import {} because the project changed", pending.name);
                continue;
            }
            let result = match self.imports[index].receiver.try_recv() {
                Ok(result) => result.map_err(|e| e.to_string()),
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    index += 1;
                    continue;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Err("the import stopped before it finished".to_string())
                }
            };
            let pending = self.imports.remove(index);
            // A scene opened as a project of its own: it takes the place of
            // whatever was open, its own camera in the view.
            let result = match result {
                Ok(Arrived::Opened(opened)) => {
                    let (document, report) = *opened;
                    self.adopt_scene(&pending, document, &report);
                    continue;
                }
                other => other,
            };
            if let Some(roots) = &pending.update {
                let updated = result.and_then(|arrived| match arrived {
                    Arrived::Read(model) => self.project.update_read(model, roots),
                    Arrived::Prepared(_) | Arrived::Opened(_) => Err("an update arrived as a new import".to_string()),
                });
                match updated {
                    Ok(report) => {
                        self.project.status = format!(
                            "Updated {}: {} parts kept their work, {} added, {} no longer in the file",
                            pending.name,
                            report.matched,
                            report.added.len(),
                            report.removed.len()
                        );
                        self.toasts.info(self.project.status.clone());
                        if !report.added.is_empty() || !report.removed.is_empty() {
                            self.update_report = Some(report);
                        }
                    }
                    Err(error) => {
                        self.project.status = format!("{}: {error}", pending.name);
                        self.toasts.warn(self.project.status.clone());
                    }
                }
                continue;
            }
            // The starter sphere is there to show that rendering works: the
            // person's own model takes its place rather than sitting beside
            // it - in the same undo step, and it comes back if the import
            // fails. The lighting and look they set up stay.
            let starter = self.untouched_starter();
            if let Some(demo) = &starter {
                self.project.begin_group();
                let _ = self.project.apply(Command::DeleteNodes { nodes: demo.clone() });
            }
            // What the import adds, for the plugins listening for it.
            let before = self.node_ids();
            let imported = result.and_then(|arrived| match arrived {
                Arrived::Prepared(ready) => self.project.import_prepared(ready),
                Arrived::Read(model) => self.project.import_read(model),
                Arrived::Opened(_) => Err("a scene arrived as an import".to_string()),
            });
            if starter.is_some() {
                if imported.is_ok() {
                    self.project.end_group();
                } else {
                    self.project.abandon_group();
                }
            }
            match imported {
                Ok((report, units)) => {
                    self.plugin_imported(&pending.path, &before);
                    self.project.status = format!(
                        "Imported {} nodes, {} triangles, {} instanced",
                        report.nodes, report.triangles, report.instances_detected
                    );
                    for warning in report.warnings.iter().take(1) {
                        self.project.status = format!("{}. {warning}", self.project.status);
                    }
                    // The status line has room for one; the rest are read in
                    // the console.
                    if report.warnings.len() > 1 {
                        self.console.notes(&format!("{} came in with these notes:", pending.name), &report.warnings);
                    }
                    // CAD files do not say which way up they were drawn, and
                    // one drawn Z up arrives lying on its back.
                    let cad = std::path::Path::new(&pending.name)
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| ["step", "stp", "iges", "igs"].iter().any(|c| e.eq_ignore_ascii_case(c)));
                    let up = import_settings::up_axis();
                    if up != tequila_import::UpAxis::AsFile && report.warnings.is_empty() {
                        self.project.status.push_str(&format!(", stood up from {}", up.label()));
                    } else if cad && report.warnings.is_empty() {
                        self.project.status.push_str(". Lying on its back? Right-click it in the Scene tab: Turn, Upright; or File › Up axis of imports");
                    }
                    if units.is_some() {
                        self.model_units = units;
                    }
                    self.file_lighting(&pending.name, &report, None);
                    self.after_import(pending.plan, &before);
                }
                Err(error) => self.project.status = format!("{}: {error}", pending.name),
            }
        }
        !self.imports.is_empty()
    }

    /// Help > About Tequila: which build this is, and its licences.
    fn about_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_about;
        egui::Window::new("About Tequila")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                let p = theme::p();
                ui.horizontal(|ui| {
                    let (mark, _) = ui.allocate_exact_size(egui::Vec2::splat(28.0), egui::Sense::hover());
                    icons::paint(ui.painter(), mark, icons::Icon::Aperture, p.accent);
                    ui.vertical(|ui| {
                        ui.label(egui::RichText::new("Tequila").font(theme::strong(18.0)).color(p.text));
                        ui.label(egui::RichText::new("Product rendering").size(12.0).color(p.text_dim));
                    });
                });
                ui.add_space(8.0);
                match build_note() {
                    Some((built, source)) => {
                        let date = built.get(..16).unwrap_or(&built).replace('T', " ");
                        ui.label(update::label());
                        ui.label(egui::RichText::new(format!("Built {date}")).small().color(p.text_dim));
                        if !source.is_empty() {
                            ui.label(egui::RichText::new(format!("Source {}", source.get(..10).unwrap_or(&source))).small().color(p.text_dim));
                        }
                    }
                    None => {
                        ui.label(format!("Development build {}", env!("CARGO_PKG_VERSION")));
                    }
                }
                // A portable copy says so, and where its things are: named
                // by where they are rather than by a path, which would be
                // long and say whose computer it is.
                let portable = tequila_format::library::portable_directory();
                if let Some(data) = &portable {
                    ui.add_space(8.0);
                    ui.label(egui::RichText::new("Portable").font(theme::strong(13.0)).color(p.text));
                    ui.scope(|ui| {
                        ui.set_max_width(330.0);
                        ui.label(
                            egui::RichText::new(
                                "This copy keeps your settings, library, plugins, presets, caches, recent projects, \
                                 crash reports and journal in the data folder beside the program, not in this \
                                 computer's user folders. Check for updates, in the Help menu, fetches the next \
                                 version as a zip to extract over this folder.",
                            )
                            .size(12.0)
                            .color(p.text_dim),
                        );
                    })
                    .response
                    .on_hover_text(data.display().to_string());
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if let Some(data) = &portable {
                        if ui.button("Open the data folder").on_hover_text(data.display().to_string()).clicked() {
                            let _ = std::fs::create_dir_all(data);
                            crate::library_tab::open_folder(data);
                        }
                    }
                    if let Some(licences) = shipped_file("THIRD_PARTY_LICENSES.md", "THIRD_PARTY_LICENSES.md") {
                        if ui.button("Licences").on_hover_text("Tequila's licence and the open-source software it is built with").clicked() {
                            crate::library_tab::open_folder(&licences);
                        }
                    }
                    if let Some(trademarks) = shipped_file("TRADEMARKS.md", "TRADEMARKS.md") {
                        if ui.button("Trademarks").on_hover_text("The other products named in Tequila, whose names are their owners'").clicked() {
                            crate::library_tab::open_folder(&trademarks);
                        }
                    }
                    if let Some(folder) = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.to_path_buf())) {
                        if ui.button("Open the program folder").clicked() {
                            crate::library_tab::open_folder(&folder);
                        }
                    }
                });
            });
        self.show_about = open;
    }

    /// The starter scene's demo group, while the scene is that and nothing
    /// else in a project never saved: what an import replaces.
    pub(crate) fn untouched_starter(&self) -> Option<Vec<tequila_scene::tree::NodeId>> {
        let document = self.project.document();
        if self.project.path.is_some() || document.tree.len() != 2 {
            return None;
        }
        let root = document.tree.iter().find(|n| n.parent.is_none())?;
        let sphere = document.tree.iter().find(|n| n.parent == Some(root.id))?;
        let starter = root.name == "Demo" && sphere.name == "Sphere" && matches!(root.kind, tequila_scene::tree::NodeKind::Group);
        starter.then(|| vec![root.id])
    }

    /// Update the model `node` belongs to from its file, or from one the
    /// user picks: read on another thread, applied by `poll_imports`.
    fn update_model(&mut self, node: tequila_scene::tree::NodeId, pick: bool) {
        let roots = tequila_scene::reimport::import_roots(self.project.document(), node);
        let recorded = tequila_scene::reimport::source_file(self.project.document(), &roots)
            .map(std::path::PathBuf::from);
        let path = match (pick, recorded) {
            (false, Some(path)) if path.is_file() => path,
            (false, Some(path)) => {
                self.toasts.warn(format!(
                    "{} is no longer there. Use Update from another file to choose where it went.",
                    path.display()
                ));
                return;
            }
            (_, recorded) => {
                let mut dialog = rfd::FileDialog::new()
                    .set_title("Update model from")
                    .add_filter("Models", &importable());
                if let Some(folder) = recorded.as_ref().and_then(|p| p.parent()) {
                    dialog = dialog.set_directory(folder);
                }
                let Some(path) = dialog.pick_file() else { return };
                path
            }
        };
        let (sender, receiver) = std::sync::mpsc::channel();
        let reading = path.clone();
        let quality = tequila_import::reload_quality(self.project.document(), &roots, None);
        std::thread::spawn(move || {
            let _ = sender.send(tequila_import::read_file_with(&reading, quality).map(Arrived::Read));
        });
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.project.status = format!("Updating from {name}\u{2026}");
        self.imports.push(PendingImport {
            name,
            path,
            receiver,
            document_epoch: self.project.document_epoch(),
            update: Some(roots),
            started: std::time::Instant::now(),
            plan: None,
        });
    }

    /// Divide a CAD model's exact surfaces again at `quality`, from the
    /// source kept with the project or else its file, as an update: every
    /// part keeps its material, labels and settings.
    pub(crate) fn retessellate(&mut self, node: tequila_scene::tree::NodeId, quality: tequila_import::step::Tessellation) {
        let document = self.project.document();
        let roots = tequila_scene::reimport::import_roots(document, node);
        let top = roots.first().and_then(|r| document.tree.get(*r));
        let path = top.and_then(|n| n.metadata.get(tequila_scene::reimport::SOURCE_FILE)).map(std::path::PathBuf::from);
        let kept = top.and_then(|n| n.metadata.get(tequila_scene::document::BREP)).and_then(|id| document.sources.get(id)).cloned();
        let name = path
            .as_ref()
            .and_then(|p| p.file_stem())
            .map(|s| s.to_string_lossy().into_owned())
            .or_else(|| top.map(|n| n.name.clone()))
            .unwrap_or_else(|| "Model".into());
        let bytes = match (kept, &path) {
            (Some(bytes), _) => bytes,
            (None, Some(path)) if path.is_file() => match std::fs::read(path) {
                Ok(bytes) => std::sync::Arc::new(bytes),
                Err(error) => {
                    self.toasts.warn(format!("{} could not be read: {error}", path.display()));
                    return;
                }
            },
            _ => {
                self.toasts.warn("The CAD data was not kept with the project and its file is gone, so the model cannot be divided again.".to_string());
                return;
            }
        };
        let (sender, receiver) = std::sync::mpsc::channel();
        let reading = name.clone();
        let source = path.clone().unwrap_or_default();
        std::thread::spawn(move || {
            let _ = sender.send(tequila_import::read_cad(&bytes, &reading, path, quality).map(Arrived::Read));
        });
        self.project.status = format!("Dividing {name} at {} quality\u{2026}", quality.label());
        self.imports.push(PendingImport {
            name: format!("{name} ({})", quality.label()),
            path: source,
            receiver,
            document_epoch: self.project.document_epoch(),
            update: Some(roots),
            started: std::time::Instant::now(),
            plan: None,
        });
    }

    /// What an update added and what it hid, with the choice of deleting
    /// the hidden parts: the reconciliation `docs/03` §2.3 asks for rather
    /// than discarding work silently.
    fn update_report_window(&mut self, ctx: &egui::Context) {
        let Some(report) = self.update_report.clone() else { return };
        let mut open = true;
        let mut delete = false;
        egui::Window::new("Model updated")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(320.0)
            .show(ctx, |ui| {
                ui.label(format!("{} parts kept their materials, labels and settings.", report.matched));
                if !report.added.is_empty() {
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new(format!("New in the file ({})", report.added.len())).strong());
                    egui::ScrollArea::vertical().id_salt("added").max_height(120.0).show(ui, |ui| {
                        for name in &report.added {
                            ui.label(name);
                        }
                    });
                }
                if !report.removed.is_empty() {
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new(format!("No longer in the file ({}), hidden", report.removed.len())).strong());
                    ui.label(
                        egui::RichText::new("A part renamed in CAD shows up here and above. Give the new one the old one's material, then delete the old.")
                            .small()
                            .color(theme::dim()),
                    );
                    egui::ScrollArea::vertical().id_salt("removed").max_height(120.0).show(ui, |ui| {
                        for (_, name) in &report.removed {
                            ui.label(name);
                        }
                    });
                    if ui.button(format!("Delete the {} hidden parts", report.removed.len())).clicked() {
                        delete = true;
                    }
                }
            });
        if delete {
            let nodes: Vec<tequila_scene::tree::NodeId> = report
                .removed
                .iter()
                .map(|(id, _)| *id)
                .filter(|&id| self.project.document().tree.contains(id))
                .collect();
            let _ = self.project.apply(Command::DeleteNodes { nodes });
            self.project.end_interaction();
            open = false;
        }
        if !open {
            self.update_report = None;
        }
    }

    /// The Improve model window: smoother curves, subdivision, shading.
    fn improve_model_window(&mut self, ctx: &egui::Context) {
        let Some(mut window) = self.improve_model.take() else { return };
        let (action, open) = window.show(ctx, self.project.document());
        match action {
            Some(improve_model::Improve::Retessellate(node, quality)) => self.retessellate(node, quality),
            Some(improve_model::Improve::Apply(command, said)) => match self.project.apply(command) {
                Ok(_) => {
                    self.project.end_interaction();
                    self.toasts.info(said);
                }
                Err(error) => self.toasts.warn(format!("The model could not be changed: {error}")),
            },
            None => {}
        }
        if open {
            self.improve_model = Some(window);
        }
    }

    /// The Model units window: what a model's numbers are in.
    /// What to do with the lighting a file brings - a Blender scene's
    /// lights, world and exposure: `choice` where a script said, else the
    /// setting, which may be to ask. Says what was done: "blender", "tequila"
    /// or "asked", or `None` for a file with no lighting of its own.
    pub(crate) fn file_lighting(&mut self, file: &str, report: &tequila_import::ImportReport, choice: Option<import_settings::BlenderLights>) -> Option<&'static str> {
        let lighting = report.setup.as_ref().and_then(|s| s.lighting.clone())?;
        Some(match choice.unwrap_or_else(import_settings::blender_lights) {
            import_settings::BlenderLights::Blender => {
                self.use_file_lighting(&lighting);
                "blender"
            }
            import_settings::BlenderLights::Tequila => "tequila",
            import_settings::BlenderLights::Ask => {
                self.lighting_offer = Some(lighting_offer::LightingOffer::new(file.to_string(), lighting, self.project.document_epoch()));
                "asked"
            }
        })
    }

    /// Light the scene as the file does, as one step to undo.
    fn use_file_lighting(&mut self, lighting: &tequila_import::SceneLighting) {
        let commands = lighting.commands(self.project.document());
        if commands.is_empty() {
            return;
        }
        self.project.begin_group();
        let mut failed = None;
        for command in commands {
            if let Err(error) = self.project.apply(command) {
                failed = Some(error.to_string());
                break;
            }
        }
        match failed {
            None => {
                self.project.end_group();
                self.project.status = format!("Lit as in Blender: {}", lighting.summary());
            }
            Some(error) => {
                self.project.abandon_group();
                self.project.status = format!("Blender's lighting could not be put in: {error}");
                self.toasts.warn(self.project.status.clone());
            }
        }
    }

    fn lighting_offer_window(&mut self, ctx: &egui::Context) {
        let Some(mut offer) = self.lighting_offer.take() else { return };
        // Asked about a project that has been closed since.
        if offer.document_epoch != self.project.document_epoch() {
            return;
        }
        let Some(answer) = offer.show(ctx) else {
            self.lighting_offer = Some(offer);
            return;
        };
        let (use_file, remember) = match answer {
            lighting_offer::Answer::File { remember } => (true, remember),
            lighting_offer::Answer::Keep { remember } => (false, remember),
        };
        if use_file {
            self.use_file_lighting(&offer.lighting);
        } else {
            self.project.status = format!("Kept Tequila's lighting for {}", offer.file);
        }
        if remember {
            let choice = if use_file { import_settings::BlenderLights::Blender } else { import_settings::BlenderLights::Tequila };
            if let Err(error) = import_settings::set_blender_lights(choice) {
                self.project.status = format!("Could not keep the setting: {error}");
            }
        }
    }

    fn model_units_window(&mut self, ctx: &egui::Context) {
        let Some(mut units) = self.model_units.take() else { return };
        let (rescale, open) = units.show(ctx, self.project.document());
        if let Some(rescale) = rescale {
            let _ = self.project.apply(rescale);
            self.project.end_interaction();
            // Ten or a thousand times the size it was: frame it again, or
            // the camera is inside it or looking at a speck.
            self.frame_selection();
        }
        if open {
            self.model_units = Some(units);
        }
    }

    /// Frame the camera on everything visible, so an import is not off screen.
    fn frame_selection(&mut self) {
        let bounds = tequila_scene::snapshot::visible_bounds(self.project.document());
        if bounds.is_empty() {
            return;
        }
        let radius = (bounds.diagonal().length() * 0.5).max(1e-3);
        self.camera = OrbitCamera::framing(bounds.center(), radius, self.aspect());
        self.sync_viewport_camera();
        self.submit();
    }

    fn toggle_library(&mut self, window_width: f32) {
        let visible = self.show_library && (window_width >= 1100.0 || !self.show_project);
        self.show_library = !visible;
        if self.show_library && window_width < 1100.0 {
            self.show_project = false;
        }
    }

    /// The inspector's tabs as a rail of icons down the window's right edge.
    ///
    /// Always there, so the inspector is one click from closed as well as
    /// from open: a tab shows its page, and the tab already showing puts the
    /// panel away and gives its width to the viewport.
    fn inspector_rail(&mut self, ui: &mut egui::Ui) {
        let rail = ui.max_rect();
        let p = theme::p();
        let mut y = rail.top() + 8.0;
        for tab in ProjectTab::ALL {
            // The scene and its surfaces; the light, lens and film; the
            // shot's versions and the script.
            if matches!(tab, ProjectTab::Environment | ProjectTab::Studios) {
                y += 3.0;
                ui.painter().line_segment(
                    [egui::pos2(rail.left() + 18.0, y), egui::pos2(rail.right() - 18.0, y)],
                    egui::Stroke::new(1.0_f32, p.line),
                );
                y += 6.0;
            }
            let on = self.show_project && self.project_tab == tab;
            // The one page with a key of its own says so; the page showing
            // says what a second click does.
            let keys = if tab == ProjectTab::Studios { self.key(shortcuts::Action::Snapshots) } else { String::new() };
            let detail = if on { "Showing. Click again to put the inspector away." } else { tab.hint() };
            if rail_item(ui, rail, &mut y, tab.icon(), theme::hue(tab.hue()), tab.label(), detail, &keys, on).clicked() {
                if on {
                    self.show_project = false;
                } else {
                    self.show_project = true;
                    self.project_tab = tab;
                }
            }
        }
        // Help at the foot, an item as the pages are: the same size to aim
        // at, and named.
        let mut y = rail.bottom() - RAIL_ITEM - 8.0;
        if rail_item(ui, rail, &mut y, icons::Icon::Help, p.text_dim, "Help", "Moving the view, and every keyboard shortcut", "", self.show_help).clicked() {
            self.show_help = !self.show_help;
        }
    }

    fn project_panel(&mut self, ui: &mut egui::Ui) {
        let tab = self.project_tab;
        let hint = self.page_hint();
        let close_hint = format!("Hide the inspector · {}", self.key_text(shortcuts::Action::Inspector));
        panel_title(ui, tab.icon(), theme::hue(tab.hue()), tab.label(), &hint, || self.show_project = false, &close_hint);

        let mut resubmit = false;
        // The Environment page's map kept in view: above the page, so it
        // stays while the sections scroll under it - unless the panel is
        // too short to give it the room without crowding the page.
        let mut map_pin_clicked = false;
        if tab == ProjectTab::Environment {
            let wanted = self.sections.map_in_view();
            let fits = ui.available_height() >= pin_panel::map_height(ui.available_width()) * 3.0;
            self.environment_tab.map_pin = match (wanted, fits) {
                (false, _) => pin_panel::MapPin::Off,
                (true, true) => pin_panel::MapPin::On,
                (true, false) => pin_panel::MapPin::TooShort,
            };
            if self.environment_tab.map_pin == pin_panel::MapPin::On {
                map_pin_clicked = pin_panel::map_section(ui, &mut self.project, pin_panel::MapPin::On);
                theme::rule(ui);
                ui.add_space(4.0);
            }
        }
        // The page in a ui of its own, and the panel given the room it
        // offered and no more: a page that only scrolled down grew to its
        // widest row, the panel grew with it, and kept that width for every
        // page. A row that does not fit is cut at the panel's edge now, and
        // a test holds every page to its width.
        let room = ui.available_rect_before_wrap();
        let mut page = ui.new_child(egui::UiBuilder::new().max_rect(room).layout(*ui.layout()));
        page.set_clip_rect(room.intersect(ui.clip_rect()));
        let mut area = egui::ScrollArea::vertical()
            .id_salt(("inspector-content", self.project_tab.label()))
            .auto_shrink([false, false]);
        if let Some(offset) = self.pending_inspector_scroll.take() {
            area = area.vertical_scroll_offset(offset);
        }
        let shown = area.show(&mut page, |ui| {
            resubmit = self.project_tab_body(ui);
            ui.add_space(12.0);
        });
        ui.allocate_rect(room, egui::Sense::hover());
        self.inspector_scrolled = [shown.state.offset.y, shown.content_size.y, room.height(), room.top(), shown.content_size.x - room.width()];

        if map_pin_clicked || std::mem::take(&mut self.environment_tab.map_pin_clicked) {
            let on = !self.sections.map_in_view();
            self.sections.set_map_in_view(on);
            self.keep_sections();
        }
        if resubmit {
            self.submit();
        }
    }

    /// The line under the page's title. The Material page's names what it
    /// is showing, since it follows the selection: a part's material, a
    /// light, a cutaway, or nothing yet.
    fn page_hint(&self) -> String {
        let tab = self.project_tab;
        if tab != ProjectTab::Material {
            return tab.hint().to_string();
        }
        let document = self.project.document();
        match self.project.selection.active().and_then(|id| document.tree.get(id)) {
            Some(node) => match node.kind {
                tequila_scene::tree::NodeKind::Light { .. } => format!("The light {}", node.name),
                tequila_scene::tree::NodeKind::Cutaway { .. } => format!("The cutaway {}", node.name),
                _ => format!("What {} is made of", node.name),
            },
            None => tab.hint().to_string(),
        }
    }

    fn scripting_panel(&mut self, ui: &mut egui::Ui) {
        let status = scripting_tab::ChannelStatus {
            open: self.channel.is_some(),
            port: self.channel.as_ref().map(|c| c.port()).unwrap_or(0),
            discovery: tequila_scripting::server::discovery_path(),
        };
        match scripting_tab::show(ui, &status, &self.activity) {
            scripting_tab::Action::OpenConsole => self.console.show_and_focus(),
            scripting_tab::Action::ClearLog => self.activity.clear(),
            scripting_tab::Action::None => {}
        }
    }

    fn console_panel(&mut self, ui: &mut egui::Ui) {
        let status = console::Status {
            listening: self.channel.as_ref().map(|c| c.port()),
            requests: self.activity.total(),
            active: self.activity.active(),
        };
        // Run after the panel has let go of the console, so the handler has
        // the whole application to work with: the console can do anything
        // the socket can, including a render.
        match self.console.show(ui, &status) {
            console::Action::Run(line) => {
                console::run(self, &line);
            }
            console::Action::RunFile => {
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("Tequila script", &["txt", "fsh", "json"])
                    .pick_file()
                {
                    console::run(self, &format!("run \"{}\"", path.display()));
                }
            }
            console::Action::None => {}
        }
    }

    fn project_tab_body(&mut self, ui: &mut egui::Ui) -> bool {
        let mut resubmit = false;
        match self.project_tab {
            ProjectTab::Scripting => self.scripting_panel(ui),
            ProjectTab::Studios => {
                let mut tab = std::mem::take(&mut self.studio_tab);
                if tab.show(ui, &mut self.project) {
                    self.camera.adopt(self.project.camera());
                    resubmit = true;
                }
                let action = tab.action.take();
                let render_all = std::mem::take(&mut tab.render_all);
                let frames = tab.render_frames.take();
                self.studio_tab = tab;
                if render_all {
                    self.queue_studios(None);
                }
                if let Some((first, last)) = frames {
                    self.queue_frames(first, last, None);
                }
                match action {
                    Some(configurator_panel::Action::Present) => self.start_presentation(),
                    Some(configurator_panel::Action::RenderAll) => self.plan_configuration_batch(),
                    Some(configurator_panel::Action::ExportWeb) => {
                        self.web_plan = Some(WebPlan { live: true, photos: false });
                    }
                    None => {}
                }
            }
            ProjectTab::Scene => {
                let mut tab = std::mem::take(&mut self.scene_tab);
                tab.material_offer = self.material_offer();
                tab.show(ui, &mut self.project);
                let selected = self.project.selection.active();
                if selected.is_none() {
                    ui.add_space(2.0);
                    theme::note(ui, "Click a part here or in the view to move it, hide it from reflections or read its details. Shift and a drag in the view boxes several.");
                }
                // The sections, in the person's own order: by default what
                // was just picked first - a shape's dimensions and a
                // pattern's settings, since they are what that part is, then
                // where it is and what sees it - and the scene's own after.
                let shape_node = selected.filter(|n| self.project.document().tree.get(*n).is_some_and(|n| n.shape.is_some()));
                let pattern_group = selected.and_then(|n| tequila_scene::pattern::pattern_of(self.project.document(), n));
                let mut page = sections::Page::new(ui, "scene");
                for key in page.order() {
                    match key {
                        "shape" => {
                            if let Some(node) = shape_node {
                                page.section(ui, key, "Shape", |ui| {
                                    crate::field::Fold::new("Shape").id_salt("scene-shape").default_open(true).show(ui, |ui| shape_panel::panel(ui, &mut self.project, node));
                                });
                            }
                        }
                        "pattern" => {
                            if let Some(group) = pattern_group {
                                page.section(ui, key, "Pattern", |ui| {
                                    crate::field::Fold::new("Pattern").id_salt("scene-pattern").default_open(true).show(ui, |ui| pattern_panel::panel(ui, &mut self.project, group));
                                });
                            }
                        }
                        "position" => {
                            if selected.is_some() {
                                page.section(ui, key, "Position", |ui| self.transform_panel(ui));
                            }
                        }
                        "visible" => page.section(ui, key, "Visible to", |ui| tab.rays_panel(ui, &mut self.project)),
                        "values" => page.section(ui, key, "Part colour and number", |ui| tab.values_panel(ui, &mut self.project)),
                        "details" => page.section(ui, key, "Details", |ui| {
                            crate::field::Fold::new("Details").id_salt("scene-details").default_open(true).show(ui, |ui| tab.metadata_panel(ui, &mut self.project));
                        }),
                        "layers" => page.section(ui, key, "Layers", |ui| tab.layers_panel(ui, &mut self.project)),
                        "units" => page.section(ui, key, "Scene units", |ui| {
                            crate::field::Fold::new("Scene units").id_salt("scene-units").default_open(true).show(ui, |ui| self.units_panel(ui));
                        }),
                        "measure" => page.section(ui, key, "Measure", |ui| {
                            crate::field::Fold::new("Measure").id_salt("scene-measure").default_open(true).show(ui, |ui| measure_tool::panel(ui, &mut self.project, &mut self.measure));
                        }),
                        _ => {}
                    }
                }
                page.finish(ui);
                let update = tab.update_request.take();
                let retessellate = tab.retessellate_request.take();
                let units = tab.units_request.take();
                let improve = tab.improve_request.take();
                let material = tab.material_request.take();
                self.scene_tab = tab;
                if let Some(action) = material {
                    self.part_material(action);
                }
                if let Some(node) = improve {
                    self.improve_model = improve_model::ImproveModel::new(self.project.document(), node);
                    if self.improve_model.is_none() {
                        self.toasts.info("That model has no parts to improve.");
                    }
                }
                if let Some(node) = units {
                    let document = self.project.document();
                    let roots = tequila_scene::reimport::import_roots(document, node);
                    let name = roots
                        .first()
                        .and_then(|&root| document.tree.get(root))
                        .map(|root| root.name.clone())
                        .unwrap_or_else(|| "The model".into());
                    self.model_units = model_units::ModelUnits::new(document, roots, name);
                    if self.model_units.is_none() {
                        self.toasts.info("That model has nothing to measure yet.");
                    }
                }
                if let Some((node, pick)) = update {
                    self.update_model(node, pick);
                }
                if let Some((node, quality)) = retessellate {
                    self.retessellate(node, quality);
                }
            }
            ProjectTab::Material => {
                // A light and a part are both nodes, and the panel that follows
                // the selection has to follow it into either. Showing both at
                // once would mean showing a material slot for a light.
                // The Material templates are the application's and work
                // whatever is selected: a section of whichever page shows.
                let templates_panel = &mut self.templates_panel;
                let mut templates = |ui: &mut egui::Ui, project: &mut Project| templates_panel.show(ui, project);
                let is_light = lighting_tab::light_panel(ui, &mut self.project, &mut self.pin_gizmo, &mut templates)
                    || cutaway_panel::cutaway_panel(ui, &mut self.project, &mut templates);
                if !is_light {
                    let mut tab = std::mem::take(&mut self.material_tab);
                    tab.library_categories = tequila_format::library::categories(self.library.entries());
                    tab.library_strips = self
                        .library
                        .entries()
                        .iter()
                        .filter_map(|entry| entry.preview_uv_unit.map(|unit| (entry.name.clone(), unit)))
                        .collect();
                    // So the Place button can show as held down while the
                    // viewport is in that mode. Read before the panel draws,
                    // written back after it asks for a change.
                    tab.placing_label = self
                        .label_gizmo
                        .armed()
                        .map(|target| (target.material, target.index));
                    tab.placing_mapping = self.mapping_gizmo.armed().map(|t| (t.material, t.param));
                    tab.placing_material = self.material_gizmo.armed();
                    tab.substance = std::mem::take(&mut self.substance);
                    tab.show(ui, &mut self.project, &mut templates);
                    self.substance = std::mem::take(&mut tab.substance);
                    if let Some(status) = tab.take_substance_status() {
                        self.toasts.info(status.clone());
                        self.project.status = status;
                    }
                    if let Some(material) = tab.open_graph.take() {
                        self.graph_editor.open_for(material);
                    }
                    if let Some((material, index)) = tab.place_label_request.take() {
                        self.mapping_gizmo.disarm();
                        self.material_gizmo.disarm();
                        self.label_gizmo
                            .toggle(label_gizmo::Target { material, index });
                    }
                    if let Some((material, param)) = tab.place_mapping_request.take() {
                        self.label_gizmo.disarm();
                        self.material_gizmo.disarm();
                        self.mapping_gizmo.toggle(mapping_gizmo::Target { material, param });
                    }
                    if let Some(node) = tab.place_material_request.take() {
                        self.toggle_material_gizmo(node);
                    }
                    if let Some(message) = tab.take_saved() {
                        // The browser re-reads so the new entry is on the
                        // shelf immediately. A library that needed a restart
                        // to show what was just saved would teach people that
                        // saving does not work.
                        self.library.reload();
                        self.toasts.info(message);
                    }
                    self.material_tab = tab;
                }
            }
            ProjectTab::Environment => {
                let mut tab = std::mem::take(&mut self.environment_tab);
                tab.aiming_pin = self.pin_gizmo.armed();
                tab.show(ui, &mut self.project);
                if let Some(index) = tab.aim_pin_request.take() {
                    self.pin_gizmo.toggle(index);
                }
                self.environment_tab = tab;
            }
            ProjectTab::Lighting => {
                let mut tab = std::mem::take(&mut self.lighting_tab);
                tab.show(ui, &mut self.project);
                self.lighting_tab = tab;
            }
            ProjectTab::Camera => {
                let aspect = self.aspect();
                let mut tab = std::mem::take(&mut self.camera_tab);
                tab.picking_focus = self.focus_pick.armed();
                if tab.show(ui, &mut self.project, &mut self.camera, aspect) {
                    self.camera.adopt(self.project.camera());
                    resubmit = true;
                }
                if std::mem::take(&mut tab.pick_focus_request) {
                    focus_pick::toggle(self);
                }
                self.camera_tab = tab;
            }
            ProjectTab::Image => {
                // The Image tab re-develops the accumulated buffer. `docs/01`
                // §9.3 classifies every control on it as needing no re-render
                // at all, so none of them touches `resubmit`.
                let mut tab = std::mem::take(&mut self.image_tab);
                // Its Remove noise section is the final render's own
                // settings, which do restart the render.
                resubmit |= tab.show(ui, &mut self.project);
                self.image_tab = tab;

            }
        }
        resubmit
    }

    /// Move the render queue along: collect what the batch thread has said, and
    /// start the next job when it is idle.
    ///
    /// Called every frame and does nothing almost every time. Polling rather
    /// than a callback because the queue's state lives in the document's
    /// project and egui owns the frame — a callback would need a lock around
    /// everything the UI touches to deliver a message the next frame reads
    /// anyway.
    fn pump_queue(&mut self, ctx: &egui::Context) {
        use tequila_scene::render::JobState;

        // Pictures of a render in progress at the size the Render window
        // shows them, and none while it is closed.
        self.batch.show_previews_at(self.render_window.preview_fit());
        let mut changed = false;
        for event in self.batch.drain() {
            match event {
                batch::BatchEvent::Stage { id, label } => {
                    if let Some(job) = self.project.queue_mut().get_mut(id) { job.message = label.into(); }
                }
                batch::BatchEvent::Step { id, label, done, of, seconds } => {
                    if let Some(job) = self.project.queue_mut().get_mut(id) {
                        job.message = batch::step_message(label, done, of);
                        job.seconds = seconds;
                    }
                }
                batch::BatchEvent::Preview { id, width, height, rgba } => {
                    self.render_window.set_preview(ctx, id, width, height, &rgba);
                }
                batch::BatchEvent::Started { id } => {
                    if let Some(job) = self.project.queue_mut().get_mut(id) {
                        job.state = JobState::Rendering;
                    }
                    changed = true;
                }
                batch::BatchEvent::Progress {
                    id,
                    samples,
                    seconds,
                } => {
                    if let Some(job) = self.project.queue_mut().get_mut(id) {
                        job.samples = samples;
                        job.seconds = seconds;
                    }
                    // Deliberately not saved: progress changes sixty times a
                    // render and the queue file is about surviving a crash, not
                    // about being a log.
                }
                batch::BatchEvent::Finished {
                    id,
                    path,
                    width,
                    height,
                    samples,
                    seconds,
                    preview,
                    halt,
                    stopped,
                    relight,
                    note,
                } => {
                    if let Some(relight) = relight {
                        self.render_window.set_relight(relight);
                    }
                    self.plugin_event("render_finished", std::path::Path::new(&path));
                    let name = self
                        .project
                        .queue()
                        .get(id)
                        .map(|j| j.name.clone())
                        .unwrap_or_else(|| "Render".into());
                    if let Some(job) = self.project.queue_mut().get_mut(id) {
                        job.state = JobState::Done;
                        job.output = Some(path.clone());
                        job.samples = samples;
                        job.seconds = seconds;
                        job.message = if stopped { "Stopped · partial image saved".into() } else { match halt {
                            tequila_scene::render::Halt::Samples => String::new(),
                            tequila_scene::render::Halt::Time => "stopped on time".into(),
                            tequila_scene::render::Halt::Converged => "converged".into(),
                        }};
                        // Tequila's renderer on the graphics card asked for:
                        // what rendered it, and why where it was the processor,
                        // which is said as it finishes too: the job leaves the
                        // queue for the gallery, and its message with it.
                        if let Some(note) = note {
                            if let Some(why) = note.strip_prefix("on the processor") {
                                self.toasts.info(format!("{}: rendered on the processor{why}.", job.name));
                            }
                            job.message = if job.message.is_empty() { note } else { format!("{note} · {}", job.message) };
                        }
                    }
                    let texture = (width > 0 && height > 0).then(|| {
                        ctx.load_texture(
                            format!("gallery-{id}"),
                            render_window::preview_image(width, height, &preview),
                            egui::TextureOptions::LINEAR,
                        )
                    });
                    self.render_window.keep_pixels(&path, width, height, preview);
                    self.render_window.add(render_window::GalleryEntry {
                        name,
                        path,
                        width,
                        height,
                        samples,
                        seconds,
                        when: clock::stamp(),
                        texture,
                    });
                    changed = true;
                }
                batch::BatchEvent::Failed { id, message } => {
                    if let Some(job) = self.project.queue_mut().get_mut(id) {
                        job.state = JobState::Failed;
                        job.message = message.clone();
                    }
                    self.project.status = format!("A render failed: {message}");
                    changed = true;
                }
            }
        }
        if changed {
            self.project.save_queue();
        }

        if self.batch.is_running() {
            // A queue that is running has to keep the frames coming, or the
            // progress it reports is only seen when the user moves the mouse.
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
            return;
        }
        let Some(id) = self.project.queue().next_queued() else {
            return;
        };
        if let Some(job) = self.build_job(id) {
            if let Some(queued) = self.project.queue_mut().get_mut(id) { queued.state = JobState::Rendering; queued.message = "Preparing scene".into(); }
            self.batch.submit(job);
        }
    }

    /// Into Presentation mode: full screen, nothing but the view and the
    /// configurator's picker over it, rendered rather than drawn.
    pub(crate) fn start_presentation(&mut self) {
        if self.presenting.is_some() {
            return;
        }
        self.presenting = Some(Presentation {
            full_viewport: self.full_viewport,
            view_mode: self.view_mode,
            show_hud: self.show_hud,
            show_axis_legend: self.show_axis_legend,
        });
        self.full_viewport = true;
        self.show_hud = false;
        self.show_axis_legend = false;
        // No outline and no gizmo on the product.
        self.project.selection.clear();
        self.set_view_mode(view_mode::ViewMode::Rendered);
        self.fullscreen_request = Some(true);
    }

    /// The Studios tab, scrolled to the configurator.
    pub(crate) fn reveal_configurator(&mut self) {
        self.show_project = true;
        self.full_viewport = false;
        self.project_tab = ProjectTab::Studios;
        self.studio_tab.reveal = true;
    }

    /// Back to work, everything as it was.
    pub(crate) fn end_presentation(&mut self) {
        let Some(before) = self.presenting.take() else {
            return;
        };
        self.full_viewport = before.full_viewport;
        self.show_hud = before.show_hud;
        self.show_axis_legend = before.show_axis_legend;
        self.set_view_mode(before.view_mode);
        self.fullscreen_request = Some(false);
    }

    /// The picker floating over the presented view, where the layout puts
    /// it, and the way out.
    fn presentation_overlay(&mut self, ctx: &egui::Context) {
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            self.end_presentation();
            return;
        }
        use tequila_scene::configurator::Placement;
        let p = theme::p();
        let configurator = self.project.document().configurator.clone();
        let screen = ctx.screen_rect();
        let (anchor, offset, width) = match configurator.placement {
            Placement::Left => (egui::Align2::LEFT_CENTER, egui::vec2(28.0, 0.0), 340.0),
            Placement::Right => (egui::Align2::RIGHT_CENTER, egui::vec2(-28.0, 0.0), 340.0),
            Placement::Bottom => (egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -28.0), (screen.width() - 56.0).min(1180.0)),
        };
        let mut picked = None;
        egui::Area::new(egui::Id::new("presentation-picker"))
            .anchor(anchor, offset)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::none()
                    .fill(p.raised.gamma_multiply(0.93))
                    .stroke(egui::Stroke::new(1.0_f32, p.line))
                    .rounding(18.0)
                    .inner_margin(egui::Margin::same(22.0))
                    .shadow(egui::epaint::Shadow { offset: egui::vec2(0.0, 8.0), blur: 28.0, spread: 0.0, color: p.shadow })
                    .show(ui, |ui| {
                        ui.set_width(width);
                        if !configurator.title.is_empty() {
                            ui.label(egui::RichText::new(&configurator.title).size(24.0).strong().color(p.text));
                        }
                        if !configurator.subtitle.is_empty() {
                            ui.label(egui::RichText::new(&configurator.subtitle).size(14.0).color(p.text_dim));
                        }
                        if !configurator.title.is_empty() || !configurator.subtitle.is_empty() {
                            ui.add_space(14.0);
                        }
                        if configurator.is_empty() {
                            ui.label("There is no configurator yet. Build one in the Snapshots tab, then present it.");
                        } else {
                            let columns = configurator.placement == Placement::Bottom;
                            picked = configurator_panel::picker_laid_out(ui, self.project.document(), &configurator, true, columns);
                        }
                    });
            });
        egui::Area::new(egui::Id::new("presentation-exit"))
            .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-18.0, 18.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                if ui
                    .add(egui::Button::new(egui::RichText::new("Exit presentation   Esc").size(13.0)).rounding(10.0).min_size(egui::vec2(0.0, 32.0)))
                    .clicked()
                {
                    self.end_presentation();
                }
            });
        if let Some(choices) = picked {
            let moves_camera = configurator.options.iter().any(|o| o.drives == tequila_scene::configurator::Drives::Studio);
            match self.project.apply(tequila_scene::Command::Configure { choices }) {
                Ok(()) if moves_camera => {
                    self.camera.adopt(self.project.camera());
                    self.submit();
                }
                Ok(()) => {}
                Err(error) => self.project.status = error.to_string(),
            }
        }
    }

    /// Ask before queuing every configuration: how many, at what size, and
    /// about how long it will take.
    fn plan_configuration_batch(&mut self) {
        let configurator = &self.project.document().configurator;
        let combinations = configurator.combinations().len();
        if combinations == 0 {
            self.project.status = "The configurator has no valid combination to render".into();
            return;
        }
        let settings = self.project.render_settings();
        let finished: Vec<&tequila_scene::render::RenderJob> =
            self.project.queue().jobs().iter().filter(|j| j.state == tequila_scene::render::JobState::Done).collect();
        let each = tequila_scene::render::estimate_seconds(settings, &finished);
        self.batch_plan = Some(BatchPlan {
            combinations,
            capped: combinations >= tequila_scene::configurator::MOST_COMBINATIONS,
            each,
            summary: format!("{} × {} px, {} samples", settings.width, settings.height, settings.max_samples),
        });
    }

    fn batch_plan_window(&mut self, ctx: &egui::Context) {
        let Some(plan) = self.batch_plan.clone() else { return };
        let mut open = true;
        let mut queue = false;
        let mut cancel = false;
        egui::Window::new("Render every configuration")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_width(380.0);
                ui.label(format!(
                    "{}{} renders, one for each valid combination, at {}.",
                    plan.combinations,
                    if plan.capped { "+" } else { "" },
                    plan.summary
                ));
                ui.label(match plan.each {
                    Some(each) => format!(
                        "About {} in all ({} each), judged from your last renders.",
                        render_window::duration(each * plan.combinations as f64),
                        render_window::duration(each)
                    ),
                    None => "How long is unknown until the first one finishes: set a time limit in Render settings to bound it.".into(),
                });
                ui.label(
                    egui::RichText::new("Files are named by their choices: {configuration} is added to the name template.")
                        .small()
                        .color(theme::p().text_dim),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(format!("Queue {} renders", plan.combinations)).clicked() {
                        queue = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if queue {
            self.batch_plan = None;
            self.queue_configurations(None);
        } else if cancel || !open {
            self.batch_plan = None;
        }
    }

    /// One queued render per valid combination, each snapshotted as that
    /// combination, the scene put back as it was afterwards. `settings`
    /// default to the document's. Returns the jobs.
    pub(crate) fn queue_configurations(&mut self, settings: Option<tequila_scene::render::RenderSettings>) -> Vec<u64> {
        let configurator = self.project.document().configurator.clone();
        let all = configurator.combinations();
        let mut settings = settings.unwrap_or_else(|| self.project.render_settings().clone());
        if !settings.filename_template.contains("{configuration}") {
            settings.filename_template.push_str(" {configuration}");
        }
        let title = if configurator.title.is_empty() { self.project.document().meta.name.clone() } else { configurator.title.clone() };
        // Each combination is applied, captured, and the lot taken back as
        // one: the queue holds the scenes, the document is untouched.
        self.project.begin_group();
        let mut queued = Vec::with_capacity(all.len());
        for choices in &all {
            if self.project.apply(tequila_scene::Command::Configure { choices: choices.clone() }).is_err() {
                continue;
            }
            let words = configurator.describe(choices);
            let camera = self.project.document().cameras.active_index();
            queued.push(self.project.enqueue_configuration(format!("{title} · {}", words.join(", ")), camera, settings.clone(), words.join(" - ")));
        }
        self.project.abandon_group();
        self.camera.adopt(self.project.camera());
        self.submit();
        self.render_window.open = true;
        self.project.status = format!("Queued {} configuration renders", queued.len());
        queued
    }

    /// Every Studio rendered, one job each: each applied, captured and taken
    /// back, so the queue holds the views and the document is as it was.
    /// The file name takes each one's `{view}` when its template names none,
    /// so five views are five files and not one written five times.
    pub(crate) fn queue_studios(&mut self, settings: Option<tequila_scene::render::RenderSettings>) -> Vec<u64> {
        let count = self.project.document().studios.len();
        let mut settings = settings.unwrap_or_else(|| self.project.render_settings().clone());
        if !settings.filename_template.contains("{studio}") && !settings.filename_template.contains("{view}") {
            settings.filename_template.push_str("_{view}");
        }
        let before = self.project.last_studio.clone();
        self.project.begin_group();
        let mut queued = Vec::with_capacity(count);
        for index in 0..count {
            if self.project.apply(tequila_scene::Command::ApplyStudio { index }).is_err() {
                continue;
            }
            let name = self.project.document().studios[index].name.clone();
            let camera = self.project.document().cameras.active_index();
            queued.push(self.project.enqueue(name, camera, settings.clone()));
        }
        self.project.abandon_group();
        self.project.last_studio = before;
        self.camera.adopt(self.project.camera());
        self.submit();
        self.render_window.open = true;
        self.project.status = format!("Queued {} view renders", queued.len());
        queued
    }

    /// The animation's frames `first` to `last`, one job each: the product
    /// turned to each frame's angle and its parts as far apart as the frame
    /// says, captured, then put back, so the queue holds the frames and the
    /// document is as it was. The file name takes `{frame}` when its
    /// template names none, and a frame whose file is already there is left
    /// out, so a turntable stopped halfway is finished by queueing it again.
    pub(crate) fn queue_frames(&mut self, first: u32, last: u32, settings: Option<tequila_scene::render::RenderSettings>) -> Vec<u64> {
        let Some(animation) = self.project.document().animation.clone() else {
            self.project.status = "There is no animation to render: make a turntable or an exploded view in the Snapshots tab first".into();
            return Vec::new();
        };
        let mut settings = settings.unwrap_or_else(|| self.project.render_settings().clone());
        if !settings.filename_template.contains("{frame}") {
            settings.filename_template.push_str("_{frame}");
        }
        self.project.begin_group();
        let (mut queued, mut done) = (Vec::new(), 0);
        for frame in animation.range(first, last) {
            if self.project.frame_rendered(&settings, frame) {
                done += 1;
                continue;
            }
            let pose = animation.pose(frame);
            if pose.is_empty() || pose.into_iter().any(|command| self.project.apply(command).is_err()) {
                continue;
            }
            queued.push(self.project.enqueue_frame(format!("Frame {frame}"), settings.clone(), frame));
        }
        self.project.abandon_group();
        self.camera.adopt(self.project.camera());
        self.submit();
        self.render_window.open = true;
        self.project.status = match done {
            0 => format!("Queued {} frames", queued.len()),
            done => format!("Queued {} frames; {done} were already rendered", queued.len()),
        };
        queued
    }

    /// What is shown, as a `.glb`. Returns its size and anything that did
    /// not export exactly.
    pub(crate) fn export_glb(&mut self, path: &std::path::Path) -> Result<(usize, Vec<String>), String> {
        let options = tequila_format::gltf::GltfOptions { every_model_set: false, ..Default::default() };
        let exported = tequila_format::gltf::export(self.project.document(), &options);
        std::fs::write(path, &exported.glb).map_err(|e| format!("Could not write {}: {e}", path.display()))?;
        Ok((exported.glb.len(), exported.warnings))
    }

    /// What is shown as a USDZ package for AR, named for the file.
    pub(crate) fn export_usdz(&mut self, path: &std::path::Path) -> Result<(usize, Vec<String>), String> {
        let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let options = tequila_format::usdz::UsdzOptions { name, ..Default::default() };
        let exported = tequila_format::usdz::export(self.project.document(), &options);
        std::fs::write(path, &exported.bytes).map_err(|e| format!("Could not write {}: {e}", path.display()))?;
        Ok((exported.bytes.len(), exported.warnings))
    }

    /// The configurator as a web folder, now: the live view and, with
    /// `photos`, a render queued for every combination into the folder.
    pub(crate) fn export_web(&mut self, folder: &std::path::Path, live: bool, photos: bool) -> Result<(tequila_format::web::WebReport, Vec<u64>), String> {
        let (options, jobs) = self.plan_web_export(folder, live, photos)?;
        let environment = self.project.scene().environment.clone();
        let report = tequila_format::web::write(folder, self.project.document(), &environment, &options).map_err(|e| format!("Could not write {}: {e}", folder.display()))?;
        Ok((report, jobs))
    }

    /// Queue the photos, if asked for, and say what the export will expect.
    fn plan_web_export(&mut self, folder: &std::path::Path, live: bool, photos: bool) -> Result<(tequila_format::web::WebOptions, Vec<u64>), String> {
        if !live && !photos {
            return Err("Choose live 3D, photos, or both".into());
        }
        if photos && self.project.document().configurator.is_empty() {
            return Err("Photos need a configurator: there is nothing to photograph each combination of".into());
        }
        std::fs::create_dir_all(folder).map_err(|e| format!("Could not make {}: {e}", folder.display()))?;
        let mut jobs = Vec::new();
        let images = photos.then(|| tequila_format::web::fresh_images_folder(folder));
        if let Some(images) = &images {
            let mut settings = self.project.render_settings().clone();
            settings.output_directory = folder.join(images).display().to_string();
            settings.filename_template = "{configuration}".into();
            settings.format = tequila_scene::render::OutputFormat::Jpeg;
            settings.jpeg_quality = 90;
            jobs = self.queue_configurations(Some(settings));
        }
        Ok((tequila_format::web::WebOptions { live, prerendered: images.map(|i| ("jpg".to_string(), i)), ..Default::default() }, jobs))
    }

    fn web_plan_window(&mut self, ctx: &egui::Context) {
        let Some(mut plan) = self.web_plan.clone() else { return };
        let mut open = true;
        let mut go = false;
        let mut cancel = false;
        let combinations = self.project.document().configurator.combinations().len();
        let has_configurator = !self.project.document().configurator.is_empty();
        egui::Window::new("Export for the web")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_width(400.0);
                ui.label("A folder that opens in any browser - put it on any web host, or open index.html from the disk. Nothing is downloaded from anywhere.");
                ui.add_space(6.0);
                ui.add(crate::field::Checkbox::new(&mut plan.live, "Live 3D"))
                    .on_hover_text("Turn the product and switch choices instantly, drawn in the browser - an approximation of the render");
                ui.add_enabled(has_configurator, crate::field::Checkbox::new(&mut plan.photos, format!("Photos of every combination ({combinations} renders)")))
                    .on_hover_text("Each combination rendered by the queue into the folder: the real look, a render apiece");
                if !has_configurator {
                    ui.weak("Without a configurator the page shows the scene as it is.");
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.add_enabled(plan.live || plan.photos, egui::Button::new("Choose a folder and export…")).clicked() {
                        go = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        self.web_plan = Some(plan.clone());
        if cancel || !open {
            self.web_plan = None;
        }
        if go {
            self.web_plan = None;
            let Some(folder) = rfd::FileDialog::new().set_title("Folder for the web export").pick_folder() else { return };
            if self.web_export.is_some() {
                self.project.status = "A web export is already being written".into();
                return;
            }
            match self.plan_web_export(&folder, plan.live, plan.photos) {
                Ok((options, jobs)) => {
                    // Baking and prefiltering take seconds: on a thread of
                    // its own, with copies of what it reads.
                    let document = self.project.document().clone();
                    let environment = self.project.scene().environment.clone();
                    self.web_export = Some(std::thread::spawn(move || {
                        tequila_format::web::write(&folder, &document, &environment, &options).map_err(|e| e.to_string())
                    }));
                    self.project.status = if jobs.is_empty() {
                        "Writing the web export…".into()
                    } else {
                        format!("Writing the web export; {} photos queued", jobs.len())
                    };
                }
                Err(message) => self.project.status = message,
            }
        }
    }

    /// A spin viewer: a new folder under `parent`, its page written now and a
    /// render queued for every frame into it. Returns the folder and jobs.
    pub(crate) fn export_spin(
        &mut self,
        parent: &std::path::Path,
        options: &tequila_format::spin::SpinOptions,
        transparent: bool,
    ) -> Result<(std::path::PathBuf, Vec<u64>), String> {
        // A folder of its own, never one with frames already in it: a render
        // never overwrites, so old frames would push the new ones to `_2`.
        let folder = (1..)
            .map(|n| parent.join(if n == 1 { "spin".to_string() } else { format!("spin-{n}") }))
            .find(|f| std::fs::read_dir(f).map(|mut d| d.next().is_none()).unwrap_or(true))
            .expect("some name is free");
        let title = crate::render_window::project_name(&self.project.document().meta.name, self.project.path.as_deref());
        let mut settings = self.project.render_settings().clone();
        settings.output_directory = folder.join("frames").display().to_string();
        settings.region = None;
        if transparent {
            settings.format = tequila_scene::render::OutputFormat::Png;
            settings.alpha_mode = tequila_scene::render::AlphaMode::Silhouette;
        } else {
            settings.format = tequila_scene::render::OutputFormat::Jpeg;
            settings.jpeg_quality = 90;
        }
        let options = tequila_format::spin::SpinOptions { extension: if transparent { "png".into() } else { "jpg".into() }, ..options.clone() };
        tequila_format::spin::write_package(&folder, &title, &options, settings.width, settings.height)
            .map_err(|e| format!("Could not write {}: {e}", folder.display()))?;
        let saved = self.project.document().cameras.active().clone();
        let frames = tequila_format::spin::frames(&saved.camera, saved.target, &options);
        let count = frames.len();
        let mut jobs = Vec::with_capacity(count);
        for (i, frame) in frames.into_iter().enumerate() {
            let mut job = settings.clone();
            job.filename_template = frame.name.clone();
            let camera = tequila_scene::lighting::SavedCamera { name: frame.name, camera: frame.camera, target: saved.target };
            jobs.push(self.project.enqueue_camera(format!("{title} · spin {}/{count}", i + 1), camera, job));
        }
        self.spin_pending.push(SpinPending { folder: folder.clone(), title, options, width: settings.width, height: settings.height, jobs: jobs.clone() });
        self.render_window.open = true;
        self.project.status = format!("Rendering {count} spin frames into {}", folder.display());
        Ok((folder, jobs))
    }

    /// Spin viewers whose frames have all finished: the sprite sheet, and
    /// a word that the folder is ready.
    fn finish_spins(&mut self) {
        if self.spin_pending.is_empty() {
            return;
        }
        let queue = self.project.queue();
        let done = |job: &u64| queue.get(*job).is_none_or(|j| j.state.is_finished());
        let ready: Vec<usize> = self.spin_pending.iter().enumerate().filter(|(_, s)| s.jobs.iter().all(done)).map(|(i, _)| i).collect();
        for i in ready.into_iter().rev() {
            let spin = self.spin_pending.remove(i);
            self.project.status = match tequila_format::spin::finish(&spin.folder, &spin.title, &spin.options, spin.width, spin.height) {
                Ok(true) => format!("The spin viewer is ready: {}", spin.folder.join("index.html").display()),
                Ok(false) => format!("Some spin frames did not render; {} turns without them", spin.folder.display()),
                Err(error) => format!("The spin viewer's sprite sheet failed: {error}"),
            };
        }
    }

    fn spin_plan_window(&mut self, ctx: &egui::Context) {
        let Some(mut plan) = self.spin_plan.clone() else { return };
        let mut open = true;
        let mut go = false;
        let mut cancel = false;
        let settings = self.project.render_settings().clone();
        let finished: Vec<&tequila_scene::render::RenderJob> =
            self.project.queue().jobs().iter().filter(|j| j.state == tequila_scene::render::JobState::Done).collect();
        let each = tequila_scene::render::estimate_seconds(&settings, &finished);
        egui::Window::new("Export spin viewer")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_width(400.0);
                ui.label("Renders all the way round the product from the current camera, and a page that turns them under a finger or a mouse.");
                ui.add_space(6.0);
                egui::Grid::new("spin-plan").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                    ui.label("Frames round");
                    ui.add(egui::DragValue::new(&mut plan.options.columns).range(4..=360));
                    ui.end_row();
                    ui.label("Rows of tilt");
                    ui.add(egui::DragValue::new(&mut plan.options.rows).range(1..=19));
                    ui.end_row();
                    if plan.options.rows > 1 {
                        ui.label("Degrees between rows");
                        ui.add(egui::DragValue::new(&mut plan.options.tilt).range(1.0..=45.0).suffix("°"));
                        ui.end_row();
                    }
                    ui.label("Turns");
                    let mut clockwise = plan.options.clockwise;
                    crate::theme::segmented(ui, &mut clockwise, &[(true, "Clockwise"), (false, "Anticlockwise")]);
                    plan.options.clockwise = clockwise;
                    ui.end_row();
                });
                ui.add(crate::field::Checkbox::new(&mut plan.transparent, "Transparent background (PNG, cut out)"));
                let frames = plan.options.columns * plan.options.rows;
                ui.add_space(4.0);
                ui.label(egui::RichText::new(format!(
                    "{frames} renders at {} × {} px, {} samples{}.",
                    settings.width,
                    settings.height,
                    settings.max_samples,
                    match each {
                        Some(each) => format!(", about {} in all", crate::render_window::duration(each * frames as f64)),
                        None => String::new(),
                    }
                )).color(theme::p().text_dim));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Choose a folder and render…").clicked() {
                        go = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        self.spin_plan = Some(plan.clone());
        if cancel || !open {
            self.spin_plan = None;
        }
        if go {
            self.spin_plan = None;
            if let Some(parent) = rfd::FileDialog::new().set_title("Folder for the spin viewer").pick_folder() {
                if let Err(error) = self.export_spin(&parent, &plan.options, plan.transparent) {
                    self.project.status = error;
                }
            }
        }
    }

    /// Turn a queued job into something the batch thread can render.
    fn build_job(&mut self, id: u64) -> Option<batch::BatchJob> {
        // On the devices chosen for final renders as it starts.
        if let Some(job) = self.project.take_queued_snapshot(id) { return Some(batch::BatchJob { devices: self.prefs.final_devices.clone(), ..job }); }
        if let Some(job) = self.project.queue_mut().get_mut(id) {
            job.state = tequila_scene::render::JobState::Failed;
            job.message = "Scene snapshot unavailable (for example after restarting). Open the source project and queue this render again.".into();
        }
        self.project.save_queue();
        None
    }

    /// Every binding, grouped by what it is for, with the keys drawn as keys.
    fn help_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_help;
        let shortcuts = self.shortcuts.clone();
        let mut change = false;
        let spec = windows::Spec {
            kind: windows::Kind::Shortcuts,
            title: "Shortcuts".into(),
            // Tall enough for both columns on a laptop's screen; shorter
            // ones scroll.
            size: egui::vec2(780.0, 680.0),
            min_size: egui::vec2(520.0, 320.0),
            resizable: true,
            margin: 18.0,
        };
        windows::show(ctx, spec, &mut open, |window| window.resizable(false), |ui| {
            egui::ScrollArea::vertical().auto_shrink([true, true]).show(ui, |ui| {
                // A Mac's trackpad first (`orbit::Gestures`): a MacBook has
                // no middle button and no wheel.
                // How the mouse moves the view, as the person has it
                // (`navigation`), and a Mac's trackpad beside it
                // (`orbit::Gestures`): a MacBook has no middle button and
                // no wheel.
                let scheme = self.prefs.navigation();
                let (swipe, shift_swipe) = if self.prefs.trackpad_orbits { ("Shift + Swipe", "Two-finger swipe") } else { ("Two-finger swipe", "Shift + Swipe") };
                let mac = cfg!(target_os = "macos");
                let mut navigate: Vec<(&str, String)> = vec![
                    ("Orbit", if mac { format!("{} / {shift_swipe}", scheme.orbit.shown()) } else { scheme.orbit.shown() }),
                    ("Pan", if mac { format!("{swipe} / {}", scheme.pan.shown()) } else { scheme.pan.shown() }),
                    ("Zoom", if mac { "Pinch / Ctrl + Swipe / Scroll".to_string() } else { "Scroll".to_string() }),
                    ("Zoom by dragging", scheme.zoom.shown()),
                    ("Focal length", if mac { "Alt + Swipe / Alt + Scroll".to_string() } else { "Alt + Scroll".to_string() }),
                    ("Select the part's group", "Double-click".to_string()),
                ];
                // The box (`box_select`), where the person's own drags
                // leave Shift and the left button to it.
                if scheme.leaves_to_box(navigation::Button::Left, &egui::Modifiers::SHIFT) {
                    navigate.push(("Select what is inside a box (drag rightward)", "Shift + Left drag".to_string()));
                    navigate.push(("Select what a box touches (drag leftward)", "Shift + Left drag".to_string()));
                    navigate.push(("Take away with a box", "Ctrl + Shift + Left drag".to_string()));
                }
                // Then every key as it is now (`shortcuts`; Preferences ›
                // Keyboard changes them). An action left without a key is
                // not listed.
                let mut groups: Vec<(&str, Vec<(String, String)>)> = vec![("Mouse", navigate.into_iter().map(|(action, binding)| (action.to_string(), binding)).collect())];
                for group in shortcuts::Group::ALL {
                    let rows: Vec<(String, String)> = shortcuts::ACTIONS
                        .iter()
                        .filter(|info| info.group == group && !shortcuts.of(info.action).is_empty())
                        .map(|info| (info.label.to_string(), shortcuts.shown(info.action)))
                        .collect();
                    if !rows.is_empty() {
                        groups.push((group.label(), rows));
                    }
                }
                // Two columns of about the same height.
                let half = groups.iter().map(|(_, rows)| rows.len() + 2).sum::<usize>() / 2;
                let mut seen = 0;
                let column_of: Vec<usize> = groups
                    .iter()
                    .map(|(_, rows)| {
                        let column = usize::from(seen >= half);
                        seen += rows.len() + 2;
                        column
                    })
                    .collect();
                ui.columns(2, |columns| {
                    for (index, (title, rows)) in groups.iter().enumerate() {
                        let ui = &mut columns[column_of[index]];
                        theme::section(ui, title);
                        egui::Grid::new(("bindings", index)).num_columns(2).spacing([18.0, 6.0]).show(ui, |ui| {
                            for (action, binding) in rows.iter() {
                                ui.label(egui::RichText::new(action).color(theme::p().text));
                                theme::key_caps(ui, binding);
                                ui.end_row();
                            }
                        });
                        ui.add_space(6.0);
                    }
                });
                ui.add_space(4.0);
                if ui.button("Change the keys…").on_hover_text("Preferences › Keyboard: give any of these another key").clicked() {
                    change = true;
                }
            });
        });
        self.show_help = open;
        if change {
            self.preferences.show();
            self.preferences.page = preferences::Page::Keyboard;
            self.preferences.search.clear();
        }
    }

    /// Whether window `kind` is open, wherever it is drawn.
    pub(crate) fn window_open(&self, kind: windows::Kind) -> bool {
        match kind {
            windows::Kind::Render => self.render_window.open,
            windows::Kind::Graph => self.graph_editor.open,
            windows::Kind::Shortcuts => self.show_help,
            windows::Kind::Connect => self.assistant.providers_open(),
            windows::Kind::Uv => self.uv_editor.open,
            windows::Kind::Preferences => self.preferences.open,
            windows::Kind::Assistant => self.assistant.open && self.assistant.detached,
        }
    }

    /// Answer what has arrived on the scripting channel since the last
    /// frame. The built-in Assistant's own requests are named for it, and
    /// the ones that would leave the scene are kept for the person's answer.
    pub(crate) fn serve_channel(&mut self, ctx: &egui::Context) {
        // What an agent has said comes first: it names a tool call before
        // the call itself arrives here, and the chat reads in that order.
        let mut assistant = std::mem::take(&mut self.assistant);
        assistant.agent_events(self);
        self.assistant = assistant;
        if let Some(channel) = &self.channel {
            self.channel_record = channel.own_file();
        }
        if let Some(open) = self.channel.take() {
            // A request wakes the window, so a script or a plugin is answered
            // at once rather than at the next idle repaint.
            if !self.channel_wakes {
                let waking = ctx.clone();
                open.set_waker(move || waking.request_repaint());
                self.channel_wakes = true;
            }
            open.drain_taken(|taken, responder| match taken {
                tequila_scripting::server::Taken::Request(mut request) => {
                    // A script that changes something wants the window, not
                    // the start screen; one that only looks leaves it be.
                    use tequila_scripting::protocol::Operation;
                    if !matches!(request.operation, Operation::Ping | Operation::Query(_) | Operation::Screenshot { .. } | Operation::Ui(_)) {
                        self.start_screen.open = false;
                    }
                    // The built-in Assistant's own: named for it in the
                    // console, and held for the person's answer where it
                    // would leave the scene.
                    let assistants = self.assistant.is_its(&request.agent);
                    if assistants {
                        request.peer = self.assistant.peer();
                        if matches!(request.operation, Operation::Assistant(_)) {
                            responder.answer(&tequila_scripting::protocol::Reply::Failed("the Assistant cannot drive itself".into()));
                            return;
                        }
                        if let Some(question) = tequila_scripting::approval::question(&request.operation, &std::env::temp_dir()) {
                            self.assistant.hold(request, responder, question);
                            return;
                        }
                    }
                    match &request.operation {
                        // Read on another thread, answered when it has
                        // arrived: the window goes on drawing meanwhile.
                        Operation::Import { path, parent, .. } => channel::begin_import(self, &request, path, *parent, responder, ctx),
                        _ => responder.answer(&channel::handle(self, &request)),
                    }
                    if assistants {
                        let mut assistant = std::mem::take(&mut self.assistant);
                        assistant.touched(self.project.bus());
                        self.assistant = assistant;
                    }
                }
                // The application's own operations: a part's UV layout
                // written as a picture. The Assistant's is held for the
                // person's answer like any other file it would write.
                tequila_scripting::server::Taken::Own(value, peer) => {
                    let assistants = self.assistant.is_its(value.get("agent").and_then(|v| v.as_str()).unwrap_or_default());
                    if assistants {
                        if let Some(question) = tequila_scripting::approval::own_question(&value, &std::env::temp_dir()) {
                            self.assistant.hold_own(value, responder, question);
                            return;
                        }
                    }
                    let peer = if assistants { self.assistant.peer() } else { peer };
                    responder.answer(&channel::handle_own(self, &value, &peer));
                }
            });
            self.channel = Some(open);
        }
    }

    /// What the Assistant needs to know of the application to start a
    /// request: see [`assistant::Around`].
    pub(crate) fn around(&self) -> assistant::Around {
        assistant::Around {
            depth: self.project.bus().depth(),
            folder: self.project.path.as_ref().and_then(|path| path.parent().map(std::path::Path::to_path_buf)),
            channel: self.channel.as_ref().and_then(|channel| channel.own_file()).or_else(|| self.channel_record.clone()),
            program: connect_apps::server_program(),
        }
    }

    /// What the Assistant's ideas for an empty chat go by.
    fn assistant_facts(&self) -> assistant_ideas::Facts {
        let document = self.project.document();
        let named = self.project.path.is_some().then(|| render_window::project_name(&document.meta.name, self.project.path.as_deref()));
        let facts = assistant_ideas::Facts::of(document, self.project.selection.nodes());
        assistant_ideas::Facts { name: facts.name.clone().or(named), ..facts }
    }

    /// What a message to the Assistant can name with `@`: the selection,
    /// each part, each material.
    fn assistant_things(&self) -> Vec<assistant_panel::Thing> {
        use assistant_panel::Thing;
        let document = self.project.document();
        let mut things = Vec::new();
        let selected: Vec<_> = self.project.selection.nodes().filter_map(|id| document.tree.get(id)).collect();
        if !selected.is_empty() {
            let named: Vec<String> = selected.iter().map(|node| format!("{} (id {})", node.name, node.id.0)).collect();
            things.push(Thing {
                label: "Selection".into(),
                kind: format!("{} selected", selected.len()),
                context: format!("@Selection is what the person has selected: {}", named.join(", ")),
            });
        }
        for node in document.tree.iter() {
            let kind = if node.mesh().is_some() { "part" } else { "group" };
            things.push(Thing { label: node.name.clone(), kind: kind.into(), context: format!("@{} is the {kind} with id {}", node.name, node.id.0) });
        }
        for (key, material) in document.materials.iter() {
            things.push(Thing { label: material.name.clone(), kind: "material".into(), context: format!("@{} is the material with id {}", material.name, key.0) });
        }
        things
    }
}

/// The least time from one frame's start to the next: 250 frames a second,
/// faster than any screen shows them.
const SHORTEST_FRAME: std::time::Duration = std::time::Duration::from_millis(4);

/// How long to wait before starting a frame, the last having started
/// `since_last` ago: nothing at a screen's rate, the rest of
/// [`SHORTEST_FRAME`] when frames come faster than any screen takes them.
fn frame_pause(since_last: Option<std::time::Duration>) -> Option<std::time::Duration> {
    since_last.and_then(|since| SHORTEST_FRAME.checked_sub(since)).filter(|pause| !pause.is_zero())
}

/// The width of the island of tools at the top right of the viewport: eleven
/// tools, three dividers and its padding.
const SHADING_ISLAND: f32 = 4.0 * 2.0 + TOOL * 11.0 + 9.0 * 3.0;

/// Whether the viewport's chip has room for its second half - what lights
/// the view, or the engine - beside the island of tools at the other end,
/// in a view `view` points wide, the two halves `title` and `detail` wide.
fn chip_has_room(view: f32, title: f32, detail: f32, rendered: bool) -> bool {
    let chip = 28.0 + title + 8.0 + detail + 12.0 + if rendered { 12.0 } else { 0.0 };
    OVERLAY_INSET + chip + 8.0 <= view - OVERLAY_INSET - SHADING_ISLAND
}

/// How far the viewport's islands sit in from its edges.
const OVERLAY_INSET: f32 = 12.0;
/// An island's thickness: a tool and its padding.
const ISLAND: f32 = TOOL + 8.0;
/// A tool button over the viewport.
const TOOL: f32 = 28.0;

/// The rail of Inspector pages: wide enough for each page's name under its
/// icon.
const RAIL: f32 = 76.0;

/// The height of one of the rail's items, and the gap under it.
const RAIL_ITEM: f32 = 50.0;
const RAIL_GAP: f32 = 3.0;

/// One item of the inspector's rail at `y`, which it moves on past itself:
/// an icon in the item's colour over its name, tinted with a bar at the
/// rail's edge while `on`. The whole width of the rail and the gap under it
/// take the click, so there is no dead strip between two items or beside
/// one.
#[allow(clippy::too_many_arguments)]
fn rail_item(ui: &mut egui::Ui, rail: egui::Rect, y: &mut f32, icon: icons::Icon, hue: egui::Color32, label: &str, detail: &str, keys: &str, on: bool) -> egui::Response {
    let p = theme::p();
    let item = egui::Rect::from_min_size(egui::pos2(rail.left() + 6.0, *y), egui::vec2(rail.width() - 12.0, RAIL_ITEM));
    let hit = egui::Rect::from_min_max(egui::pos2(rail.left(), *y - RAIL_GAP * 0.5), egui::pos2(rail.right(), *y + RAIL_ITEM + RAIL_GAP * 0.5));
    *y += RAIL_ITEM + RAIL_GAP;
    let response = icons::tip(ui.interact(hit, ui.id().with(("rail", label)), egui::Sense::click()), label, detail, keys);
    response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, on, label));
    let ease = ui.ctx().animate_bool_with_time(response.id.with("ease"), response.hovered(), 0.1);
    let painter = ui.painter();
    if on {
        painter.rect_filled(item, 10.0, hue.gamma_multiply(if p.dark { 0.18 } else { 0.13 }));
        painter.rect_filled(
            egui::Rect::from_min_max(egui::pos2(rail.left(), item.top() + 10.0), egui::pos2(rail.left() + 3.0, item.bottom() - 10.0)),
            1.5,
            hue,
        );
    } else if ease > 0.0 {
        painter.rect_filled(item, 10.0, p.hover.gamma_multiply(0.6 * ease));
    }
    let glyph = egui::Rect::from_center_size(egui::pos2(item.center().x, item.top() + 18.0), egui::Vec2::splat(19.0));
    // Each page in its own colour, so it is found by colour as much as by
    // shape; dimmer when another is showing.
    icons::paint(painter, glyph, icon, if on || response.hovered() { hue } else { hue.gamma_multiply(if p.dark { 0.8 } else { 0.85 }) });
    painter.text(
        egui::pos2(item.center().x, item.bottom() - 11.0),
        egui::Align2::CENTER_CENTER,
        label,
        if on { theme::strong(10.5) } else { egui::FontId::proportional(10.5) },
        if on || response.hovered() { p.text } else { p.text_dim },
    );
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

/// A side panel's heading: its icon on a badge in its colour, its name,
/// what it is for, and a button that puts it away.
fn panel_title(ui: &mut egui::Ui, icon: icons::Icon, hue: egui::Color32, title: &str, hint: &str, close: impl FnOnce(), close_hint: &str) {
    let p = theme::p();
    ui.add_space(14.0);
    ui.horizontal(|ui| {
        let (badge, _) = ui.allocate_exact_size(egui::Vec2::splat(34.0), egui::Sense::hover());
        theme::badge(ui.painter(), badge, icon, hue);
        ui.add_space(4.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            // Room kept for the close button, so a long line is cut short
            // of it rather than pushing it off the panel.
            ui.set_max_width((ui.available_width() - 34.0).max(60.0));
            ui.label(egui::RichText::new(title).font(theme::strong(15.5)).color(p.text));
            ui.add(egui::Label::new(egui::RichText::new(hint).size(11.5).color(p.text_dim)).wrap());
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
            if icons::button(ui, icons::Icon::Close, false, 26.0, egui::Sense::click())
                .on_hover_text(close_hint)
                .clicked()
            {
                close();
            }
        });
    });
    ui.add_space(10.0);
    let y = ui.cursor().top();
    let full = ui.clip_rect();
    ui.painter().line_segment(
        [egui::pos2(full.left(), y), egui::pos2(full.right(), y)],
        egui::Stroke::new(1.0_f32, p.line),
    );
    ui.add_space(12.0);
}

/// What the status line says when it has nothing else to.
const TIPS: [&str; 10] = [
    "drag a material from the library straight onto your model",
    "press Z to step through Wireframe, Solid, Material Preview and Rendered",
    "press D to flip between the render and the last fast view",
    "double-click a library tile to put it on the selected parts",
    "press F to frame the selection, Shift+F to frame everything",
    "the sun or moon at the top right changes the theme",
    "number fields take units and maths: try 2.5in or =120/2",
    "press Space to show or hide the Inspector, M for the library",
    "Edit graph on the Material page builds a material from nodes",
    "press H for the render statistics",
];

/// Light or dark, the theme, and the size: changed as they are clicked,
/// and kept for next time.
fn appearance_popover(ui: &mut egui::Ui) {
    let p = theme::p();
    let mut look = theme::appearance();
    let before = look;
    ui.set_width(312.0);
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        let (badge, _) = ui.allocate_exact_size(egui::Vec2::splat(28.0), egui::Sense::hover());
        theme::badge(ui.painter(), badge, icons::Icon::Palette, p.accent_text);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.label(egui::RichText::new("Appearance").font(theme::strong(14.5)).color(p.text));
            ui.label(egui::RichText::new("Kept for next time").size(11.5).color(p.text_dim));
        });
    });
    theme::section(ui, "Mode");
    theme::segmented(ui, &mut look.mode, &theme::Mode::ALL.map(|m| (m, m.label())));
    theme::section(ui, "Theme");
    let gap = 8.0;
    let each = (ui.available_width() - gap * 2.0) / 3.0;
    for row in theme::Flavor::ALL.chunks(3) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for flavor in row {
                let (rect, response) = ui.allocate_exact_size(egui::vec2(each, 74.0), egui::Sense::click());
                let chosen = look.flavor == *flavor;
                let sample = theme::palette(*flavor, p.dark);
                let painter = ui.painter();
                // A little window in the theme: its frame, a panel, a card
                // with a control lit in its accent.
                let window = egui::Rect::from_min_size(rect.min, egui::vec2(rect.width(), 52.0));
                painter.rect(window, 8.0, sample.panel, egui::Stroke::new(if chosen { 2.0_f32 } else { 1.0 }, if chosen { sample.accent } else if response.hovered() { p.line_strong } else { p.line }));
                let bar = egui::Rect::from_min_size(window.min + egui::vec2(1.0, 1.0), egui::vec2(window.width() - 2.0, 11.0));
                painter.rect_filled(bar, egui::Rounding { nw: 7.0, ne: 7.0, sw: 0.0, se: 0.0 }, sample.chrome);
                painter.circle_filled(bar.left_center() + egui::vec2(7.0, 0.0), 2.4, sample.accent);
                let card = egui::Rect::from_min_size(window.min + egui::vec2(7.0, 17.0), egui::vec2(window.width() - 14.0, 28.0));
                painter.rect_filled(card, 5.0, sample.card);
                painter.rect_filled(egui::Rect::from_min_size(card.min + egui::vec2(6.0, 7.0), egui::vec2(card.width() * 0.45, 4.0)), 2.0, sample.text_faint);
                painter.rect_filled(egui::Rect::from_min_size(card.min + egui::vec2(6.0, 16.0), egui::vec2(card.width() * 0.3, 5.0)), 2.5, sample.accent);
                if chosen {
                    let tick = egui::pos2(card.right() - 9.0, card.center().y);
                    painter.circle_filled(tick, 7.0, sample.accent);
                    icons::paint(painter, egui::Rect::from_center_size(tick, egui::Vec2::splat(9.0)), icons::Icon::Check, sample.on_accent);
                }
                painter.text(
                    egui::pos2(rect.center().x, rect.bottom() - 9.0),
                    egui::Align2::CENTER_CENTER,
                    flavor.label(),
                    if chosen { theme::strong(12.0) } else { egui::FontId::proportional(12.0) },
                    if chosen { p.text } else { p.text_dim },
                );
                if response.on_hover_text(flavor.blurb()).clicked() {
                    look.flavor = *flavor;
                }
            }
        });
    }
    theme::section(ui, "Size");
    theme::segmented(ui, &mut look.size, &theme::Size::ALL.map(|s| (s, s.label())));
    ui.add_space(4.0);
    ui.label(egui::RichText::new(look.flavor.blurb()).size(11.5).color(p.text_faint));
    if look != before {
        theme::set_appearance(ui.ctx(), look, true);
    }
}

/// Today, as `YYYY-MM-DD`, in local time. For `{date}` in filenames.
fn today() -> String {
    clock::date()
}

/// The time of day as `HH-MM-SS`, in local time. For `{time}` in filenames.
fn now() -> String {
    clock::time_for_filename()
}

/// Small convenience so the framing call reads clearly.
trait VecY {
    fn new_y(y: f32) -> Vec3;
}

impl VecY for Vec3 {
    fn new_y(y: f32) -> Vec3 {
        tequila_core::math::vec3(0.0, y, 0.0)
    }
}

#[cfg(test)]
mod frame_tests {
    use super::*;

    /// A turntable's frames queue one job each, the product turned to each
    /// frame and the document left as it was; a frame already rendered,
    /// under the name its render would take, is left out.
    #[test]
    fn frames_queue_a_job_each_and_skip_what_is_rendered() {
        let mut app = TequilaApp::for_tests();
        let directory = std::env::temp_dir().join(format!("tequila-queue-frames-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let mut settings = app.project.render_settings().clone();
        settings.output_directory = directory.display().to_string();
        settings.filename_template = "turn_{frame}".into();
        app.project.apply(tequila_scene::Command::SetRenderSettings { settings: Box::new(settings.clone()) }).unwrap();
        app.project
            .apply(tequila_scene::Command::SetAnimation { animation: Some(Box::new(tequila_scene::animation::Animation::turntable(3, 24.0, 360.0))) })
            .unwrap();
        let before = app.project.document().product_turn;
        assert_eq!(app.queue_frames(0, 99, None).len(), 3, "a job a frame");
        assert_eq!(app.project.document().product_turn, before, "queueing left the product turned");
        // Frame 1 on disk, as its render would name it: left out next time.
        let extension = crate::render_window::image_format(&settings).extension();
        std::fs::write(directory.join(format!("turn_0001.{extension}")), b"rendered").unwrap();
        assert!(app.project.frame_rendered(&settings, 1));
        assert_eq!(app.queue_frames(0, 2, None).len(), 2, "the rendered frame was queued again");
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// An exploded view's frames queue one job each, and the document is
    /// left as it was - shown part-way apart, it stays exactly that far
    /// apart, every part where it stood.
    #[test]
    fn an_exploded_views_frames_queue_and_leave_the_parts_where_they_were() {
        use tequila_scene::animation::{parts_to_explode, plan_moves, Animation, Direction};
        let project = Project::with_document(tequila_scene::demo::small_assembly(), Arc::new(tequila_scene::demo::studio_environment()));
        let mut app = TequilaApp::assemble(project, Vec::new(), read_library());
        let directory = std::env::temp_dir().join(format!("tequila-queue-exploded-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        let mut settings = app.project.render_settings().clone();
        settings.output_directory = directory.display().to_string();
        app.project.apply(tequila_scene::Command::SetRenderSettings { settings: Box::new(settings) }).unwrap();
        let document = app.project.document();
        let moves = plan_moves(document, &parts_to_explode(document, &[]), Direction::Y, 0.5);
        app.project.apply(tequila_scene::Command::SetAnimation { animation: Some(Box::new(Animation::exploded(5, 24.0, moves, true))) }).unwrap();
        app.project.apply(tequila_scene::Command::ExplodeProduct { amount: 0.3 }).unwrap();
        let before = app.project.document().clone();
        assert_eq!(app.queue_frames(0, 99, None).len(), 5, "a job a frame");
        let after = app.project.document();
        assert_eq!(after.exploded, before.exploded, "queueing changed how far apart it is shown");
        let transforms = |d: &tequila_scene::SceneDocument| d.tree.iter().map(|n| (n.id, n.transform)).collect::<Vec<_>>();
        assert_eq!(transforms(after), transforms(&before), "queueing left a part moved");
        let _ = std::fs::remove_dir_all(&directory);
    }
}

#[cfg(test)]
mod undo_tests {
    use super::*;
    use tequila_core::units::LengthUnit;
    use tequila_scene::units::ConversionMode;

    /// Ctrl+D copies the selected part in place: the copy shows the same
    /// mesh in the same material, it is selected (so the gizmo moves it off
    /// the original), and one undo takes it away.
    #[test]
    fn duplicating_selects_a_copy_that_shares_the_mesh() {
        let mut app = TequilaApp::for_tests();
        let part = app
            .project
            .document()
            .tree
            .iter()
            .find(|n| matches!(n.kind, tequila_scene::NodeKind::Part { .. }))
            .map(|n| n.id)
            .expect("the starter scene has a part");
        app.project.selection.select_many(vec![part], tequila_scene::selection::SelectionMode::Replace);
        let parts_before = app.project.document().tree.iter().filter(|n| matches!(n.kind, tequila_scene::NodeKind::Part { .. })).count();
        let meshes_before = app.project.document().geometry.len();
        app.duplicate_selection();
        let selected: Vec<_> = app.project.selection.nodes().collect();
        assert_eq!(selected.len(), 1);
        let (copy, original) = (app.project.document().tree.get(selected[0]).unwrap().clone(), app.project.document().tree.get(part).unwrap().clone());
        assert_ne!(copy.id, part, "the copy is selected, not the original");
        assert_eq!((copy.kind, copy.material, copy.transform), (original.kind, original.material, original.transform));
        assert_eq!(app.project.document().geometry.len(), meshes_before, "no mesh was added");
        assert_eq!(app.project.document().tree.iter().filter(|n| matches!(n.kind, tequila_scene::NodeKind::Part { .. })).count(), parts_before + 1);
        app.undo();
        assert!(!app.project.document().tree.contains(copy.id), "one undo takes the copy away");
        assert!(app.project.document().tree.contains(part));
    }

    /// Undoing a step that moved the camera takes the view back with it, and
    /// redo brings it forward again. The viewport writes its camera into the
    /// document every frame, so a view left where it was wrote the undone
    /// camera straight back - as a new step, which also lost the redo.
    #[test]
    fn undo_and_redo_take_the_view_with_the_camera() {
        let mut app = TequilaApp::for_tests();
        app.sync_viewport_camera();
        app.project.end_interaction();
        let before = app.project.camera().clone();

        // What the Scene tab does for "the model is the wrong size".
        app.project
            .apply(Command::SetUnits { unit: LengthUnit::Millimetre, mode: ConversionMode::ScaleScene })
            .unwrap();
        app.camera.adopt(app.project.camera());
        let after = app.project.camera().clone();
        assert_ne!(after, before, "the rescale should have moved the camera");

        app.undo();
        app.sync_viewport_camera();
        assert_eq!(*app.project.camera(), before);
        assert!(app.project.can_redo(), "the next frame wrote over the undone camera");

        app.redo();
        app.sync_viewport_camera();
        assert_eq!(*app.project.camera(), after);
    }

    /// UV pins, put down in the UV editor, are a step to undo like any other
    /// edit, and are saved with the project and there when it is opened
    /// again.
    #[test]
    fn uv_pins_undo_and_are_saved_with_the_project() {
        let mut app = TequilaApp::for_tests();
        let document = app.project.document();
        let node = document
            .tree
            .iter()
            .find(|n| n.mesh().and_then(|m| document.geometry.get(m)).is_some_and(|m| !m.uv_sets.is_empty() && m.vertex_count() > 3))
            .map(|n| n.id)
            .expect("a laid-out part in the demo scene");
        app.project.end_interaction();
        app.project.apply(Command::SetUvPins { node, set: 0, vertices: vec![3, 1] }).unwrap();
        app.project.end_interaction();
        let pins = |app: &TequilaApp| app.project.document().tree.get(node).unwrap().uv_pins.clone();
        assert_eq!(pins(&app), tequila_scene::uv::UvPins::from([(0, vec![1, 3])]));
        app.undo();
        assert!(pins(&app).is_empty(), "undone, no pins");
        app.redo();
        assert_eq!(pins(&app)[&0], vec![1, 3], "redone, pinned again");

        let path = std::env::temp_dir().join(format!("tequila-uv-pins-{}.tequila", std::process::id()));
        app.project.save(&path).unwrap();
        let mut reopened = Project::with_document(tequila_scene::SceneDocument::new(), Arc::new(tequila_scene::demo::studio_environment()));
        reopened.open(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(reopened.document().tree.get(node).unwrap().uv_pins[&0], vec![1, 3], "the pins came back with the project");
    }

    /// Help > About lays out, with or without a BUILD.txt beside the program.
    #[test]
    fn the_about_window_lays_out() {
        let mut app = TequilaApp::for_tests();
        app.show_about = true;
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1400.0, 900.0));
        for _ in 0..3 {
            let _ = ctx.run(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ctx| app.about_window(ctx));
        }
        assert!(app.show_about, "it closed itself");
        let note = read_build_note("\u{feff}Source: 5198cc44c7dc\nBuilt: 2026-10-15T14:06:02+08:00\nIncludes current working-tree changes.\n");
        assert_eq!(note, Some(("2026-10-15T14:06:02+08:00".to_string(), "5198cc44c7dc".to_string())), "the byte-order mark hid the source");
        // Every guide is in docs, where a program built in the checkout - in
        // its `target` folder, where cargo builds unless told otherwise -
        // finds it. Asked of that folder rather than of this test's own: a
        // test built into a target folder outside the checkout has no
        // checkout above it to look in.
        let checkout = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("the checkout");
        let guides = |found: &dyn Fn(&str, &str) -> Option<std::path::PathBuf>| GUIDES.iter().filter(|(_, packaged, docs, _)| found(packaged, &format!("docs/{docs}")).is_some()).count();
        let built_in_the_checkout = checkout.join("target").join("debug");
        assert_eq!(guides(&|packaged, source| shipped_file_from(&built_in_the_checkout, packaged, source)), GUIDES.len(), "a guide is missing from docs");
        // And this test, when it was built there, finds them itself.
        if std::env::current_exe().is_ok_and(|exe| exe.starts_with(checkout)) {
            assert_eq!(guides(&shipped_file), GUIDES.len(), "a guide is not found beside this build");
        }
    }

    /// A sample opens as a new project: its scene, no file of its own to be
    /// saved over, and not among the recent projects. Every sample ships
    /// with the picture the start screen shows for it.
    #[test]
    fn a_sample_opens_as_a_new_project() {
        let checkout = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut app = TequilaApp::for_tests();
        app.open_sample(&checkout.join(start_screen::SAMPLES[0].file));
        assert!(app.project.path.is_none(), "saving would write over the sample");
        assert!(app.recent.is_empty(), "the sample became a recent project");
        assert!(app.project.document().tree.iter().any(|n| n.name.starts_with("Shell")), "the headphones are not there");
        assert!(!app.project.has_unsaved_changes());
        for sample in &start_screen::SAMPLES {
            assert!(tequila_format::read_preview(&checkout.join(sample.file)).is_some(), "{} has no picture", sample.name);
        }
    }

    /// In a Mac app bundle the guides, BUILD.txt and the skill sit in
    /// `Contents/Resources`, not beside the executable in `Contents/MacOS`.
    #[test]
    fn shipped_files_are_found_in_a_mac_bundle() {
        let root = std::env::temp_dir().join(format!("tequila-bundle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let contents = root.join("Tequila.app").join("Contents");
        std::fs::create_dir_all(contents.join("MacOS")).unwrap();
        std::fs::create_dir_all(contents.join("Resources")).unwrap();
        std::fs::write(contents.join("Resources").join("BUILD.txt"), "Built: now\n").unwrap();
        assert_eq!(shipped_in(&contents.join("MacOS"), "BUILD.txt"), Some(contents.join("Resources").join("BUILD.txt")));
        assert_eq!(shipped_in(&contents.join("MacOS"), "PLUGINS.md"), None);
        // Beside the executable first, as on Windows; and a folder that is
        // not a bundle's is not looked past.
        std::fs::write(contents.join("MacOS").join("BUILD.txt"), "Built: beside\n").unwrap();
        assert_eq!(shipped_in(&contents.join("MacOS"), "BUILD.txt"), Some(contents.join("MacOS").join("BUILD.txt")));
        std::fs::create_dir_all(root.join("Tequila")).unwrap();
        std::fs::create_dir_all(root.join("Resources")).unwrap();
        std::fs::write(root.join("Resources").join("SCRIPTING.md"), "").unwrap();
        assert_eq!(shipped_in(&root.join("Tequila"), "SCRIPTING.md"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A close nobody was asked about - a Mac's Quit from the Dock, logging
    /// out - leaves unsaved work recoverable; an agreed close, or one with
    /// nothing unsaved, leaves nothing behind.
    #[test]
    fn an_unasked_close_keeps_unsaved_work_for_recovery() {
        let directory = std::env::temp_dir().join(format!("tequila-unasked-close-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        let session = |app: &mut TequilaApp, id: &str, edit: bool| {
            app.project.begin_session(&directory, id);
            if edit {
                app.project.apply(Command::AddGroup { parent: None, name: "Unsaved".into() }).unwrap();
            }
        };
        let left = || tequila_format::journal::recoverable(&directory, "").into_iter().map(|r| r.id).collect::<Vec<_>>();

        let mut unasked = TequilaApp::for_tests();
        session(&mut unasked, "unasked", true);
        unasked.end_session();
        assert_eq!(left(), vec!["unasked".to_string()], "the unsaved work was thrown away");
        tequila_format::journal::forget(&directory, "unasked");

        let mut agreed = TequilaApp::for_tests();
        session(&mut agreed, "agreed", true);
        agreed.close_approved = true;
        agreed.end_session();
        let mut scripted = TequilaApp::for_tests();
        session(&mut scripted, "scripted", true);
        scripted.quit_requested = true;
        scripted.end_session();
        let mut clean = TequilaApp::for_tests();
        session(&mut clean, "clean", false);
        clean.end_session();
        assert_eq!(left(), Vec::<String>::new());
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// Apply to selection (a library tile's double-click or menu) with a
    /// group selected puts the material on the group's parts: on the group
    /// itself it was never drawn.
    #[test]
    fn a_material_applied_to_a_selected_group_reaches_its_parts() {
        let mut app = TequilaApp::for_tests();
        let (entries, _) = tequila_format::library::read_directory_from(&library_tab::standard_library_path(), tequila_format::library::Source::Standard);
        let entry = entries.iter().find(|e| e.name == "Aluminium Spun").expect("ships").clone();
        let document = app.project.document();
        let group = document.tree.iter().find(|n| matches!(n.kind, tequila_scene::tree::NodeKind::Group)).map(|n| n.id).unwrap();
        let parts = tequila_scene::apply::parts_of(document, [group]);
        app.project.selection.select_many([group], SelectionMode::Replace);
        app.library_action(library_tab::LibraryAction::ApplyToSelection(Box::new(entry)));
        let document = app.project.document();
        for part in parts {
            let name = document.tree.get(part).and_then(|n| n.material).and_then(|k| document.materials.get(k)).map(|m| m.name.clone());
            assert_eq!(name.as_deref(), Some("Aluminium Spun"), "the part kept its old material");
        }
        // One undo takes it back.
        assert_eq!(app.project.undo_step().map(|(name, _)| name), Some("material.assign"));
    }

    /// Double-click selects the group around the part, and again the group
    /// around that, up to the outermost; a part in no group stays itself.
    #[test]
    fn a_double_click_steps_up_through_the_groups() {
        use tequila_scene::tree::{NodeId, NodeKind, SceneNode};
        let mut document = tequila_scene::SceneDocument::new();
        let ids: Vec<NodeId> = (1..=4).map(NodeId).collect();
        let mut nodes = vec![
            SceneNode::new(ids[0], "Mixer", NodeKind::Group),
            SceneNode::new(ids[1], "Housing", NodeKind::Group),
            SceneNode::new(ids[2], "Housing (Red)", NodeKind::Part { mesh: tequila_scene::tree::MeshKey(1) }),
            SceneNode::new(ids[3], "Loose", NodeKind::Part { mesh: tequila_scene::tree::MeshKey(1) }),
        ];
        nodes[1].parent = Some(ids[0]);
        nodes[2].parent = Some(ids[1]);
        let mesh = tequila_scene::geometry::Mesh::new(vec![Vec3::ZERO, tequila_core::math::vec3(1.0, 0.0, 0.0), tequila_core::math::vec3(0.0, 1.0, 0.0)], vec![0, 1, 2]);
        tequila_scene::command::CommandBus::new()
            .apply(&mut document, Command::Import {
                payload: Box::new(tequila_scene::command::ImportPayload {
                    meshes: vec![(tequila_scene::tree::MeshKey(1), mesh.into())],
                    textures: Vec::new(),
                    materials: Vec::new(),
                    nodes,
                    roots: vec![ids[0], ids[3]],
                }),
            })
            .unwrap();
        // A piece of a body: first its body, then the assembly, then it stays there.
        assert_eq!(enclosing_group(&document, ids[2], &[]), Some(ids[1]));
        assert_eq!(enclosing_group(&document, ids[2], &[ids[1]]), Some(ids[0]));
        assert_eq!(enclosing_group(&document, ids[2], &[ids[0]]), Some(ids[0]));
        // From another selection, its own group again.
        assert_eq!(enclosing_group(&document, ids[2], &[ids[3]]), Some(ids[1]));
        assert_eq!(enclosing_group(&document, ids[3], &[]), None);
    }

    #[test]
    fn a_workspace_window_is_fitted_and_then_maximized() {
        let first = egui::vec2(1440.0, 900.0);
        // A 1920 x 1080 laptop at 125%: too tall, so fitted first, and only
        // then maximized - never resized once maximized.
        let commands = startup_window(first, egui::vec2(1536.0, 864.0), true);
        assert_eq!(
            commands,
            vec![egui::ViewportCommand::InnerSize(egui::vec2(1440.0, 864.0 * 0.86)), egui::ViewportCommand::Maximized(true)]
        );
        // At 150%, the same.
        let commands = startup_window(first, egui::vec2(1280.0, 720.0), true);
        assert!(matches!(commands.as_slice(), [egui::ViewportCommand::InnerSize(_), egui::ViewportCommand::Maximized(true)]), "{commands:?}");
        // A screen it fits: maximized alone.
        assert_eq!(startup_window(first, egui::vec2(1920.0, 1080.0), true), vec![egui::ViewportCommand::Maximized(true)]);
        // A capture or a test that asked for a width: fitted, not maximized.
        assert_eq!(startup_window(first, egui::vec2(1536.0, 864.0), false).last(), Some(&egui::ViewportCommand::InnerSize(egui::vec2(1440.0, 864.0 * 0.86))));
    }

    #[test]
    fn the_window_fits_a_laptop_screen() {
        let first = egui::vec2(1440.0, 900.0);
        // A 13-inch MacBook Air: the height goes to the menu bar and Dock.
        let air = fitted_window(first, egui::vec2(1470.0, 956.0)).expect("too tall for it");
        assert!(air.y <= 956.0 * 0.86 && air.x <= 1470.0, "{air:?}");
        // A desktop monitor fits it already; nothing shrinks past the minimum.
        assert_eq!(fitted_window(first, egui::vec2(1920.0, 1080.0)), None);
        assert_eq!(fitted_window(first, egui::vec2(600.0, 400.0)), Some(egui::vec2(640.0, 480.0)));
    }

    /// The size at the window's bottom right in Solid on the graphics card,
    /// on a Retina screen: the view's pixels, whatever picture the renderer
    /// put up last. Selecting a part once had it put up an empty one at a
    /// pixel a point, and the size went from 2104 x 1182 to 1052 x 591 and
    /// stayed; back from the Rendered view, it gave that view's picture.
    /// The renderer's own pictures are measured as they are.
    #[test]
    fn the_status_bar_gives_the_graphics_cards_solid_the_views_own_pixels() {
        let view = (1052, 591);
        assert_eq!(view_size_shown(true, (0, 0), view, 2.0), (2104, 1182));
        assert_eq!(view_size_shown(true, (1052, 591), view, 2.0), (2104, 1182), "a picture at a pixel a point");
        assert_eq!(view_size_shown(true, (1920, 1079), view, 2.0), (2104, 1182), "the Rendered view's, from before");
        assert_eq!(view_size_shown(true, (1920, 1079), view, 1.0), (1052, 591), "a standard screen");
        // The Rendered view held to the render's pixels, and the processor's
        // Solid at a pixel a point, are what they are.
        assert_eq!(view_size_shown(false, (1920, 1079), view, 2.0), (1920, 1079));
        assert_eq!(view_size_shown(false, (1052, 591), view, 2.0), (1052, 591));
        assert_eq!(view_size_shown(false, (0, 0), view, 2.0), (2104, 1182), "before the renderer's first picture");
    }

    /// The preview has the viewport's pixels, but no more than the final
    /// render has, in the viewport's shape: a 27-inch Retina screen's 2560 x
    /// 1440 points, 5120 x 2880 pixels, preview a 1920 x 1080 render at its
    /// own 1920 x 1080. A viewport with fewer pixels keeps its own.
    #[test]
    fn the_preview_has_no_more_pixels_than_the_render() {
        assert_eq!(preview_pixels((2560, 1440), 2.0, (1920, 1080)), ((1920, 1080), 0.75));
        assert_eq!(preview_pixels((800, 600), 2.0, (1920, 1080)), ((1600, 1200), 2.0), "fewer pixels than the render: as they are");
        let ((w, h), ppp) = preview_pixels((1000, 1000), 1.0, (1920, 1080));
        assert!(w * h <= 1920 * 1080 && (w as f32 - h as f32).abs() <= 1.0, "a square viewport stays square: {w} x {h}");
        assert!((ppp - w as f32 / 1000.0).abs() < 1e-6);
        // The viewport, at its size, asks for that.
        let mut app = TequilaApp::for_tests();
        app.show_render_frame = false;
        let settings = tequila_scene::render::RenderSettings { width: 160, height: 120, ..app.project.render_settings().clone() };
        app.project.apply(Command::SetRenderSettings { settings: Box::new(settings) }).unwrap();
        app.set_view_mode(view_mode::ViewMode::Rendered);
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        let mut input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(200.0, 150.0))), ..Default::default() };
        input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(2.0);
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().frame(egui::Frame::none()).show(ctx, |ui| app.viewport(ui));
        });
        let request = app.orchestrator.request().expect("the viewport asked for nothing");
        assert_eq!((request.width, request.height), (160, 120), "the render's 160 x 120, not the viewport's 400 x 300");
        assert!((request.pixels_per_point - 0.8).abs() < 1e-5, "{}", request.pixels_per_point);
    }

    /// On a Retina screen the Rendered viewport asks for the screen's own
    /// pixels, which Cycles renders. It asked for a pixel per point, which
    /// there is a picture half the viewport's size, stretched over it. A
    /// screen of one pixel per point still asks for a pixel per point,
    /// whatever the text size. Tequila's own renderer, once the view is
    /// still, traces the screen's own pixels too where the graphics card can
    /// denoise them, and a pixel per point where it cannot.
    #[test]
    fn a_retina_viewport_asks_for_the_screens_own_pixels() {
        // The screen's pixels per point, the text size's zoom, and the
        // picture's pixels per point of viewport: 1.84 is a MacBook's at
        // the Compact size.
        for (native, zoom, scale) in [(2.0, 0.92, 1.84f32), (2.0, 1.0, 2.0), (1.0, 0.92, 1.0), (1.0, 1.0, 1.0)] {
            let mut app = TequilaApp::for_tests();
            // The whole viewport: this is about pixels per point, not about
            // the render frame's shape.
            app.show_render_frame = false;
            // Tequila's renderer, which any test machine has: Cycles on a
            // graphics card renders the size asked for.
            let settings = tequila_scene::render::RenderSettings {
                engine: tequila_scene::render::RenderEngine::Tequila,
                ..app.project.render_settings().clone()
            };
            app.project.apply(Command::SetRenderSettings { settings: Box::new(settings) }).unwrap();
            app.set_view_mode(view_mode::ViewMode::Rendered);
            let ctx = egui::Context::default();
            crate::theme::install_fonts(&ctx);
            ctx.options_mut(|o| o.zoom_factor = zoom);
            let mut input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(200.0, 150.0))),
                ..Default::default()
            };
            input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(native);
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().frame(egui::Frame::none()).show(ctx, |ui| app.viewport(ui));
            });
            assert_eq!(app.viewport_size, (200, 150));
            let request = app.orchestrator.request().expect("the viewport asked for nothing");
            let expected = ((200.0 * scale).round() as usize, (150.0 * scale).round() as usize);
            assert_eq!((request.width, request.height), expected, "at {native} pixels a point and a zoom of {zoom}");
            assert!((request.pixels_per_point - scale).abs() < 1e-5, "{} at {native} and {zoom}", request.pixels_per_point);
            // Tequila's own renderer: the screen's own pixels at rest where
            // the graphics card denoises, a pixel per point where not.
            let traced = if tequila_denoise::GpuDenoiser::shared().is_ok() { expected } else { (200, 150) };
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            let mut seen = 0;
            loop {
                if let Some(image) = app.orchestrator.take_image(&mut seen) {
                    if image.resolution_divisor == 1 {
                        assert_eq!((image.width, image.height), traced, "traced at {native} pixels a point");
                        break;
                    }
                }
                assert!(std::time::Instant::now() < deadline, "no full-size picture at {native} pixels a point");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }

    /// With the render frame on (the default), the viewport renders at the
    /// render's shape: a 16:9 render in a 4:3 viewport asks for a 16:9
    /// picture across its width, so nothing on screen is cut from the
    /// render. Turned off, the picture fills the viewport again.
    #[test]
    fn the_viewport_takes_the_renders_shape() {
        let mut app = TequilaApp::for_tests();
        assert!(app.show_render_frame, "the render frame is on by default");
        let settings = tequila_scene::render::RenderSettings {
            engine: tequila_scene::render::RenderEngine::Tequila,
            width: 1920,
            height: 1080,
            ..app.project.render_settings().clone()
        };
        app.project.apply(Command::SetRenderSettings { settings: Box::new(settings) }).unwrap();
        app.set_view_mode(view_mode::ViewMode::Rendered);
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        let run = |app: &mut TequilaApp| {
            let mut input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 300.0))),
                ..Default::default()
            };
            input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(1.0);
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().frame(egui::Frame::none()).show(ctx, |ui| app.viewport(ui));
            });
        };
        run(&mut app);
        assert_eq!(app.viewport_size, (400, 225), "the picture is not the render's shape");
        let request = app.orchestrator.request().expect("the viewport asked for nothing");
        assert_eq!((request.width, request.height), (400, 225));
        assert!(app.viewport_rect.center().distance(egui::pos2(200.0, 150.0)) <= 0.5, "the picture is not centred");

        app.show_render_frame = false;
        run(&mut app);
        assert_eq!(app.viewport_size, (400, 300), "with the frame off the picture fills the viewport");
    }

    /// Import a file through the same path the File menu and a drop take.
    fn import_through_the_menu(app: &mut TequilaApp, path: std::path::PathBuf) {
        let (sender, receiver) = std::sync::mpsc::channel();
        let _ = sender.send(tequila_import::read_file(&path).and_then(project::PreparedImport::prepare).map(Arrived::Prepared));
        app.imports.push(PendingImport {
            name: path.file_name().unwrap().to_string_lossy().into_owned(),
            path,
            receiver,
            document_epoch: app.project.document_epoch(),
            update: None,
            started: std::time::Instant::now(),
            plan: None,
        });
        app.poll_imports();
    }

    /// The menu's Reload from file divides a CAD model as finely as it was,
    /// not at the default.
    #[test]
    fn reload_from_file_keeps_the_models_tessellation() {
        let directory = std::env::temp_dir().join(format!("tequila-menu-reload-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let file = directory.join("fixture.step");
        std::fs::write(&file, include_bytes!("../../crates/tequila-import/tests/data/two_bodies.step")).unwrap();
        let mut app = TequilaApp::for_tests();
        import_through_the_menu(&mut app, file);
        let pin = app.project.document().tree.iter().find(|n| n.name == "Pin").expect("a pin").id;
        let divided = |app: &TequilaApp| {
            let document = app.project.document();
            let root = tequila_scene::reimport::import_roots(document, pin)[0];
            let quality = document.tree.get(root).unwrap().metadata.get(tequila_import::step::TESSELLATION).cloned();
            let mesh = document.tree.get(pin).unwrap().mesh().expect("a mesh");
            (quality.unwrap_or_default(), document.geometry.get(mesh).unwrap().indices.len() / 3)
        };
        let finish = |app: &mut TequilaApp| {
            let started = std::time::Instant::now();
            while !app.imports.is_empty() {
                assert!(started.elapsed().as_secs() < 60, "the update never arrived");
                std::thread::sleep(std::time::Duration::from_millis(5));
                app.poll_imports();
            }
        };

        let medium = divided(&app);
        app.retessellate(pin, tequila_import::step::Tessellation::Ultra);
        finish(&mut app);
        let ultra = divided(&app);
        assert!(ultra.1 > medium.1, "{ultra:?} from {medium:?}");
        app.update_model(pin, false);
        finish(&mut app);
        assert_eq!(divided(&app), ultra, "Reload from file changed the tessellation");
        let _ = std::fs::remove_dir_all(&directory);
    }

    fn names(app: &TequilaApp) -> Vec<String> {
        app.project.document().tree.iter().map(|n| n.name.clone()).collect()
    }

    /// A first model replaces the starter sphere, as one undo step, keeping
    /// the look; a scene that is more than the starter keeps everything,
    /// and a failed import leaves the starter where it was.
    #[test]
    fn a_first_import_replaces_the_starter_sphere() {
        let folder = std::env::temp_dir().join(format!("tequila-starter-import-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let plate = folder.join("plate.obj");
        std::fs::write(&plate, "v 0 0 0\nv 0.1 0 0\nv 0.1 0.1 0\nf 1 2 3\n").unwrap();

        let mut app = TequilaApp::for_tests();
        app.project
            .apply(Command::SetEnvironmentParameter {
                parameter: tequila_scene::command::EnvironmentParameter::new(tequila_scene::command::EnvParam::Brightness, tequila_scene::command::EnvValue::Scalar(1.7)),
            })
            .unwrap();
        import_through_the_menu(&mut app, plate.clone());
        let after = names(&app);
        assert!(!after.iter().any(|n| n == "Demo" || n == "Sphere"), "the starter stayed: {after:?}");
        assert!(after.iter().any(|n| n.starts_with("plate")), "{after:?}");
        assert_eq!(app.project.document().environment.brightness, 1.7, "the look was lost");
        // The framing that follows an import is a step of its own, as ever;
        // under it, the starter's removal and the import are one.
        assert_eq!(app.project.undo_step().map(|(name, _)| name), Some("camera.set"));
        app.undo();
        assert_eq!(app.project.undo_step(), Some(("scene.import", 2)));
        app.undo();
        assert_eq!(names(&app), vec!["Demo".to_string(), "Sphere".to_string()], "not one undo step");

        // More than the starter: a second model sits beside the first.
        import_through_the_menu(&mut app, plate.clone());
        import_through_the_menu(&mut app, plate.clone());
        assert_eq!(names(&app).iter().filter(|n| n.starts_with("plate")).count(), 2, "{:?}", names(&app));

        // A file that does not read leaves the starter.
        let mut app = TequilaApp::for_tests();
        let broken = folder.join("broken.obj");
        std::fs::write(&broken, "this is not a model").unwrap();
        import_through_the_menu(&mut app, broken);
        assert_eq!(names(&app), vec!["Demo".to_string(), "Sphere".to_string()]);
        let _ = std::fs::remove_dir_all(&folder);
    }
}

#[cfg(test)]
mod selection_and_screenshot_tests {
    use super::*;

    /// One frame of the viewport, `size` points, at a pixel a point.
    fn draw_viewport(app: &mut TequilaApp, ctx: &egui::Context, size: egui::Vec2) {
        let mut input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)), ..Default::default() };
        input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(1.0);
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().frame(egui::Frame::none()).show(ctx, |ui| app.viewport(ui));
        });
    }

    /// A click on the floor deselects, as a click on the background does,
    /// and a click on a part still selects it. The cause of "clicking
    /// empty space doesn't deselect": in Material Preview and Rendered the
    /// floor is a surface the click's ray meets, with no part of its own,
    /// and a hit on it was taken as "something was clicked" and left the
    /// selection as it was. Shift held, a click on the floor still adds
    /// nothing and takes nothing away.
    #[test]
    fn a_click_on_the_floor_deselects_and_a_click_on_a_part_selects() {
        let mut app = TequilaApp::for_tests();
        app.show_render_frame = false;
        // Tequila's renderer, which any test machine has.
        let settings = tequila_scene::render::RenderSettings {
            engine: tequila_scene::render::RenderEngine::Tequila,
            ..app.project.render_settings().clone()
        };
        app.project.apply(Command::SetRenderSettings { settings: Box::new(settings) }).unwrap();
        app.set_view_mode(view_mode::ViewMode::Rendered);
        // Looking down on the product, as a product shot does: the floor
        // all round it.
        app.camera.set_standard_view(StandardView::Isometric);
        app.frame(true);
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        draw_viewport(&mut app, &ctx, egui::vec2(240.0, 180.0));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while app.orchestrator.picker().is_none() {
            assert!(std::time::Instant::now() < deadline, "the viewport built nothing to pick");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let picker = app.orchestrator.picker().unwrap();
        let rect = app.viewport_rect;
        let (mut floor, mut part, mut sky) = (None, None, None);
        let mut counts = [0usize; 3];
        for y in (2..rect.height() as i32).step_by(4) {
            for x in (2..rect.width() as i32).step_by(4) {
                let at = rect.min + egui::vec2(x as f32, y as f32);
                let Some(hit) = gizmo_ui::ray_through(&app.camera.camera, rect, at).and_then(|ray| picker.pick(&ray)) else {
                    sky.get_or_insert(at);
                    counts[2] += 1;
                    continue;
                };
                match app.project.mapping().node_of(hit.instance) {
                    Some(node) => {
                        part.get_or_insert((at, node));
                        counts[0] += 1;
                    }
                    None => {
                        floor.get_or_insert(at);
                        counts[1] += 1;
                    }
                }
            }
        }
        let catchers = app.project.scene().instances.iter().filter(|i| i.shadow_catcher.is_some()).count();
        let Some(floor) = floor else {
            panic!(
                "no click met the floor: {counts:?} parts, floor, nothing; {catchers} floors in the scene; camera at {:?} looking {:?}",
                app.camera.camera.position(),
                app.camera.camera.forward()
            );
        };
        let (on_part, node) = part.expect("a part in view");

        app.pick_at(egui::Modifiers::NONE, rect, Some(on_part));
        assert!(app.project.selection.active().is_some(), "a click on a part ({node:?}) did not select it");
        app.pick_at(egui::Modifiers::SHIFT, rect, Some(floor));
        assert!(app.project.selection.active().is_some(), "Shift and a click on the floor took the part away");
        app.pick_at(egui::Modifiers::NONE, rect, Some(floor));
        assert!(app.project.selection.active().is_none(), "a click on the floor kept the selection");
        // And the background, past the floor, where there is some in view.
        if let Some(sky) = sky {
            app.pick_at(egui::Modifiers::NONE, rect, Some(on_part));
            app.pick_at(egui::Modifiers::NONE, rect, Some(sky));
            assert!(app.project.selection.active().is_none(), "a click on the background kept the selection");
        }
    }

    /// Ctrl+A selects everything and Ctrl+Shift+A nothing (Cmd on a Mac),
    /// and the second does not also select everything as the first.
    #[test]
    fn ctrl_shift_a_deselects_all_and_ctrl_a_selects_all() {
        let mut app = TequilaApp::for_tests();
        let ctx = egui::Context::default();
        let press = |app: &mut TequilaApp, modifiers: egui::Modifiers| {
            let input = egui::RawInput {
                modifiers,
                events: vec![egui::Event::Key { key: egui::Key::A, physical_key: None, pressed: true, repeat: false, modifiers }],
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| app.global_hotkeys(ctx));
        };
        let command = egui::Modifiers { ctrl: !cfg!(target_os = "macos"), mac_cmd: cfg!(target_os = "macos"), command: true, ..Default::default() };
        press(&mut app, command);
        let everything = app.project.selection.nodes().count();
        assert!(everything > 0, "Ctrl+A selected nothing");
        press(&mut app, egui::Modifiers { shift: true, ..command });
        assert_eq!(app.project.selection.nodes().count(), 0, "Ctrl+Shift+A left a selection");
        press(&mut app, command);
        assert_eq!(app.project.selection.nodes().count(), everything);
    }

    /// Frames are not started faster than a screen can show them, and a
    /// frame at a screen's rate waits for nothing.
    #[test]
    fn frames_no_screen_shows_are_not_drawn() {
        use std::time::Duration;
        assert_eq!(frame_pause(None), None, "the first frame");
        assert_eq!(frame_pause(Some(Duration::from_micros(1930))), Some(Duration::from_micros(2070)), "518 a second is held to 250");
        assert_eq!(frame_pause(Some(Duration::from_micros(4167))), None, "a 240 Hz screen's frames are not held");
        assert_eq!(frame_pause(Some(Duration::from_micros(8333))), None);
        assert_eq!(frame_pause(Some(Duration::from_millis(4))), None);
    }

    /// The viewport's chip gives up its second half rather than run under
    /// the tools beside it.
    #[test]
    fn the_chip_is_cut_short_where_the_tools_leave_no_room() {
        // "Material Preview" and "environment light, no shadows", about.
        let (title, detail) = (100.0, 170.0);
        assert!(chip_has_room(900.0, title, detail, false), "a wide view shows both");
        assert!(!chip_has_room(520.0, title, detail, false), "a narrow one ran the detail under the tools");
        // The edge: one point either side.
        let edge = OVERLAY_INSET * 2.0 + SHADING_ISLAND + 8.0 + 28.0 + title + 8.0 + detail + 12.0;
        assert!(chip_has_room(edge, title, detail, false) && !chip_has_room(edge - 1.0, title, detail, false));
        assert!(!chip_has_room(edge, title, detail, true), "the Rendered view's arrow takes room too");
    }

    /// Ctrl+, (Cmd+, on a Mac) opens Preferences, and the navigation
    /// settings are what the view's own moves read.
    #[test]
    fn ctrl_comma_opens_preferences() {
        let mut app = TequilaApp::for_tests();
        let ctx = egui::Context::default();
        let command = egui::Modifiers { ctrl: !cfg!(target_os = "macos"), mac_cmd: cfg!(target_os = "macos"), command: true, ..Default::default() };
        let input = egui::RawInput {
            modifiers: command,
            events: vec![egui::Event::Key { key: egui::Key::Comma, physical_key: None, pressed: true, repeat: false, modifiers: command }],
            ..Default::default()
        };
        assert!(!app.preferences.open);
        let _ = ctx.run(input, |ctx| app.global_hotkeys(ctx));
        assert!(app.preferences.open, "Ctrl+, did not open Preferences");
        // And the window draws, every page of it and a search, without a
        // setting changing under it.
        let before = app.prefs.clone();
        for page in preferences::Page::ALL {
            app.preferences.page = page;
            let _ = ctx.run(egui::RawInput::default(), |ctx| app.preferences_window(ctx));
        }
        app.preferences.search = "gizmo".into();
        let _ = ctx.run(egui::RawInput::default(), |ctx| app.preferences_window(ctx));
        assert_eq!(app.prefs, before);
        assert!(app.preferences.open);
    }

    /// Shift+H hides the selection's outline and Shift+G the gizmo, and each
    /// shows it again; the selection stays, so its material stays in the
    /// panel. Ctrl+H still hides the selected parts rather than the outline.
    #[test]
    fn shift_h_hides_the_outline_and_shift_g_the_gizmo_keeping_the_selection() {
        let mut app = TequilaApp::for_tests();
        let ctx = egui::Context::default();
        let press = |app: &mut TequilaApp, key: egui::Key, modifiers: egui::Modifiers| {
            let input = egui::RawInput {
                modifiers,
                events: vec![egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }],
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| app.global_hotkeys(ctx));
        };
        let mut selection = std::mem::take(&mut app.project.selection);
        selection.select_all(app.project.document());
        app.project.selection = selection;
        let selected = app.project.selection.nodes().count();
        app.refresh_outline();
        assert!(!app.outlined.is_empty(), "the selection is outlined");

        press(&mut app, egui::Key::H, egui::Modifiers::SHIFT);
        assert!(!app.show_selection_outline);
        app.refresh_outline();
        assert!(app.outlined.is_empty(), "Shift+H left the outline");
        assert_eq!(app.project.selection.nodes().count(), selected, "and the selection stays");
        press(&mut app, egui::Key::H, egui::Modifiers::SHIFT);
        app.refresh_outline();
        assert!(app.show_selection_outline && !app.outlined.is_empty(), "Shift+H again shows it");

        press(&mut app, egui::Key::G, egui::Modifiers::SHIFT);
        assert!(!app.show_gizmo, "Shift+G hides the gizmo");
        assert_eq!(app.project.selection.nodes().count(), selected);
        press(&mut app, egui::Key::G, egui::Modifiers::SHIFT);
        assert!(app.show_gizmo, "Shift+G again shows it");

        // Ctrl+H (Ctrl on a Mac too, whose Cmd+H the system takes) hides the
        // selected parts, and leaves the outline as it was.
        press(&mut app, egui::Key::H, egui::Modifiers::CTRL);
        assert!(app.show_selection_outline, "Ctrl+H hid the outline");
    }

    /// The statistics say which engine made the picture and on what, and
    /// end with the window's frame rate and Tequila's memory.
    #[test]
    fn the_statistics_name_the_engine_and_show_speed_and_memory() {
        use tequila_scene::render::RenderEngine;
        let mut app = TequilaApp::for_tests();
        app.shading = orchestrator::Shading::Rendered;
        let start = std::time::Instant::now();
        for i in 0..30u64 {
            app.readout.frame(start + std::time::Duration::from_millis(i * 20));
            app.readout.moved(start + std::time::Duration::from_millis(i * 20 + 1));
        }
        app.image = orchestrator::DisplayImage { engine: RenderEngine::CyclesGpu, samples: 64, denoised: true, ..Default::default() };
        let lines = app.hud_lines(start);
        assert!(lines.iter().any(|l| l.starts_with("Cycles · graphics card") && l.ends_with("denoised")), "{lines:?}");
        assert!(lines.iter().any(|l| l == "64 spp"), "Cycles has no convergence to show: {lines:?}");
        assert!(lines.iter().any(|l| l.starts_with("50 fps   slowest 20 ms")), "{lines:?}");
        let memory = lines.last().expect("lines");
        assert!(memory.starts_with("memory ") && memory.contains(" of "), "{lines:?}");

        // A Cycles that would not start fell back: the frame says so.
        app.image.engine = RenderEngine::Tequila;
        let lines = app.hud_lines(start);
        assert!(lines.iter().any(|l| l.starts_with("Tequila · ")), "{lines:?}");
    }

    /// P's Screenshot is the picture as it shows, without the selection's
    /// outline, at the preview's own size, into the folder chosen; a second
    /// in the same second is a second file.
    #[test]
    fn a_screenshot_is_the_picture_without_its_outline() {
        let mut app = TequilaApp::for_tests();
        let folder = std::env::temp_dir().join(format!("tequila-app-screenshots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        app.screenshots.folder = Some(folder.clone());
        let (width, height) = (6usize, 4usize);
        let mut pixels: Vec<u8> = (0..width * height).flat_map(|i| [i as u8 * 10, 20, 30, 255]).collect();
        // Pixel 5 ringed, as the outline rings what is selected.
        pixels[20..23].copy_from_slice(&[0, 200, 180]);
        app.image = orchestrator::DisplayImage { width, height, pixels, under_outline: vec![(5, [50, 20, 30])], ..Default::default() };
        assert!(!app.gpu_solid(), "the test's viewport is the processor's");
        app.take_screenshot();
        let first = app.last_screenshot.clone().expect("nothing was saved");
        assert_eq!(first.parent(), Some(folder.as_path()));
        let name = first.file_name().unwrap().to_string_lossy().into_owned();
        let project = crate::render_window::project_name(&app.project.document().meta.name, None);
        assert!(name.starts_with(&format!("{project} ")) && name.ends_with(".png"), "{name}");
        let decoder = png::Decoder::new(std::fs::File::open(&first).unwrap());
        let mut reader = decoder.read_info().unwrap();
        let mut saved = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut saved).unwrap();
        assert_eq!((info.width, info.height), (width as u32, height as u32), "not at the preview's own size");
        assert_eq!(&saved[20..24], &[50, 20, 30, 255], "the outline was saved with the picture");
        assert_eq!(&saved[24..28], &[60, 20, 30, 255]);
        app.take_screenshot();
        assert_ne!(app.last_screenshot.as_ref(), Some(&first), "the second wrote over the first");
        assert!(first.is_file());
        let _ = std::fs::remove_dir_all(&folder);
    }
}

#[cfg(test)]
mod inspector_tests {
    use super::*;

    /// Every page of the inspector is laid out to its panel's width, at
    /// the panel's narrowest, with a part selected and with nothing
    /// selected. A row wider than the panel used to widen the panel itself,
    /// for every page, until the application was closed: the Material
    /// page's three buttons did, and the Scripting page's log.
    #[test]
    fn no_page_of_the_inspector_is_wider_than_its_panel() {
        let mut app = TequilaApp::for_tests();
        // Something for the Scripting page's log to cut short.
        app.activity.record(
            "test",
            "screenshot /a/very/long/path/that/would/run/off/the/edge/of/any/panel/at/all/shot.png".into(),
            scripting_tab::Outcome::Ok,
            String::new(),
        );
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::style_for_tests(&ctx);
        let part = app.project.document().tree.iter().find(|n| matches!(n.kind, tequila_scene::tree::NodeKind::Part { .. })).map(|n| n.id);
        assert!(part.is_some(), "the demo scene has a part to select");
        for selected in [None, part] {
            match selected {
                Some(id) => app.project.selection.select_many(vec![id], tequila_scene::selection::SelectionMode::Replace),
                None => app.project.selection.clear(),
            }
            for tab in ProjectTab::ALL {
                app.project_tab = tab;
                // Twice: a page's width settles on its second frame.
                for _ in 0..2 {
                    let input = egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(320.0, 900.0))),
                        ..Default::default()
                    };
                    let _ = ctx.run(input, |ctx| {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::none().inner_margin(egui::Margin { left: 14.0, right: 10.0, top: 0.0, bottom: 0.0 }))
                            .show(ctx, |ui| app.project_panel(ui));
                    });
                }
                let overflow = app.inspector_scrolled[4];
                assert!(overflow <= 0.5, "the {} page runs {overflow} points past its panel ({})", tab.label(), if selected.is_some() { "a part selected" } else { "nothing selected" });
            }
        }
    }

    /// The line under each page's title is short enough for the panel at
    /// its narrowest, and none ends mid-sentence: the Scripting page's read
    /// "…and see what has".
    #[test]
    fn every_page_says_what_it_is_for_in_a_short_line() {
        for tab in ProjectTab::ALL {
            let hint = tab.hint();
            assert!(hint.chars().count() <= 44, "{}: \"{hint}\" is too long for one line of the panel", tab.label());
            let last = hint.split_whitespace().last().unwrap_or_default();
            assert!(!["a", "an", "the", "and", "has", "to", "what"].contains(&last), "{}: \"{hint}\" stops mid-sentence", tab.label());
        }
    }

    /// A section dragged in the inspector is written to the settings file
    /// as it is dropped, and a Tequila started afresh from that file - after
    /// a restart, or an update, which leaves the settings folder alone -
    /// draws the page in that order.
    #[test]
    fn a_dragged_section_order_is_kept_and_comes_back_after_a_restart() {
        let folder = std::env::temp_dir().join(format!("tequila-section-order-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let file = folder.join("sections.txt");
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::style_for_tests(&ctx);
        let mut time = 0.0;
        let mut frame = |app: &mut TequilaApp, events: Vec<egui::Event>| {
            time += 1.0 / 60.0;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 1400.0))),
                time: Some(time),
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| app.inspector_panel(ctx));
        };
        let top_down = |ctx: &egui::Context| -> Vec<&'static str> {
            let mut drawn = sections::drawn(ctx, "environment");
            drawn.sort_by(|a, b| a.1.top().total_cmp(&b.1.top()));
            drawn.into_iter().map(|(k, _)| k).collect()
        };

        let mut app = TequilaApp::for_tests();
        app.sections_file = Some(file.clone());
        app.show_project = true;
        app.project_tab = ProjectTab::Environment;
        frame(&mut app, Vec::new());
        frame(&mut app, Vec::new());
        assert_eq!(top_down(&ctx), ["turn", "background", "ground", "sky", "pins"]);

        // Lighting pins' title dragged up above Turn and size's, as the
        // person who asked for it would.
        let drawn = sections::drawn(&ctx, "environment");
        let title = |key: &str| drawn.iter().find(|(k, _)| *k == key).unwrap().1.left_top() + egui::vec2(80.0, 18.0);
        let (from, to) = (title("pins"), title("turn") - egui::vec2(0.0, 14.0));
        let press = |at: egui::Pos2, pressed: bool| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        frame(&mut app, vec![egui::Event::PointerMoved(from), press(from, true)]);
        for step in 1..=10 {
            frame(&mut app, vec![egui::Event::PointerMoved(from + (to - from) * (step as f32 / 10.0))]);
        }
        frame(&mut app, vec![press(to, false)]);
        frame(&mut app, Vec::new());
        assert_eq!(app.sections.order("environment"), ["pins", "turn", "background", "ground", "sky"], "the drag did not move Lighting pins up");
        assert_eq!(top_down(&ctx), ["pins", "turn", "background", "ground", "sky"]);
        assert_eq!(sections::Store::load(&file), app.sections, "the drop was not written to the settings file");

        // Started again: a new application reading the settings folder, as
        // `assemble` does at start-up.
        let ctx_again = egui::Context::default();
        crate::theme::install_fonts(&ctx_again);
        crate::theme::style_for_tests(&ctx_again);
        let mut again = TequilaApp::for_tests();
        again.sections = sections::Store::load(&file);
        again.show_project = true;
        again.project_tab = ProjectTab::Environment;
        for _ in 0..2 {
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 1400.0))), ..Default::default() };
            let _ = ctx_again.run(input, |ctx| again.inspector_panel(ctx));
        }
        assert_eq!(top_down(&ctx_again), ["pins", "turn", "background", "ground", "sky"], "the order did not come back after a restart");
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// The Environment map kept in view stays where it is while the page
    /// under it scrolls; as it comes, it scrolls with the page; and on a
    /// panel too short to give it the room, it scrolls with the page though
    /// it is asked to stay.
    #[test]
    fn the_map_kept_in_view_stays_while_the_page_scrolls() {
        let mut app = TequilaApp::for_tests();
        app.project_tab = ProjectTab::Environment;
        // Pins enough for a page that scrolls.
        let pins = (0..6).map(|i| tequila_render_core::pins::softbox(&format!("Softbox {i}"), i as f32 * 40.0, 30.0, 0.8, 0.5, 12.0)).collect();
        app.project.apply(Command::SetEnvironmentPins { pins }).unwrap();
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::style_for_tests(&ctx);
        let draw = |app: &mut TequilaApp, height: f32, scroll: f32| {
            app.pending_inspector_scroll = Some(scroll);
            for _ in 0..2 {
                let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(340.0, height))), ..Default::default() };
                let _ = ctx.run(input, |ctx| {
                    egui::CentralPanel::default()
                        .frame(egui::Frame::none().inner_margin(egui::Margin { left: 14.0, right: 10.0, top: 0.0, bottom: 0.0 }))
                        .show(ctx, |ui| app.project_panel(ui));
                });
            }
            ctx.data(|d| d.get_temp::<egui::Rect>(egui::Id::new("environment-map-rect"))).expect("the map was drawn").top()
        };

        // As it comes: the map is part of the page, and scrolls with it.
        let top = draw(&mut app, 800.0, 0.0);
        let scrolled = draw(&mut app, 800.0, 150.0);
        assert!(app.inspector_scrolled[0] > 100.0, "the page did not scroll ({})", app.inspector_scrolled[0]);
        assert!(scrolled < top - 100.0, "the map stayed though it was not kept in view ({top} then {scrolled})");

        // Kept in view: above the page, still while the page scrolls.
        app.sections.set_map_in_view(true);
        let top = draw(&mut app, 800.0, 0.0);
        assert_eq!(app.environment_tab.map_pin, pin_panel::MapPin::On);
        let scrolled = draw(&mut app, 800.0, 150.0);
        assert!(app.inspector_scrolled[0] > 100.0, "the page under the map did not scroll ({})", app.inspector_scrolled[0]);
        assert_eq!(scrolled, top, "the map kept in view moved with the page");

        // A panel too short for it: it scrolls with the page, and says so.
        let top = draw(&mut app, 420.0, 0.0);
        assert_eq!(app.environment_tab.map_pin, pin_panel::MapPin::TooShort);
        let scrolled = draw(&mut app, 420.0, 150.0);
        assert!(scrolled < top - 100.0, "on a short panel the map should scroll with the page ({top} then {scrolled})");
    }

    /// The Material page's line names what the page is showing, as it
    /// follows the selection.
    #[test]
    fn the_material_page_names_the_part_it_shows() {
        let mut app = TequilaApp::for_tests();
        app.project_tab = ProjectTab::Material;
        app.project.selection.clear();
        assert_eq!(app.page_hint(), ProjectTab::Material.hint());
        let part = app.project.document().tree.iter().find(|n| matches!(n.kind, tequila_scene::tree::NodeKind::Part { .. })).map(|n| (n.id, n.name.clone())).unwrap();
        app.project.selection.select_many(vec![part.0], tequila_scene::selection::SelectionMode::Replace);
        assert_eq!(app.page_hint(), format!("What {} is made of", part.1));
        app.project_tab = ProjectTab::Camera;
        assert_eq!(app.page_hint(), ProjectTab::Camera.hint());
    }
}

/// Files dropped on the window: on the chat they are attached, anywhere
/// else they open as they always have.
#[cfg(test)]
mod drop_tests {
    use super::*;

    const CHAT: egui::Rect = egui::Rect { min: egui::pos2(900.0, 0.0), max: egui::pos2(1300.0, 800.0) };

    /// A frame of the window with `files` held over it or let go of at `at`.
    fn frame(app: &mut TequilaApp, files: &[&std::path::Path], at: egui::Pos2, hold: bool) -> egui::FullOutput {
        app.scripted_drop = Some(ScriptedDrop { paths: files.iter().map(|f| f.to_path_buf()).collect(), at, hold, dropped: false });
        let mut input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1300.0, 800.0))), ..Default::default() };
        app.scripted_drop.as_mut().unwrap().frame(&mut input);
        let ctx = egui::Context::default();
        theme::install_fonts(&ctx);
        ctx.run(input, |ctx| app.dropped_files(ctx))
    }

    fn drawn(output: &egui::FullOutput) -> String {
        fn read(shape: &egui::Shape, out: &mut String) {
            match shape {
                egui::Shape::Text(text) => out.push_str(&format!("{}\n", text.galley.text())),
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| read(shape, out)),
                _ => {}
            }
        }
        let mut out = String::new();
        output.shapes.iter().for_each(|shape| read(&shape.shape, &mut out));
        out
    }

    fn app(open: bool) -> TequilaApp {
        let mut app = TequilaApp::for_tests();
        app.assistant.open = open;
        app.assistant.panel.rect = open.then_some(CHAT);
        app
    }

    #[test]
    fn a_drop_on_the_chat_attaches_and_one_on_the_view_opens() {
        let folder = std::env::temp_dir().join(format!("tequila-drop-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("Job")).unwrap();
        let (model, notes) = (folder.join("cube.obj"), folder.join("Job/notes.txt"));
        std::fs::write(&model, "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n").unwrap();
        std::fs::write(&notes, "satin").unwrap();
        let (on_chat, on_view) = (egui::pos2(1100.0, 400.0), egui::pos2(400.0, 400.0));

        // Held: each place says what letting go there does.
        let mut window = app(true);
        let held = drawn(&frame(&mut window, &[&model, &notes], on_chat, true));
        assert!(held.contains("Drop to attach these 2") && !held.contains("import"), "{held}");
        let held = drawn(&frame(&mut window, &[&model], on_view, true));
        assert!(held.contains("Drop to import the model") && held.contains("or here, to attach"), "{held}");
        assert!(window.assistant.panel.attached.is_empty() && window.imports.is_empty(), "held is not dropped");

        // On the chat: files and folders of any kind, a model too, and
        // nothing is brought into the scene.
        let parts = window.project.document().tree.iter().count();
        frame(&mut window, &[&model, &notes, &folder.join("Job")], on_chat, false);
        assert_eq!(window.assistant.panel.attached.items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["cube.obj", "notes.txt"]);
        assert_eq!(window.assistant.panel.attached.looking().collect::<Vec<_>>(), ["Job"]);
        assert!(matches!(window.assistant.panel.attached.items[0].state, attachments::State::Offer(texture_pack::Dropped::Model)));
        assert!(window.imports.is_empty() && !window.import_dialogs.is_open() && window.project.document().tree.iter().count() == parts);

        // On the view: opened, and nothing attached - as with the chat
        // closed, wherever it is dropped.
        for (open, at) in [(true, on_view), (false, on_chat)] {
            let mut window = app(open);
            frame(&mut window, &[&model], at, false);
            assert!(window.assistant.panel.attached.is_empty());
            assert!(!window.imports.is_empty() || window.import_dialogs.is_open(), "the model is on its way in");
        }
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// The chat in a window of its own is no part of the main one.
    #[test]
    fn the_main_window_gives_nothing_to_a_chat_that_is_elsewhere() {
        let mut window = app(true);
        window.assistant.panel.rect = None;
        assert!(!window.assistant.takes_drop(Some(egui::pos2(1100.0, 400.0))));
        window.assistant.panel.rect = Some(CHAT);
        assert!(window.assistant.takes_drop(Some(egui::pos2(1100.0, 400.0))) && !window.assistant.takes_drop(None));
    }
}
