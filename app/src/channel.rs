//! Answering the scripting channel, on the frame loop.
//!
//! [`tequila_scripting`] owns the transport and the wire format; this is the
//! half that knows what a document is. It runs on the UI thread, between
//! frames, so a scripted change lands exactly where a clicked one does: one
//! command, through the bus, journalled and undoable.
//!
//! # The read side is the point
//!
//! Commands only write. Everything in the catalog changes the document, and
//! none of it can answer "what is in this scene" — so a script driving the app
//! through commands alone is working blind, choosing parts by guessing at
//! identifiers it has never seen.
//!
//! That is not hypothetical. A split model arrives as `part 1 … part 355` with
//! no names worth anything, and the only way to say *which* part is the one
//! you mean is to have its size and its position to say it with. So the node
//! query carries world bounds, and that is the field the rest of this exists
//! to deliver.

use crate::TequilaApp;
use tequila_core::math::Vec3;
use tequila_format::json::Value;
use tequila_format::json_write::Object;
use tequila_scene::tree::NodeId;
use tequila_scripting::protocol::{Operation, Query, Reply, Request};

use tequila_scripting::document::{materials, nodes, PROTOCOL};

use tequila_scripting::document::{APP_LIMITS as LIMITS, APP_OPERATIONS as OPERATIONS, APP_QUERIES as QUERIES};

/// Serve one request, and write it down.
///
/// Every request is logged, including the ones that fail and the ones that
/// only read. A channel that can change someone's scene from outside the
/// application is one whose activity has to be visible, or the person in
/// front of it is the last to know.
pub fn handle(app: &mut TequilaApp, request: &Request) -> Reply {
    let summary = request.operation.summary();
    note_view(app);
    let reply = perform(app, &request.operation);
    // Wherever this request put the view is not the person's doing.
    app.view_left = Some(view(app));
    let steps: Vec<String> = match &request.operation {
        Operation::Batch { operations, .. } => operations.iter().map(Operation::summary).collect(),
        _ => Vec::new(),
    };
    log_reply(app, &request.peer, summary, &steps, &reply);
    reply
}

/// Serve one of the application's own operations, which the protocol does
/// not know (`tequila_scripting::server`): a part's UV layout written as a
/// picture. Written down like any other request, `peer` being who sent it.
pub fn handle_own(app: &mut TequilaApp, request: &tequila_format::json::Value, peer: &str) -> Reply {
    let op = request.get("op").and_then(|v| v.as_str()).unwrap_or_default();
    let (summary, reply) = match op {
        tequila_scripting::uv_layout::OPERATION => {
            let path = request.get("path").and_then(|v| v.as_str()).unwrap_or_default();
            let reply = match tequila_scripting::uv_layout::answer(app.project.document(), request) {
                Ok(written) => Reply::Value(written),
                Err(error) => Reply::Failed(error),
            };
            (format!("uv layout {path}"), reply)
        }
        other => (other.to_string(), Reply::Failed(format!("`{other}` is not an operation this understands"))),
    };
    log_reply(app, peer, summary, &[], &reply);
    reply
}

/// The view as far as "has it moved" goes: where the camera stands and
/// which way it looks, its lens, and the point it turns about. Not its
/// focus or exposure, which change no framing.
pub(crate) type View = (tequila_core::math::Mat4, tequila_render_core::camera::Projection, Vec3);

fn view(app: &TequilaApp) -> View {
    (app.camera.camera.camera_to_world, app.camera.camera.projection, app.camera.target)
}

/// Count the view as moved by hand if it is not where the last scripted
/// request left it.
///
/// Every scripted request passes through [`handle`], and whatever one does
/// to the camera it has done by the time it answers. So a view found
/// somewhere else when the next one arrives was put there by the person:
/// an orbit, a pan, a zoom, a Frame button, a studio they clicked, their
/// own undo. An assistant cannot see a hand on the mouse, and without
/// being told took the changed view for a fault and framed the model
/// again, over the close look the person had just taken. `query ui` gives
/// the count as `view_moves_by_hand`; whoever looks compares it with the
/// count at their last look.
pub(crate) fn note_view(app: &mut TequilaApp) {
    let now = view(app);
    if app.view_left.is_some_and(|left| left != now) {
        app.view_moves_by_hand += 1;
    }
    app.view_left = Some(now);
}

/// How many times the view has been found moved by hand, as of now.
pub(crate) fn view_moves_by_hand(app: &mut TequilaApp) -> u64 {
    note_view(app);
    app.view_moves_by_hand
}

/// Write down a request's outcome: in the console, for a request from
/// outside, and in the activity log. `steps` spells out a batch.
pub(crate) fn log_reply(app: &mut TequilaApp, peer: &str, summary: String, steps: &[String], reply: &Reply) {
    let origin = if peer.is_empty() {
        "console".to_string()
    } else {
        peer.to_string()
    };
    let (outcome, detail) = match reply {
        Reply::Failed(message) => (crate::scripting_tab::Outcome::Failed, message.clone()),
        _ => (crate::scripting_tab::Outcome::Ok, String::new()),
    };
    // Something outside the application is acting on the scene: say so in
    // the console, where a person watching will already be looking. The
    // console's own requests are not echoed, having been typed there. A batch
    // is spelled out step by step, or "batch of 30" is all anyone would see
    // of thirty changes to their scene.
    if !peer.is_empty() {
        let failure = (outcome == crate::scripting_tab::Outcome::Failed).then_some(detail.as_str());
        app.console
            .remote(&crate::scripting_tab::clock(), &origin, &summary, steps, failure);
    }
    app.activity.record(&origin, summary, outcome, detail);
}

/// A scripted import whose model is being read on another thread
/// ([`begin_import`]), answered when it has arrived ([`poll_imports`]).
pub struct PendingImport {
    path: std::path::PathBuf,
    /// The up axis the script asked for, over the setting.
    up: Option<tequila_import::UpAxis>,
    /// What the script asked done with a file's own lighting, over the
    /// setting.
    lighting: Option<crate::import_settings::BlenderLights>,
    parent: Option<NodeId>,
    peer: String,
    summary: String,
    responder: tequila_scripting::server::Responder,
    receiver: std::sync::mpsc::Receiver<Result<tequila_import::ReadModel, String>>,
    document_epoch: u64,
    started: std::time::Instant,
}

/// Serve a scripted import from outside: its model read, and a CAD file's
/// surfaces divided, on a thread of its own, as the File menu's import is,
/// and put into the scene and answered on a later frame. Read on the
/// window's thread, as it was, the window stood still while it read: 22 s
/// for a 79 MB STEP file of 446 parts, every frame of it one, while an AI
/// app or a script imported. The client waits for the answer as before;
/// other clients are answered meanwhile. Inside a batch an import is still
/// read where it stands, so the batch stays one step.
pub fn begin_import(app: &mut TequilaApp, request: &Request, path: &str, parent: Option<u64>, responder: tequila_scripting::server::Responder, ctx: &egui::Context) {
    let path = std::path::PathBuf::from(path);
    let (up, lighting) = match &request.operation {
        Operation::Import { up, lighting, .. } => (up.as_deref(), lighting.as_deref()),
        _ => (None, None),
    };
    let (up, lighting) = match (up_axis(up), lighting_choice(lighting)) {
        (Ok(up), Ok(lighting)) => (up, lighting),
        (Err(reply), _) | (_, Err(reply)) => {
            log_reply(app, &request.peer, request.operation.summary(), &[], &reply);
            responder.answer(&reply);
            return;
        }
    };
    if !path.is_file() {
        let reply = Reply::Failed(format!("{} is not a file", path.display()));
        log_reply(app, &request.peer, request.operation.summary(), &[], &reply);
        responder.answer(&reply);
        return;
    }
    let (sender, receiver) = std::sync::mpsc::channel();
    let reading = path.clone();
    let waking = ctx.clone();
    std::thread::spawn(move || {
        let _ = sender.send(tequila_import::read_file(&reading).map_err(|e| e.to_string()));
        waking.request_repaint();
    });
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    app.project.status = format!("Importing {name}\u{2026}");
    app.script_imports.push(PendingImport {
        path,
        up,
        lighting,
        parent: parent.map(NodeId),
        peer: request.peer.clone(),
        summary: request.operation.summary(),
        responder,
        receiver,
        document_epoch: app.project.document_epoch(),
        started: std::time::Instant::now(),
    });
}

/// Put the scripted imports whose models have arrived into the scene, and
/// answer them. Once a frame; true when one was put in.
pub fn poll_imports(app: &mut TequilaApp) -> bool {
    let mut arrived = false;
    let mut index = 0;
    while index < app.script_imports.len() {
        let result = match app.script_imports[index].receiver.try_recv() {
            Ok(result) => result,
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                let pending = &app.script_imports[index];
                let name = pending.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                app.project.status = format!("Importing {name}\u{2026} {} s", pending.started.elapsed().as_secs());
                index += 1;
                continue;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Err("the import stopped before it finished".to_string()),
        };
        let pending = app.script_imports.remove(index);
        let reply = if pending.document_epoch != app.project.document_epoch() {
            // Another project opened, or a new one started, while it read.
            Reply::Failed("the project changed while the model was read, so nothing was imported".into())
        } else {
            match result {
                Ok(model) => {
                    arrived = true;
                    finish_import(app, &pending.path, pending.parent, model, pending.up, pending.lighting)
                }
                Err(error) => Reply::Failed(error),
            }
        };
        if let Reply::Failed(error) = &reply {
            app.project.status = error.clone();
        } else {
            let name = pending.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            app.project.status = format!("Imported {name}");
        }
        log_reply(app, &pending.peer, pending.summary, &[], &reply);
        pending.responder.answer(&reply);
    }
    arrived
}

/// Keep the viewport's camera in step with the document's after something
/// that may have moved the document's — an undo, a camera command, a batch
/// taken back.
fn follow_camera(app: &mut TequilaApp, before: &tequila_scene::lighting::SavedCamera) {
    if app.project.camera() != before {
        app.camera.adopt(app.project.camera());
    }
}

/// Do one operation. Separate from [`handle`] so a batch can do many under
/// one log entry.
fn perform(app: &mut TequilaApp, operation: &Operation) -> Reply {
    match operation {
        Operation::Ping => {
            let mut out = Object::new();
            out.set("application", "tequila")
                .set("protocol", PROTOCOL)
                .set("pid", std::process::id() as f64);
            Reply::Value(out.build())
        }
        Operation::Apply(command) => {
            let previous_camera = app.project.camera().clone();
            app.project.end_interaction();
            let result = app.project.apply(with_fresh_mesh((**command).clone(), app.project.document()));
            app.project.end_interaction();
            if result.is_ok() {
                follow_camera(app, &previous_camera);
            }
            match result { Ok(()) => Reply::Done, Err(error) => Reply::Failed(error.to_string()) }
        },
        Operation::Undo | Operation::Redo => {
            if app.project.in_group() {
                // An undo inside a batch would take back part of the batch
                // itself, and leave the rest of it applying to a scene the
                // script no longer knows.
                return Reply::Failed("undo and redo cannot be part of a batch".into());
            }
            let undoing = matches!(operation, Operation::Undo);
            let step = if undoing { app.project.undo_step() } else { app.project.redo_step() };
            let previous_camera = app.project.camera().clone();
            if undoing { app.project.undo() } else { app.project.redo() }
            follow_camera(app, &previous_camera);
            // What was taken back, so a script can tell "undid my batch" from
            // "there was nothing to undo" without querying again.
            let mut out = Object::new();
            let key = if undoing { "undone" } else { "redone" };
            match step {
                Some((name, commands)) => {
                    out.set(key, name).set("commands", commands as f64);
                }
                None => {
                    out.set(key, Value::Null).set("commands", 0.0);
                }
            }
            Reply::Value(out.build())
        }
        Operation::Select(ids) => {
            let nodes: Vec<NodeId> = ids.iter().map(|id| NodeId(*id)).collect();
            let missing: Vec<u64> = nodes
                .iter()
                .filter(|id| app.project.document().tree.get(**id).is_none())
                .map(|id| id.0)
                .collect();
            if !missing.is_empty() {
                // Refused rather than silently narrowed: a script that asked
                // for a part which is not there has a bug, and selecting the
                // subset that happens to exist hides it until something later
                // goes wrong for no visible reason.
                return Reply::Failed(format!("no such part: {missing:?}"));
            }
            app.project
                .selection
                .select_many(nodes, tequila_scene::selection::SelectionMode::Replace);
            Reply::Done
        }
        Operation::Query(query) => Reply::Value(answer(app, *query)),
        Operation::Import { path, parent, up, lighting } => match (up_axis(up.as_deref()), lighting_choice(lighting.as_deref())) {
            (Ok(up), Ok(lighting)) => import(app, path, *parent, up, lighting),
            (Err(reply), _) | (_, Err(reply)) => reply,
        },
        Operation::TextureSet { path, nodes } => texture_set(app, path, nodes),
        Operation::Library(request) => library(app, request),
        Operation::StudioPreset(request) => studio_preset(app, request),
        Operation::StudioKit { piece } => match tequila_scene::studio_kit::Piece::from_key(piece) {
            Some(piece) => match crate::lighting_tab::add_to_studio(&mut app.project, piece) {
                Ok(node) => {
                    let mut out = Object::new();
                    out.set("node", node.0 as f64);
                    Reply::Value(out.build())
                }
                Err(error) => Reply::Failed(error),
            },
            None => Reply::Failed(format!("`{piece}` is not a piece of the studio kit")),
        },
        Operation::Assistant(request) => assistant(app, request),
        Operation::Substance(request) => substance(app, request),
        Operation::Preferences(request) => match crate::preferences::script(app, request) {
            Ok(settings) => Reply::Value(settings),
            Err(error) => Reply::Failed(error),
        },
        Operation::Material(request) => material(app, request),
        Operation::Graph(request) => shared(app, tequila_scripting::graph::request(request, app.project.document())),
        Operation::Uv(request) => shared(app, tequila_scripting::uv::request(request, app.project.document())),
        Operation::Improve(request) => shared(app, tequila_scripting::model::improve(request, app.project.document())),
        Operation::ModelUnits(request) => shared(app, tequila_scripting::model::units(request, app.project.document())),
        Operation::Plugin(request) => plugin(app, request),
        Operation::Project { action, save: saving, discard } => project(app, action, *saving, *discard),
        Operation::Reimport { node, path, tessellation } => reimport(app, *node, path.as_deref(), tessellation.as_deref()),
        Operation::Save { path } => save(app, path.as_deref()),
        Operation::Frame { all } => {
            // The same routine the Frame buttons call, so a scripted view and
            // a clicked one land in the same place — and recorded now, rather
            // than on the next frame, so it belongs to the batch it is in.
            app.frame(*all);
            record_camera(app);
            Reply::Value(camera_state(app))
        }
        Operation::AddShape { shape, width, depth, height, radius } => add_shape(app, shape, [*width, *depth, *height, *radius]),
        Operation::Help { command } => match tequila_scripting::document::help(command.as_deref()) {
            Ok(page) => Reply::Value(page),
            Err(error) => Reply::Failed(error),
        },
        Operation::Guide { topic } => match tequila_scripting::guide::page(topic.as_deref()) {
            Ok(page) => Reply::Value(page),
            Err(error) => Reply::Failed(error),
        },
        Operation::Read { what, node, index } => match tequila_scripting::document::read(app.project.document(), what.as_deref(), *node, *index) {
            Ok(part) => Reply::Value(part),
            Err(error) => Reply::Failed(error),
        },
        Operation::Screenshot { path, viewport, window, settle } => {
            // A window's capture is written as the window draws, mid-frame:
            // finished since, it is not still pending.
            app.settle_window_capture();
            if app.pending_screenshot.is_some() {
                return Reply::Failed("A screenshot is already pending; wait for it before requesting another".into());
            }
            // One of the windows of its own: the Render window, the graph.
            let window = match window.as_deref().map(|name| (name, crate::windows::Kind::from_key(name))) {
                None => None,
                Some((name, None)) => {
                    let known: Vec<&str> = crate::windows::Kind::ALL.iter().map(|k| k.key()).collect();
                    return Reply::Failed(format!("There is no window called {name:?}; the windows are {}", known.join(", ")));
                }
                Some((_, Some(kind))) if !app.window_open(kind) => {
                    return Reply::Failed(format!("The {} window is not open; open it first", kind.key()));
                }
                // Drawn inside the main window, it is in the main window's
                // screenshot.
                Some((_, Some(kind))) => app.native_windows.then_some(kind),
            };
            // Deferred: egui hands the framebuffer back as an event on a later
            // frame, so the file cannot exist yet. The reply says where it
            // will be and the client waits for it, which is honest about the
            // timing rather than pretending to be synchronous.
            let target = std::path::PathBuf::from(path);
            let where_it_lands = absolute(&target);
            if let Some(kind) = window {
                crate::windows::request_capture(kind, target.clone());
            }
            app.pending_screenshot = Some(target);
            app.screenshot_viewport = *viewport && window.is_none();
            app.screenshot_window = window;
            app.screenshot_settle = settle.filter(|_| window.is_none()).map(|seconds| (std::time::Instant::now(), seconds));
            let mut out = Object::new();
            out.set("path", where_it_lands)
                .set("pending", true)
                .set("viewport", *viewport && window.is_none());
            if let Some(kind) = window {
                out.set("window", kind.key());
            }
            Reply::Value(out.build())
        }
        Operation::Render { path, width, height, wireframe: true, .. } => match wireframe_to_file(app, path, *width, *height) {
            Ok(value) => Reply::Value(value),
            Err(error) => Reply::Failed(error),
        },
        Operation::Render {
            path,
            width,
            height,
            samples,
            ..
        } => match render_to_file(app, path, *width, *height, *samples) {
            Ok(value) => Reply::Value(value),
            Err(error) => Reply::Failed(error),
        },
        Operation::Batch { operations, atomic } => batch(app, operations, *atomic),
        Operation::Quit { save: saving, discard } => quit(app, *saving, *discard),
        Operation::Ui(change) => ui(app, change),
        Operation::Queue(job) => queue(app, job),
        Operation::LiveLink(message) => livelink(app, message),
        Operation::Export { format, path, live, photos, columns, rows, tilt, transparent } => {
            let mut path = std::path::PathBuf::from(path);
            let result = match format.as_str() {
                "glb" | "gltf" => app.export_glb(&path).map(|(bytes, warnings)| (bytes, warnings, Vec::new())),
                "usd" | "usda" => {
                    let text = tequila_format::usd::export(app.project.document());
                    std::fs::write(&path, &text).map(|_| (text.len(), Vec::new(), Vec::new())).map_err(|e| format!("Could not write {}: {e}", path.display()))
                }
                "usdz" => app.export_usdz(&path).map(|(bytes, warnings)| (bytes, warnings, Vec::new())),
                "web" => app.export_web(&path, *live, *photos).map(|(report, jobs)| (report.bytes, report.warnings, jobs)),
                "spin" => {
                    let defaults = tequila_format::spin::SpinOptions::default();
                    let options = tequila_format::spin::SpinOptions {
                        columns: columns.unwrap_or(defaults.columns).clamp(1, 360),
                        rows: rows.unwrap_or(defaults.rows).clamp(1, 19),
                        tilt: tilt.unwrap_or(defaults.tilt),
                        extension: if *transparent { "png".into() } else { "jpg".into() },
                        ..defaults
                    };
                    app.export_spin(&path, &options, *transparent).map(|(folder, jobs)| {
                        path = folder;
                        (0, Vec::new(), jobs)
                    })
                }
                other => Err(format!("`{other}` is not an export: glb, usd, usdz, web or spin")),
            };
            match result {
                Ok((bytes, warnings, jobs)) => {
                    let mut out = Object::new();
                    out.set("path", path.display().to_string())
                        .set("bytes", bytes as f64)
                        .set("warnings", warnings.into_iter().map(Value::from).collect::<Vec<_>>())
                        .set("jobs", jobs.iter().map(|&id| Value::from(id as f64)).collect::<Vec<_>>());
                    Reply::Value(out.build())
                }
                Err(message) => Reply::Failed(message),
            }
        }
        Operation::Stop { job, all } => stop(app, *job, *all),
        Operation::Look(look) => self::look(app, look),
    }
}

/// What one of the requests the application and a headless session answer
/// alike came to (`tequila_scripting::graph`, `uv`, `model`): its commands
/// carried out as one step to undo, or its answer as it is.
fn shared(app: &mut TequilaApp, outcome: Result<tequila_scripting::document::LibraryOutcome, String>) -> Reply {
    match outcome {
        Ok(outcome) => carry_out(app, outcome),
        Err(error) => Reply::Failed(error),
    }
}

/// `stop`: the render that is running - it still writes what it has - or
/// with `job` that one job, stopped if it is the one rendering and taken
/// out of the queue if it is still waiting; with `all`, the one rendering
/// and every job waiting behind it. Finished jobs are left in the list,
/// and so with `all` are jobs put on hold.
fn stop(app: &mut TequilaApp, job: Option<u64>, all: bool) -> Reply {
    use tequila_scene::render::JobState;
    let waiting = |state: JobState| matches!(state, JobState::Queued | JobState::Held);
    let mut out = Object::new();
    if all {
        // Not a job the person has put on hold: that one was parked to
        // be kept, and is theirs to let go.
        let ids: Vec<u64> = app.project.queue().jobs().iter().filter(|job| job.state == JobState::Queued).map(|job| job.id).collect();
        let running = app.batch.is_running();
        if ids.is_empty() && !running {
            return Reply::Failed("nothing is rendering in the background, and nothing is waiting to".into());
        }
        for id in &ids {
            app.project.queue_mut().remove(*id);
        }
        if !ids.is_empty() {
            app.project.save_queue();
        }
        if running {
            app.batch.cancel();
        }
        out.set("stopping", running).set("removed", ids.iter().map(|&id| Value::from(id as f64)).collect::<Vec<_>>());
        out.set("note", "the render that was running writes what it has; the jobs waiting behind it were taken out of the queue and write nothing");
        return Reply::Value(out.build());
    }
    if let Some(id) = job {
        let Some(state) = app.project.queue().get(id).map(|job| job.state) else {
            return Reply::Failed(format!("there is no job {id}; query jobs lists them"));
        };
        return match state {
            JobState::Rendering => {
                app.batch.cancel();
                out.set("stopping", true).set("job", id as f64).set("note", "the render writes what it has; query jobs to see when its file is ready");
                Reply::Value(out.build())
            }
            state if waiting(state) => {
                app.project.queue_mut().remove(id);
                app.project.save_queue();
                out.set("removed", vec![Value::from(id as f64)]).set("note", "it was waiting, and was taken out of the queue: it writes nothing");
                Reply::Value(out.build())
            }
            _ => Reply::Failed(format!("job {id} has already finished")),
        };
    }
    if !app.batch.is_running() {
        return Reply::Failed("nothing is rendering in the background".into());
    }
    app.batch.cancel();
    let waiting = app.project.queue().jobs().iter().filter(|job| waiting(job.state)).count();
    out.set("stopping", true).set("waiting", waiting);
    out.set(
        "note",
        match waiting {
            0 => "the render writes what it has; query jobs to see when its file is ready",
            _ => "the render writes what it has, and the jobs waiting behind it start: stop with all to end those too",
        },
    );
    Reply::Value(out.build())
}

const DROP: &str = "`drop` is {\"paths\": [files or folders], \"at\": [x, y] in the window, \"hold\": true to keep them held over it}; {} lets go of them elsewhere";

/// The built-in Assistant, from a script: `open` its panel, `stop` it, `ask`
/// it something as though typed and sent. Answers with what it is doing
/// and the conversation as the panel shows it, so a script can follow a
/// request through.
fn assistant(app: &mut TequilaApp, request: &Value) -> Reply {
    if let Some(open) = request.get("open").and_then(Value::as_bool) {
        app.assistant.open = open;
    }
    if let Some(detached) = request.get("window").and_then(Value::as_bool) {
        app.assistant.detached = detached;
    }
    if request.get("stop").and_then(Value::as_bool) == Some(true) && app.assistant.is_working() {
        app.assistant.stop();
    }
    if request.get("new_chat").and_then(Value::as_bool) == Some(true) {
        app.assistant.new_chat();
    }
    if let Some(id) = request.get("chat").and_then(Value::as_str) {
        app.assistant.open_chat(id);
    }
    // Who answers: `claude`, or a connected provider by its name or id.
    if let Some(name) = request.get("use").and_then(Value::as_str) {
        if let Err(error) = app.assistant.use_named(name) {
            return Reply::Failed(error);
        }
    }
    // What is in the message box, the viewport's picture attached to it,
    // and the list of past chats: for a script to set up a picture of the
    // panel, or to hand the person a message to finish.
    if let Some(draft) = request.get("draft").and_then(Value::as_str) {
        app.assistant.input = draft.to_string();
    }
    if request.get("viewport").and_then(Value::as_bool) == Some(true) {
        let mut assistant = std::mem::take(&mut app.assistant);
        assistant.send_viewport(app);
        app.assistant = assistant;
    }
    if let Some(history) = request.get("history").and_then(Value::as_bool) {
        app.assistant.panel.show_history(history);
    }
    // Files and folders for the message: taken off, attached as though
    // picked, or dragged onto the window as though by hand - `hold` leaves
    // them held over it, for a picture of the sign that shows.
    if request.get("clear").and_then(Value::as_bool) == Some(true) {
        app.assistant.panel.attached = Default::default();
    }
    let paths = |list: &Value| -> Vec<std::path::PathBuf> { list.as_array().iter().filter_map(Value::as_str).map(std::path::PathBuf::from).collect() };
    if let Some(list) = request.get("attach") {
        let paths = paths(list);
        if let Some(missing) = paths.iter().find(|path| !path.exists()) {
            return Reply::Failed(format!("there is no file at {}", missing.display()));
        }
        app.assistant.attach(paths);
    }
    if let Some(drop) = request.get("drop") {
        let at = drop.get("at").map(Value::as_array).unwrap_or(&[]);
        app.scripted_drop = match (drop.get("paths").map(paths), at) {
            (Some(paths), [x, y]) if !paths.is_empty() => {
                let (Some(x), Some(y)) = (x.as_f64(), y.as_f64()) else { return Reply::Failed(DROP.into()) };
                let hold = drop.get("hold").and_then(Value::as_bool).unwrap_or(false);
                Some(crate::ScriptedDrop { paths, at: egui::pos2(x as f32, y as f32), hold, dropped: false })
            }
            (None, []) => None,
            _ => return Reply::Failed(DROP.into()),
        };
    }
    // The buttons of the card that says what an agent still needs: install
    // its program, or try it again after signing in.
    if request.get("install").and_then(Value::as_bool) == Some(true) {
        if let Some(crate::assistant::Backend::Agent(kind)) = app.assistant.backend() {
            app.assistant.install(kind);
        }
    }
    if request.get("retry").and_then(Value::as_bool) == Some(true) {
        let around = app.around();
        app.assistant.retry(&around);
    }
    // The person's answer to a question in the chat, for a test to give.
    if let Some(answer) = request.get("answer") {
        let (Some(question), Some(allow)) = (answer.get("id").and_then(Value::as_index), answer.get("allow").and_then(Value::as_bool)) else {
            return Reply::Failed("`answer` is {\"id\": the question's id, \"allow\": true or false}".into());
        };
        let mut assistant = std::mem::take(&mut app.assistant);
        assistant.answer(app, question as u64, allow);
        app.assistant = assistant;
    }
    let facts = app.assistant_facts();
    app.assistant.look(facts);
    // One of the ideas an empty chat offers, as its card clicked.
    if let Some(number) = request.get("suggestion") {
        let offered = app.assistant.offered();
        let Some(idea) = number.as_index().and_then(|n| offered.get((n as usize).wrapping_sub(1))).cloned() else {
            return Reply::Failed(if offered.is_empty() { "the ideas are those of an empty chat, with someone chosen to answer: start one with new_chat=true".into() } else { format!("`suggestion` is 1 to {}", offered.len()) });
        };
        app.assistant.open = true;
        let around = app.around();
        app.assistant.ask(idea.ask, &idea.context, Default::default(), &around);
    }
    if let Some(text) = request.get("ask").and_then(Value::as_str) {
        // While it works, this lines up as what the person types does.
        app.start_screen.open = false;
        app.assistant.open = true;
        app.assistant.input = text.to_string();
        let around = app.around();
        // With whatever is attached, once that has been read.
        app.assistant.send(&around);
    }
    // The messages waiting for their turn: the buttons of their rows.
    if let Some(queue) = request.get("queue") {
        let id = |what: &str| queue.get(what).and_then(Value::as_index).map(|id| id as u64);
        let done = match (id("remove"), id("edit"), id("send"), id("move"), queue.get("to").and_then(Value::as_index)) {
            (Some(id), None, None, None, None) => app.assistant.later.remove(id).is_some(),
            (None, Some(id), None, None, None) => app.assistant.take_back(id),
            (None, None, Some(id), None, None) => app.assistant.send_now(id),
            (None, None, None, Some(id), Some(to)) if to > 0 => app.assistant.later.move_to(id, to as usize - 1),
            _ => return Reply::Failed("`queue` is {\"remove\": id}, {\"edit\": id}, {\"send\": id} or {\"move\": id, \"to\": place from 1}; the ids are in the status's `queue`".into()),
        };
        if !done {
            return Reply::Failed("no message with that id is waiting: it has gone, or is on its way".into());
        }
    }
    // Drawing on the view: `true` and `false` are the button beside the
    // camera; marks are put on as though drawn; `add` is Add to message.
    if let Some(draw) = request.get("draw") {
        if let Some(on) = draw.as_bool() {
            if on {
                app.assistant.open = true;
                app.sketch.start();
            } else {
                app.sketch.put_away();
            }
        } else {
            let marks = draw.get("marks").map(Value::as_array).unwrap_or(&[]);
            let add = draw.get("add").and_then(Value::as_bool) == Some(true);
            if marks.is_empty() && !add {
                return Reply::Failed("`draw` is true, false, or {\"marks\": [{\"circle\": [x, y, x, y]}, {\"arrow\": [x, y, x, y]}, {\"line\": [[x, y], \u{2026}]}, {\"text\": \"\u{2026}\", \"at\": [x, y]}], \"add\": true}, with x and y from 0 to 1 across and down the picture".into());
            }
            app.assistant.open = true;
            if !app.sketch.on() {
                app.sketch.start();
            }
            for mark in marks {
                if let Err(error) = app.mark_from(mark) {
                    return Reply::Failed(error);
                }
            }
            if add && !app.add_sketch() {
                return Reply::Failed("there are no marks to add, or the view has moved since they were drawn".into());
            }
        }
    }
    let mut status = app.assistant.status();
    if let (true, Value::Object(fields)) = (app.sketch.on(), &mut status) {
        let mut drawing = Object::new();
        drawing.set("marks", app.sketch.marks().len() as f64).set("marked", app.marked().into_iter().map(Value::String).collect::<Vec<_>>());
        fields.insert("drawing".into(), drawing.build());
    }
    Reply::Value(status)
}

/// Several operations as one undo step. See [`Operation::Batch`].
fn batch(app: &mut TequilaApp, operations: &[Operation], atomic: bool) -> Reply {
    if operations.iter().any(|op| matches!(op, Operation::Quit { .. })) {
        return Reply::Failed("quit cannot be part of a batch; send it on its own".into());
    }
    if operations.iter().any(|op| matches!(op, Operation::Assistant(_))) {
        return Reply::Failed("the Assistant cannot be part of a batch; send it on its own".into());
    }
    let before_camera = app.project.camera().clone();
    let total = operations.len();
    app.project.begin_group();
    let mut results = Vec::with_capacity(total);
    for (index, operation) in operations.iter().enumerate() {
        match perform(app, operation) {
            Reply::Done => results.push(Value::Null),
            Reply::Value(value) => results.push(value),
            Reply::Failed(message) => {
                let outcome = if atomic {
                    let undone = app.project.abandon_group();
                    follow_camera(app, &before_camera);
                    format!(
                        "The batch was taken back ({undone} change{} undone), so nothing it did remains.",
                        if undone == 1 { "" } else { "s" }
                    )
                } else {
                    app.project.end_group();
                    format!("The {index} before it were kept, as one undo step.")
                };
                return Reply::Failed(format!(
                    "operation {} of {total} ({}) failed: {message}. {outcome}",
                    index + 1,
                    operation.summary()
                ));
            }
        }
    }
    app.project.end_group();
    let mut out = Object::new();
    out.set("results", Value::Array(results))
        .set("count", total as f64);
    Reply::Value(out.build())
}

/// Close the application. See [`Operation::Quit`].
fn quit(app: &mut TequilaApp, saving: bool, discard: bool) -> Reply {
    if app.batch.is_running() && !discard {
        return Reply::Failed(
            "a render is running; send stop and wait for it, or quit with discard:true to abandon it"
                .into(),
        );
    }
    let mut saved = None;
    if app.project.has_unsaved_changes() {
        if saving {
            match save(app, None) {
                Reply::Failed(message) => {
                    return Reply::Failed(format!("not closing, because the save failed: {message}"))
                }
                _ => saved = app.project.path.as_deref().map(absolute),
            }
        } else if !discard {
            return Reply::Failed(
                "there are unsaved changes; quit with save:true to save them first, or discard:true to throw them away"
                    .into(),
            );
        }
    }
    app.quit_requested = true;
    let mut out = Object::new();
    out.set("closing", true);
    if let Some(path) = saved {
        out.set("saved", path);
    }
    Reply::Value(out.build())
}

/// A new project, or one opened: the open one's unsaved work settled first,
/// as `quit` settles it. See [`Operation::Project`].
fn project(app: &mut TequilaApp, action: &tequila_scripting::protocol::ProjectAction, saving: bool, discard: bool) -> Reply {
    use tequila_scripting::protocol::ProjectAction;
    if let ProjectAction::Open(path) = action {
        if !std::path::Path::new(path).is_file() {
            return Reply::Failed(format!("{path} is not a file"));
        }
    }
    if app.project.has_unsaved_changes() {
        if saving {
            if let Reply::Failed(message) = save(app, None) {
                return Reply::Failed(format!("nothing was changed, because the save failed: {message}"));
            }
        } else if !discard {
            return Reply::Failed("there are unsaved changes; send save:true to save them first, or discard:true to throw them away".into());
        }
    }
    let mut out = Object::new();
    match action {
        ProjectAction::New => {
            app.start_new_project();
            out.set("project", "new");
        }
        ProjectAction::Open(path) => {
            let path = std::path::PathBuf::from(path);
            if let Err(error) = app.open_project(&path) {
                return Reply::Failed(error);
            }
            out.set("path", absolute(&path)).set("nodes", app.project.document().tree.len() as f64);
        }
    }
    Reply::Value(out.build())
}

/// Every Inspector tab, by the name a script uses for it.
fn tab_named(name: &str) -> Option<crate::ProjectTab> {
    // The Snapshots tab was called Studios, and older scripts say so.
    if name.trim().eq_ignore_ascii_case("studios") {
        return Some(crate::ProjectTab::Studios);
    }
    crate::ProjectTab::ALL
        .into_iter()
        .find(|tab| tab.label().eq_ignore_ascii_case(name.trim()))
}

fn ui(app: &mut TequilaApp, change: &tequila_scripting::protocol::UiChange) -> Reply {
    // Checked first, so a request with one bad field changes nothing at all
    // rather than everything up to the bad field.
    let preferences_page = match change.preferences_page.as_deref().map(|name| (name, crate::preferences::Page::from_key(name))) {
        Some((_, Some(page))) => Some(page),
        Some((name, None)) => {
            let pages: Vec<&str> = crate::preferences::Page::ALL.iter().map(|p| p.key()).collect();
            return Reply::Failed(format!("`{name}` is not a page of Preferences; the pages are {}", pages.join(", ")));
        }
        None => None,
    };
    if change.pick_focus == Some(true) && !tequila_scene::focus::can_focus(&app.camera.camera.projection) {
        return Reply::Failed(tequila_scene::focus::CannotFocus::NoBlur.message().into());
    }
    // `configurator` is the Snapshots tab, scrolled to it.
    let reveal = change.tab.as_deref().is_some_and(|t| t.trim().eq_ignore_ascii_case("configurator"));
    let tab = match &change.tab {
        Some(_) if reveal => Some(crate::ProjectTab::Studios),
        Some(name) => match tab_named(name) {
            Some(tab) => Some(tab),
            None => {
                let names: Vec<String> = crate::ProjectTab::ALL
                    .iter()
                    .map(|t| t.label().to_ascii_lowercase())
                    .collect();
                return Reply::Failed(format!("`{name}` is not an Inspector tab; try {}", names.join(", ")));
            }
        },
        None => None,
    };
    let section = match change.library_section.as_deref().map(|s| s.trim().to_ascii_lowercase()) {
        None => None,
        Some(name) if name == "materials" => Some(crate::library_tab::Section::Materials),
        Some(name) if matches!(name.as_str(), "studios" | "presets") => Some(crate::library_tab::Section::Studios),
        Some(name) => return Reply::Failed(format!("the Library's sections are `materials` and `studios`, not `{name}`")),
    };
    let view = match change.viewport.as_deref().map(str::to_ascii_lowercase) {
        None => None,
        Some(name) => match crate::view_mode::ViewMode::from_key(&name) {
            Some(mode) => Some(mode),
            None => return Reply::Failed(format!("the viewport is `wireframe`, `solid`, `material` or `rendered`, not `{name}`")),
        },
    };

    // The sections' orders worked out on a copy, every name checked before
    // any is taken, as the guides are.
    let sections = match &change.sections {
        None => None,
        Some(tequila_scripting::protocol::SectionsChange::Reset) => {
            let mut store = app.sections.clone();
            store.reset(None);
            Some(store)
        }
        Some(tequila_scripting::protocol::SectionsChange::Pages(pages)) => {
            let mut store = app.sections.clone();
            for (page, order) in pages {
                let page = section_page(page);
                let result = match order {
                    Some(order) => store.set(page, order),
                    None if crate::sections::defaults(page).is_some() => {
                        store.reset(Some(page));
                        Ok(())
                    }
                    None => Err(format!("there is no page `{page}` with sections; the pages are {}", crate::sections::page_names())),
                };
                if let Err(message) = result {
                    return Reply::Failed(message);
                }
            }
            Some(store)
        }
    };
    if let Some(Some((page, section, _))) = &change.section_drag {
        let page = section_page(page);
        match crate::sections::defaults(page) {
            None => return Reply::Failed(format!("there is no page `{page}` with sections; the pages are {}", crate::sections::page_names())),
            Some(keys) if !keys.contains(&section.as_str()) => {
                return Reply::Failed(format!("the {page} page has no section `{section}`; its sections are {}", keys.join(", ")))
            }
            Some(_) => {}
        }
    }

    if let Some(Some([from, slot])) = change.studio_drag {
        let count = app.project.document().studios.len();
        if from >= count || slot > count {
            return Reply::Failed(format!("`studio_drag` is [studio, slot]: a Snapshot from 0 to {}, and a slot from 0 to {count}", count.saturating_sub(1)));
        }
    }

    let graph = match change.graph {
        Some(Some(key)) => {
            let key = tequila_scene::tree::MaterialKey(key);
            if app.project.document().materials.get(key).is_none() {
                return Reply::Failed(format!("there is no material {}; query materials for their numbers", key.0));
            }
            Some(Some(key))
        }
        other => other.map(|_| None),
    };
    // The composition guides as asked for, every name checked before
    // anything changes.
    let guides = match change.guides.as_ref().map(|asked| guides_from_script(&app.guides, asked)) {
        Some(Err(error)) => return Reply::Failed(error),
        Some(Ok(guides)) => Some(guides),
        None => None,
    };

    // A material to bring into the graph: found before anything changes.
    let bring = match &change.graph_bring {
        None => None,
        Some(tequila_scripting::protocol::GraphBring::Material(key)) => {
            let key = tequila_scene::tree::MaterialKey(*key);
            if app.project.document().materials.get(key).is_none() {
                return Reply::Failed(format!("there is no material {}; query materials for their numbers", key.0));
            }
            Some(crate::graph_editor::Asked::Bring(crate::graph_editor::Brought::Scene(key)))
        }
        Some(tequila_scripting::protocol::GraphBring::Setup(name)) => match crate::graph_editor::Setup::from_key(name) {
            Some(setup) => Some(crate::graph_editor::Asked::Arrange(setup)),
            None => return Reply::Failed(format!("there is no setup {name}; the setups are blend, two_sided, top_bottom, override, composite, random_colour, vary_colour, random_placement, stochastic_tiling, distort, falloff, colour_correction, curves, worn_edges and dirt")),
        },
        Some(tequila_scripting::protocol::GraphBring::Library(name)) => match app.library.entries().iter().position(|e| e.name.eq_ignore_ascii_case(name)) {
            Some(index) => Some(crate::graph_editor::Asked::Bring(crate::graph_editor::Brought::Library(index))),
            None => return Reply::Failed(format!("the library has no material named {name}")),
        },
    };
    if bring.is_some() && !(app.graph_editor.open || matches!(graph, Some(Some(_)))) {
        return Reply::Failed("`graph_bring` brings a material into the Material Graph editor, which is not open: open it with `graph`".into());
    }

    match graph {
        Some(Some(key)) => app.graph_editor.open_for(key),
        Some(None) => app.graph_editor.open = false,
        None => {}
    }
    if let Some(asked) = bring {
        app.graph_editor.ask(asked);
    }
    if let Some(open) = change.render_window {
        app.render_window.open = open;
    }
    if let Some(open) = change.console {
        app.console.open = open;
    }
    if let Some(show) = change.inspector {
        app.show_project = show;
    }
    if let Some(tab) = tab {
        app.project_tab = tab;
        app.show_project = true;
    }
    if reveal {
        app.reveal_configurator();
    }
    if let Some(on) = change.pick_focus {
        crate::focus_pick::set(app, on);
    }
    match &change.place_texture {
        Some(Some((material, param))) => {
            let Some(param) = tequila_materials::material_type::Param::from_key(param) else {
                return Reply::Failed(format!("no parameter called {param}"));
            };
            let target = crate::mapping_gizmo::Target { material: tequila_scene::tree::MaterialKey(*material), param };
            if app.mapping_gizmo.armed() != Some(target) {
                app.label_gizmo.disarm();
                app.material_gizmo.disarm();
                app.mapping_gizmo.toggle(target);
            }
        }
        Some(None) => app.mapping_gizmo.disarm(),
        None => {}
    }
    match change.place_material {
        Some(Some(node)) => {
            let node = NodeId(node);
            if app.material_gizmo.armed() != Some(node) {
                if app.project.document().tree.get(node).is_none() {
                    return Reply::Failed(format!("no node {}", node.0));
                }
                app.toggle_material_gizmo(node);
                if app.material_gizmo.armed().is_none() {
                    return Reply::Failed("that part has no material to move".into());
                }
            }
        }
        Some(None) => app.material_gizmo.disarm(),
        None => {}
    }
    match change.studio_drag {
        Some(Some([from, slot])) => {
            app.studio_tab.stage_drag(Some((from, slot)));
            app.project_tab = crate::ProjectTab::Studios;
            app.show_project = true;
        }
        Some(None) => app.studio_tab.stage_drag(None),
        None => {}
    }
    if let Some(show) = change.library {
        app.show_library = show;
    }
    if let Some(section) = section {
        app.library.section = section;
        app.show_library = true;
    }
    // As the toolbar does it, telling the renderer. Setting the mode alone
    // left it rendering what was there before: Cycles, after a script left
    // Rendered, until something else asked again.
    if let Some(mode) = view {
        app.set_view_mode(mode);
    }
    if let Some(full) = change.full_viewport {
        app.full_viewport = full;
    }
    if let Some(shown) = change.statistics {
        app.show_hud = shown;
    }
    if let Some(edges) = change.edges {
        app.show_model_edges = edges;
    }
    if let Some(outline) = change.selection_outline {
        app.set_selection_outline(outline);
    }
    if let Some(gizmo) = change.gizmo {
        app.show_gizmo = gizmo;
    }
    // For the session, as the button would show them, without keeping the
    // person's choice for the next one.
    if let Some(outlines) = change.light_outlines {
        app.prefs.show_light_outlines = outlines;
    }
    if let Some(frame) = change.frame {
        app.show_render_frame = frame;
    }
    match change.present {
        Some(true) => app.start_presentation(),
        Some(false) => app.end_presentation(),
        None => {}
    }
    if let Some(about) = change.about {
        app.show_about = about;
    }
    if let Some(menu) = &change.menu {
        let wanted = menu.trim().to_ascii_lowercase();
        match app.menu_buttons.iter().find(|(name, _)| *name == wanted) {
            Some((_, rect)) => {
                app.start_screen.open = false;
                app.menu_click = Some((rect.center(), false));
            }
            None => {
                let names: Vec<&str> = app.menu_buttons.iter().map(|(name, _)| *name).collect();
                return Reply::Failed(format!("`{menu}` is not a menu a script can open; try {}", names.join(", ")));
            }
        }
    }
    if let Some(help) = change.help {
        app.show_help = help;
    }
    match change.self_test {
        Some(true) => {
            app.start_screen.open = false;
            app.self_test.open_and_start();
        }
        Some(false) => app.self_test.close(),
        None => {}
    }
    if let Some(open) = change.start_screen {
        app.start_screen.open = open;
    }
    if let Some(open) = change.connect {
        app.start_screen.open &= !open;
        app.assistant.set_providers_open(open);
    }
    match change.updates {
        Some(true) => {
            app.start_screen.open = false;
            app.updates.open_window();
        }
        Some(false) => app.updates.open = false,
        None => {}
    }
    if let Some(open) = change.uv_editor {
        app.start_screen.open &= !open;
        if open {
            app.uv_editor.open_on_selection();
        } else {
            app.uv_editor.open = false;
        }
    }
    if let Some(uv) = &change.uv {
        app.start_screen.open = false;
        if let Err(error) = app.uv_editor.script(uv, &app.project) {
            return Reply::Failed(error);
        }
    }
    if let Some(view) = &change.render_view {
        if let Err(error) = app.render_window.script(view, &app.batch, &app.project) {
            return Reply::Failed(error);
        }
    }
    if let Some(open) = change.appearance {
        app.open_look = Some(open);
    }
    if let Some(open) = change.preferences {
        app.start_screen.open &= !open;
        app.preferences.open = open;
    }
    if let Some(page) = preferences_page {
        app.start_screen.open = false;
        app.preferences.open = true;
        app.preferences.page = page;
        app.preferences.search.clear();
    }
    if let Some(search) = &change.preferences_search {
        app.start_screen.open = false;
        app.preferences.open = true;
        app.preferences.search = search.clone();
    }
    if let Some(search) = &change.graph_search {
        app.graph_editor.search_browser(search);
    }
    if let Some(input) = &change.spacemouse {
        app.spacemouse.inject(&input.reports, input.seconds);
    }
    if let Some(drag) = &change.drag {
        app.scripted_drag = Some(crate::view_timing::ScriptedDrag::new(drag));
    }
    if let Some(folder) = &change.screenshot_folder {
        app.screenshots.folder = (!folder.trim().is_empty()).then(|| std::path::PathBuf::from(folder.trim()));
        if let Err(error) = app.screenshots.save() {
            return Reply::Failed(format!("the screenshot folder could not be kept: {error}"));
        }
    }
    if change.save_screenshot == Some(true) {
        app.take_screenshot();
    }
    if let Some([width, height]) = change.window_size {
        app.pending_window_size = Some(egui::vec2(width, height));
    }
    if let Some(offset) = change.inspector_scroll {
        app.pending_inspector_scroll = Some(offset);
    }
    if let Some(store) = sections {
        app.sections = store;
        app.keep_sections();
    }
    if let Some(on) = change.map_in_view {
        app.sections.set_map_in_view(on);
        app.keep_sections();
    }
    match &change.section_drag {
        Some(Some((page, section, slot))) => {
            let page = section_page(page);
            app.sections.staged = Some((page.to_string(), section.clone(), *slot));
            // On the page it is on, so the picture shows it.
            app.show_project = true;
            app.project_tab = match page {
                "scene" => crate::ProjectTab::Scene,
                "material" | "light" | "cutaway" => crate::ProjectTab::Material,
                "environment" => crate::ProjectTab::Environment,
                "lighting" => crate::ProjectTab::Lighting,
                "camera" => crate::ProjectTab::Camera,
                "image" => crate::ProjectTab::Image,
                _ => crate::ProjectTab::Studios,
            };
        }
        Some(None) => app.sections.staged = None,
        None => {}
    }
    // Kept, as the menu keeps them.
    if let Some(guides) = guides {
        app.guides = guides;
        if let Err(error) = app.keep_guides() {
            return Reply::Failed(format!("the composition guides could not be kept: {error}"));
        }
    }
    if let Some(open) = change.guides.as_ref().and_then(|g| g.menu) {
        app.start_screen.open &= !open;
        app.open_guides_menu = Some(open);
    }
    if change.mode.is_some() || change.theme.is_some() {
        let mut look = app.pending_look.unwrap_or_else(crate::theme::appearance);
        if let Some(mode) = &change.mode {
            match crate::theme::Mode::ALL.into_iter().find(|m| m.key() == mode.to_ascii_lowercase()) {
                Some(m) => look.mode = m,
                None => return Reply::Failed(format!("the mode is `light`, `dark` or `auto`, not `{mode}`")),
            }
        }
        if let Some(theme) = &change.theme {
            match crate::theme::Flavor::ALL.into_iter().find(|f| f.key() == theme.to_ascii_lowercase()) {
                Some(f) => look.flavor = f,
                None => {
                    let names: Vec<&str> = crate::theme::Flavor::ALL.iter().map(|f| f.key()).collect();
                    return Reply::Failed(format!("`{theme}` is not a theme; try {}", names.join(", ")));
                }
            }
        }
        app.pending_look = Some(look);
    }
    Reply::Value(ui_state(app))
}

/// A page with sections as a script names it: the Snapshots page is
/// `studios` to the channel's tabs, so that name is taken too.
fn section_page(page: &str) -> &str {
    match page {
        "studios" => "snapshots",
        other => other,
    }
}

fn ui_state(app: &TequilaApp) -> Value {
    let mut out = Object::new();
    out.set("render_window", app.render_window.open)
        // The Render window's stage: its zoom ("fit", or screen pixels to a
        // pixel of the render), the point of the picture at its middle, and
        // the render in progress paused, and held yet.
        .set("render_view", {
            let (zoom, [x, y]) = app.render_window.view_state();
            let mut view = Object::new();
            view.set("zoom", zoom.map_or(Value::String("fit".into()), |zoom| Value::Number(zoom as f64)))
                .set("at", vec![Value::Number(x as f64), Value::Number(y as f64)])
                .set("paused", app.batch.is_paused())
                .set("held", app.batch.is_held());
            view.build()
        })
        .set("console", app.console.open)
        .set("inspector", app.show_project)
        .set("tab", app.project_tab.label().to_ascii_lowercase())
        .set("library", app.show_library)
        .set("viewport", app.view_mode.key())
        // How far along the viewport's picture is, for judging a screenshot.
        .set("picture_samples", app.image.samples as f64)
        .set("picture_settled", app.picture_settled(std::time::Duration::from_secs(1)))
        // How many times the person has moved the view between two scripted
        // requests: more than at the last look, and the view is theirs.
        .set("view_moves_by_hand", app.view_moves_by_hand as f64)
        // How far the viewport's picture has got: its samples, and whether
        // Cycles is still preparing the graphics card and has shown nothing.
        .set("viewport_samples", app.image.samples as f64)
        .set("viewport_preparing", matches!(app.engine_note, Some(crate::orchestrator::EngineNote::Preparing(_))))
        // Cycles' view on a stand-in while the card's kernels are built.
        .set("viewport_standing_in", matches!(app.engine_note, Some(crate::orchestrator::EngineNote::StandingIn(_))))
        .set("full_viewport", app.full_viewport)
        .set("statistics", app.show_hud)
        .set("present", app.presenting.is_some())
        .set("edges", app.show_model_edges)
        .set("selection_outline", app.show_selection_outline)
        .set("gizmo", app.show_gizmo)
        .set("light_outlines", app.prefs.show_light_outlines)
        .set("pick_focus", app.focus_pick.armed())
        .set("frame", app.show_render_frame)
        .set("help", app.show_help)
        .set("about", app.show_about)
        .set("self_test", app.self_test.state())
        .set("uv", app.uv_editor.state())
        .set("studio_pictures", {
            // How many Studios show a picture of the scene as it is, of how
            // many, and whether one is being rendered: the Studios tab
            // makes them while it is shown.
            let (current, rendering) = app.studio_tab.pictures(&app.project);
            let mut pictures = Object::new();
            pictures.set("current", current as f64).set("studios", app.project.document().studios.len() as f64).set("rendering", rendering);
            pictures.build()
        })
        .set("library_section", match app.library.section {
            crate::library_tab::Section::Materials => "materials",
            crate::library_tab::Section::Studios => "studios",
        })
        // P's Screenshot: where they go, the last one saved, and whether one
        // is waiting for the graphics card's next frame.
        .set("screenshot", {
            let mut shot = Object::new();
            shot.set("folder", app.screenshots.folder().display().to_string())
                .set("last", app.last_screenshot.as_ref().map_or(Value::Null, |p| Value::String(p.display().to_string())))
                .set("waiting", app.screenshot_waiting);
            shot.build()
        })
        .set("preview_denoise", app.project.render_settings().preview_denoise)
        // The Inspector's page as last drawn: how far down it is, how tall
        // it is, how much of it shows, where in the window that starts and
        // how far it runs past its panel's width, in points.
        .set("inspector_scroll", {
            let [offset, height, shown, top, overflow] = app.inspector_scrolled;
            let mut page = Object::new();
            page.set("offset", offset as f64).set("height", height as f64).set("shown", shown as f64).set("top", top as f64).set("overflow", overflow.max(0.0) as f64);
            page.build()
        })
        // Each inspector page's sections in the order they are drawn, and
        // a drag held for a picture.
        .set("sections", {
            let mut pages = Object::new();
            for (page, _) in crate::sections::PAGES {
                pages.set(page, app.sections.order(page).iter().map(|k| Value::String(k.to_string())).collect::<Vec<_>>());
            }
            pages.set("map_in_view", app.sections.map_in_view());
            pages.set(
                "held",
                match &app.sections.staged {
                    Some((page, section, slot)) => vec![Value::String(page.clone()), Value::String(section.clone()), Value::Number(*slot as f64)],
                    None => Vec::new(),
                },
            );
            pages.build()
        })
        .set("preferences", app.preferences.open)
        .set("preferences_page", app.preferences.page.key())
        .set("spacemouse", {
            // The 3D mouse: the device read, if any, and the six axes as
            // the view takes them now, smoothed.
            let mut mouse = Object::new();
            mouse
                .set("enabled", app.spacemouse.settings.enabled)
                .set("device", app.spacemouse.device().map_or(Value::Null, Value::String))
                // Why one that is there is not read: 3Dconnexion's driver
                // holding it on a Mac, said plainly.
                .set("problem", app.spacemouse.problem().map_or(Value::Null, |p| Value::String(p.message)))
                .set("axes", app.spacemouse.axes().iter().map(|v| Value::Number(*v as f64)).collect::<Vec<_>>());
            mouse.build()
        })
        .set("recent", Value::Array(app.recent.iter().map(|p| Value::String(p.display().to_string())).collect()))
        .set("mode", app.pending_look.unwrap_or_else(crate::theme::appearance).mode.key())
        .set("theme", app.pending_look.unwrap_or_else(crate::theme::appearance).flavor.key())
        .set(
            "graph",
            match app.graph_editor.material().filter(|_| app.graph_editor.open) {
                Some(key) => Value::Number(key.0 as f64),
                None => Value::Null,
            },
        )
        .set(
            "viewport_size",
            Value::Array(vec![
                Value::Number(app.viewport_size.0 as f64),
                Value::Number(app.viewport_size.1 as f64),
            ]),
        );
    out.set("guides", guides_state(&app.guides));
    out.build()
}

/// The guides a script asks for, from those there are: every name read,
/// or why one could not be.
fn guides_from_script(current: &crate::composition::Guides, asked: &tequila_scripting::protocol::GuidesChange) -> Result<crate::composition::Guides, String> {
    use crate::composition::{Corner, Guide, Slope};
    let mut guides = current.clone();
    if let Some(names) = &asked.show {
        let mut chosen = Vec::new();
        for name in names {
            match Guide::from_key(name) {
                Some(guide) => chosen.push(guide),
                None => {
                    let known: Vec<&str> = Guide::ALL.iter().map(|g| g.key()).collect();
                    return Err(format!("`{name}` is not a composition guide; there are {}", known.join(", ")));
                }
            }
        }
        guides.choose_only(&chosen);
    }
    if let Some(on) = asked.on {
        guides.on = on;
    }
    if let Some(corner) = &asked.spiral {
        guides.spiral = Corner::from_key(corner).ok_or_else(|| format!("the spiral winds to `top_left`, `top_right`, `bottom_right` or `bottom_left`, not `{corner}`"))?;
    }
    if let Some(flip) = asked.spiral_flip {
        guides.spiral_flip = flip;
    }
    let slope = |key: &str| Slope::from_key(key).ok_or_else(|| format!("a triangle's diagonal is `rising` or `falling`, not `{key}`"));
    if let Some(key) = &asked.golden_triangle {
        guides.triangle = slope(key)?;
    }
    if let Some(key) = &asked.harmonious_triangles {
        guides.harmony = slope(key)?;
    }
    if let Some(key) = &asked.pyramid {
        guides.pyramid_down = match key.trim().to_ascii_lowercase().as_str() {
            "up" => false,
            "down" => true,
            _ => return Err(format!("the pyramid points `up` or `down`, not `{key}`")),
        };
    }
    Ok(guides)
}

/// The composition guides as the viewport has them.
fn guides_state(guides: &crate::composition::Guides) -> Value {
    let mut out = Object::new();
    out.set("on", guides.on)
        .set("shown", guides.visible())
        .set("show", guides.chosen().map(|g| Value::from(g.key())).collect::<Vec<_>>())
        .set("spiral", guides.spiral.key())
        .set("spiral_flip", guides.spiral_flip)
        .set("golden_triangle", guides.triangle.key())
        .set("harmonious_triangles", guides.harmony.key())
        .set("pyramid", if guides.pyramid_down { "down" } else { "up" });
    out.build()
}

/// A LiveLink message (`docs/livelink-protocol.md`): a modelling
/// application saying hello, pushing what changed, or moving the camera.
fn livelink(app: &mut TequilaApp, message: &Value) -> Reply {
    let kind = message.get("message").and_then(|m| m.as_str()).unwrap_or("");
    match kind {
        "hello" => {
            let protocol = message.get("protocol").and_then(|v| v.as_index()).unwrap_or(1);
            if protocol != 1 {
                return Reply::Failed(format!("this Tequila speaks LiveLink protocol 1, not {protocol}"));
            }
            let client = message.get("client").and_then(|v| v.as_str()).unwrap_or("a client");
            app.project.status = format!("LiveLink: {client} connected");
            let mut out = Object::new();
            out.set("protocol", 1.0)
                .set("session", std::process::id() as f64)
                .set("scene", app.project.document().meta.name.clone())
                .set("capabilities", ["sync", "camera", "materials", "deletes"].iter().map(|s| Value::from(*s)).collect::<Vec<_>>());
            Reply::Value(out.build())
        }
        "sync" => {
            let sync = match tequila_format::livelink::read_sync(message) {
                Ok(sync) => sync,
                Err(error) => return Reply::Failed(format!("the sync could not be read: {error}")),
            };
            let (command, report) = tequila_scene::livelink::plan(app.project.document(), &sync);
            if let Err(error) = app.project.apply(command) {
                return Reply::Failed(format!("the sync could not be applied: {error}"));
            }
            app.project.status = format!(
                "LiveLink: {} updated, {} added, {} hidden",
                report.matched, report.added, report.removed
            );
            let mut out = Object::new();
            out.set_some("transaction", message.get("transaction").and_then(|v| v.as_f64()))
                .set("matched", report.matched as f64)
                .set("added", report.added as f64)
                .set("removed", report.removed as f64);
            Reply::Value(out.build())
        }
        "camera" => {
            let vector = |key: &str| message.get(key).and_then(|v| v.as_f32_array()).filter(|v| v.len() == 3).map(|v| [v[0], v[1], v[2]]);
            let (Some(from), Some(at)) = (vector("position"), vector("target")) else {
                return Reply::Failed("a camera message needs a position and a target".into());
            };
            let look = tequila_scripting::protocol::Look {
                from: Some(from),
                at: Some(at),
                focal_length: message.get("focal_length").and_then(|v| v.as_f32()),
                ..Default::default()
            };
            self::look(app, &look)
        }
        other => Reply::Failed(format!("`{other}` is not a LiveLink message: hello, sync or camera")),
    }
}

/// A background render. See [`Operation::Queue`].
fn queue(app: &mut TequilaApp, job: &tequila_scripting::protocol::QueueRender) -> Reply {
    let mut settings = app.project.render_settings().clone();
    for (value, target, name) in [
        (job.width, &mut settings.width, "width"),
        (job.height, &mut settings.height, "height"),
    ] {
        if let Some(value) = value {
            if !(16..=16384).contains(&value) {
                return Reply::Failed(format!("{name} must be between 16 and 16384 pixels"));
            }
            *target = value;
        }
    }
    if let Some(samples) = job.samples {
        if samples == 0 {
            return Reply::Failed("samples must be at least 1".into());
        }
        settings.max_samples = samples;
    }
    if let Some(folder) = &job.folder {
        settings.output_directory = folder.clone();
    }
    if let Some(filename) = &job.filename {
        settings.filename_template = filename.clone();
    }
    if let Some(denoise) = job.denoise {
        settings.denoise = denoise;
    }
    if let Some(engine) = &job.engine {
        let Some(engine) = tequila_scene::render::RenderEngine::from_key(engine) else {
            return Reply::Failed(format!("`{engine}` is not an engine: tequila, tequila-gpu, cycles-cpu or cycles-gpu"));
        };
        settings.engine = engine;
    }
    // A region is kept only if it still fits the image it is now part of.
    if let Some(region) = &settings.region {
        if region.x + region.width > settings.width || region.y + region.height > settings.height {
            settings.region = None;
        }
    }
    if job.network == Some(true) {
        if job.camera.is_some() {
            return Reply::Failed("a network render is of the active camera; select the camera first (camera.select)".into());
        }
        let every = job.configurations == Some(true);
        let folder = crate::render_window::output_directory(&settings, app.project.path.as_deref());
        return match app.render_window.send_to_network(&settings, &mut app.project, every) {
            Ok(count) => {
                let mut out = Object::new();
                out.set("count", count as f64)
                    .set("network", true)
                    .set("folder", folder.display().to_string())
                    .set("note", "sent to the render nodes; the files land in the folder as they finish (Render window, Network rendering)");
                Reply::Value(out.build())
            }
            Err(why) => Reply::Failed(why),
        };
    }
    if job.studios == Some(true) {
        if app.project.document().studios.is_empty() {
            return Reply::Failed("there are no Snapshots (`studios` here); set them with studio.set or apply a studio preset".into());
        }
        let folder = crate::render_window::output_directory(&settings, app.project.path.as_deref());
        let ids = app.queue_studios(Some(settings));
        let mut out = Object::new();
        out.set("jobs", ids.iter().map(|&id| Value::from(id as f64)).collect::<Vec<_>>())
            .set("count", ids.len() as f64)
            .set("folder", folder.display().to_string())
            .set("note", "one job per Snapshot, each view captured now; query jobs for progress");
        return Reply::Value(out.build());
    }
    if let Some(wanted) = &job.studio {
        let studios = &app.project.document().studios;
        let Some(index) = studios
            .iter()
            .position(|s| &s.name == wanted)
            .or_else(|| wanted.parse::<usize>().ok().filter(|&i| i < studios.len()))
        else {
            let names: Vec<&str> = studios.iter().map(|s| s.name.as_str()).collect();
            return Reply::Failed(format!("there is no Snapshot `{wanted}`; there are {}", if names.is_empty() { "none".to_string() } else { names.join(", ") }));
        };
        // Applied for the render and taken back, as a batch of views is.
        let before = app.project.last_studio.clone();
        app.project.begin_group();
        if let Err(error) = app.project.apply(tequila_scene::Command::ApplyStudio { index }) {
            app.project.abandon_group();
            return Reply::Failed(error.to_string());
        }
        let name = job.name.clone().unwrap_or_else(|| app.project.document().studios[index].name.clone());
        let camera = app.project.document().cameras.active_index();
        let (width, height, samples) = (settings.width, settings.height, settings.max_samples);
        let folder = crate::render_window::output_directory(&settings, app.project.path.as_deref());
        let id = app.project.enqueue(name.clone(), camera, settings);
        app.project.abandon_group();
        app.project.last_studio = before;
        app.camera.adopt(app.project.camera());
        app.submit();
        let mut out = Object::new();
        out.set("job", id as f64)
            .set("name", name)
            .set("width", width as f64)
            .set("height", height as f64)
            .set("samples", samples as f64)
            .set("folder", folder.display().to_string())
            .set("note", "the Snapshot is captured now and the scene left as it was; query jobs for progress and the file");
        return Reply::Value(out.build());
    }
    if job.frames == Some(true) {
        let Some(animation) = app.project.document().animation.clone() else {
            return Reply::Failed("there is no animation to render; set a turntable or an exploded view up first with animation.set".into());
        };
        if job.camera.is_some() {
            return Reply::Failed("a turntable is rendered from the active camera; select the camera first (camera.select)".into());
        }
        let (first, last) = (job.first.unwrap_or(0), job.last.unwrap_or(u32::MAX));
        let total = animation.range(first, last).count();
        if total == 0 {
            return Reply::Failed(format!("the animation has no frames from {first} to {last}"));
        }
        let folder = crate::render_window::output_directory(&settings, app.project.path.as_deref());
        let (width, height, samples) = (settings.width, settings.height, settings.max_samples);
        let window_was_open = app.render_window.open;
        let ids = app.queue_frames(first, last, Some(settings));
        // The window's button opens the Render window; a script's request
        // leaves the windows as they were.
        app.render_window.open = window_was_open;
        let mut out = Object::new();
        out.set("jobs", ids.iter().map(|&id| Value::from(id as f64)).collect::<Vec<_>>())
            .set("count", ids.len() as f64)
            .set("already_rendered", (total - ids.len()) as f64)
            .set("width", width as f64)
            .set("height", height as f64)
            .set("samples", samples as f64)
            .set("folder", folder.display().to_string())
            .set("note", "one job a frame, the product turned and its parts as far apart as each frame says and captured now, the scene left as it was; a frame whose file is already in the folder is left out. query jobs for progress; stop with all ends the turntable early");
        return Reply::Value(out.build());
    }
    if job.configurations == Some(true) {
        if app.project.document().configurator.is_empty() {
            return Reply::Failed("there is no configurator; set one with configurator.set".into());
        }
        let folder = crate::render_window::output_directory(&settings, app.project.path.as_deref());
        let ids = app.queue_configurations(Some(settings));
        let mut out = Object::new();
        out.set("jobs", ids.iter().map(|&id| Value::from(id as f64)).collect::<Vec<_>>())
            .set("count", ids.len() as f64)
            .set("folder", folder.display().to_string())
            .set("note", "one job per valid combination, each scene captured now; query jobs for progress");
        return Reply::Value(out.build());
    }
    let cameras = &app.project.document().cameras;
    let camera = job.camera.unwrap_or_else(|| cameras.active_index());
    let Some(saved) = cameras.get(camera) else {
        return Reply::Failed(format!(
            "there is no camera {camera}; this scene has {} (numbered from 0)",
            cameras.len()
        ));
    };
    let name = job.name.clone().unwrap_or_else(|| saved.name.clone());
    let folder = crate::render_window::output_directory(&settings, app.project.path.as_deref());
    let (width, height, samples) = (settings.width, settings.height, settings.max_samples);
    let id = app.project.enqueue(name.clone(), camera, settings);
    let mut out = Object::new();
    out.set("job", id as f64)
        .set("name", name)
        .set("width", width as f64)
        .set("height", height as f64)
        .set("samples", samples as f64)
        .set("folder", folder.display().to_string())
        .set(
            "note",
            "the scene and camera are captured now; query jobs for progress and the file",
        );
    Reply::Value(out.build())
}

fn jobs(app: &TequilaApp) -> Value {
    let list = app
        .project
        .queue()
        .jobs()
        .iter()
        .map(|job| {
            let mut entry = Object::new();
            entry
                .set("id", job.id as f64)
                .set("name", job.name.clone())
                .set("state", job.state.label().to_ascii_lowercase())
                .set("progress", crate::render_window::progress(job))
                .set("samples", job.samples as f64)
                .set("max_samples", job.settings.max_samples as f64)
                .set("seconds", job.seconds)
                .set("width", job.settings.width as f64)
                .set("height", job.settings.height as f64);
            entry.set_some("output", job.output.clone());
            if !job.message.is_empty() {
                entry.set("message", job.message.clone());
            }
            entry.build()
        })
        .collect();
    let mut out = Object::new();
    out.set("jobs", Value::Array(list))
        .set("rendering", app.batch.is_running());
    out.build()
}

fn history(app: &TequilaApp) -> Value {
    let step = |step: Option<(&'static str, usize)>| match step {
        Some((name, commands)) => {
            let mut out = Object::new();
            out.set("command", name).set("commands", commands as f64);
            out.build()
        }
        None => Value::Null,
    };
    let mut out = Object::new();
    out.set("undo", step(app.project.undo_step()))
        .set("redo", step(app.project.redo_step()))
        .set("unsaved", app.project.has_unsaved_changes())
        .set(
            "path",
            app.project
                .path
                .as_deref()
                .map(absolute)
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
    out.build()
}

/// Where the camera is, in the terms `look` takes.
fn camera_state(app: &TequilaApp) -> Value {
    tequila_scripting::document::camera(&app.camera, &app.project.camera().name)
}

/// Put the camera somewhere. See [`Operation::Look`].
fn look(app: &mut TequilaApp, look: &tequila_scripting::protocol::Look) -> Reply {
    let to_vec = |v: [f32; 3]| Vec3 { x: v[0], y: v[1], z: v[2] };
    let focus = match look.focus_point(app.project.document()) {
        Ok(point) => point,
        Err(why) => return Reply::Failed(why),
    };
    let mut orbit = app.camera;
    if let Some(name) = &look.view {
        match crate::orbit::OrbitCamera::view_named(name) {
            Some(view) => orbit.set_standard_view(view),
            None => {
                return Reply::Failed(format!(
                    "`{name}` is not a view; try front, back, left, right, top, bottom or iso"
                ))
            }
        }
    }
    let target = look.at.map(to_vec).unwrap_or(orbit.target);
    if let Some(from) = look.from {
        let eye = to_vec(from);
        if (eye - target).length() < 1e-6 {
            return Reply::Failed("the camera cannot look at the point it is standing on".into());
        }
        if look.yaw.is_some() || look.pitch.is_some() || look.distance.is_some() {
            return Reply::Failed("give either `from`, or yaw/pitch/distance, not both".into());
        }
        orbit.place_from(eye, target);
    } else if look.at.is_some() || look.yaw.is_some() || look.pitch.is_some() || look.distance.is_some() {
        if let Some(distance) = look.distance {
            if distance <= 0.0 {
                return Reply::Failed("distance must be more than zero".into());
            }
        }
        orbit.place(
            target,
            look.yaw.map(f32::to_radians).unwrap_or(orbit.yaw),
            look.pitch.map(f32::to_radians).unwrap_or(orbit.pitch),
            look.distance.unwrap_or(orbit.distance),
        );
    }
    if let Some(focal) = look.focal_length {
        if !(1.0..=2000.0).contains(&focal) {
            return Reply::Failed("focal_length is in millimetres, between 1 and 2000".into());
        }
        match &mut orbit.camera.projection {
            tequila_render_core::camera::Projection::Perspective { focal_length_mm }
            | tequila_render_core::camera::Projection::Shift { focal_length_mm, .. } => {
                *focal_length_mm = focal;
            }
            _ => {
                return Reply::Failed(
                    "this camera is orthographic or 360°, which have no focal length".into(),
                )
            }
        }
    }
    // Focused from where the camera ends up, as Pick focus is from the view.
    if let Some(point) = focus {
        if let Err(why) = tequila_scene::focus::focus_on(&mut orbit.camera, point) {
            return Reply::Failed(why.message().into());
        }
    }
    app.camera = orbit;
    record_camera(app);
    Reply::Value(camera_state(app))
}

/// Put the viewport's camera into the document now, as its own undo step.
///
/// Now, rather than on the next frame, so it is undoable and belongs to the
/// batch it arrived in. Its own step, because camera commands merge the way a
/// drag's frames should — and without the barriers, two scripted moves became
/// one undo, and a scripted move merged into the person's own last orbit.
fn record_camera(app: &mut TequilaApp) {
    app.project.end_interaction();
    app.sync_viewport_camera();
    app.project.end_interaction();
}

fn answer(app: &mut TequilaApp, query: Query) -> Value {
    match query {
        Query::Library => tequila_scripting::document::library(&crate::library_tab::user_library_path()),
        Query::Api => tequila_scripting::document::api(OPERATIONS, QUERIES, LIMITS),
        Query::Context => {
            let mut out = Object::new();
            out.set("scene", scene(app));
            out.set("nodes", nodes(app.project.document()));
            out.set("materials", materials(app.project.document()));
            out.set("selection", answer(app, Query::Selection));
            out.set("camera", answer(app, Query::Camera));
            let description = tequila_format::scene_description(app.project.document());
            if let Ok(value) = tequila_format::json::parse(description.as_bytes()) { out.set("document", value); }
            out.set("generation", app.project.generation() as f64);
            out.build()
        }
        Query::Scene => scene(app),
        Query::Nodes => nodes(app.project.document()),
        Query::Materials => materials(app.project.document()),
        Query::Selection => {
            let ids: Vec<Value> = app
                .project
                .selection
                .nodes()
                .map(|id| Value::Number(id.0 as f64))
                .collect();
            let mut out = Object::new();
            out.set("nodes", Value::Array(ids));
            out.build()
        }
        Query::Commands => tequila_scripting::document::commands(),
        Query::Camera => camera_state(app),
        Query::Ui => ui_state(app),
        Query::Jobs => jobs(app),
        Query::History => history(app),
    }
}

fn scene(app: &mut TequilaApp) -> Value {
    tequila_scripting::document::scene(app.project.document(), app.project.path.as_deref())
}

/// Update an imported model from its file, or from `path`: the model `node`
/// belongs to, or the selection's. Read here rather than on a worker, like a
/// scripted import, so the reply can say what it did.
fn reimport(app: &mut TequilaApp, node: Option<u64>, path: Option<&str>, tessellation: Option<&str>) -> Reply {
    let Some(node) = node.map(NodeId).or_else(|| app.project.selection.active()) else {
        return Reply::Failed("name a node of the model, or select one".into());
    };
    if !app.project.document().tree.contains(node) {
        return Reply::Failed(format!("there is no node {}", node.0));
    }
    let roots = tequila_scene::reimport::import_roots(app.project.document(), node);
    let quality = match tessellation.map(|t| (t, tequila_import::step::Tessellation::from_label(t))) {
        None => None,
        Some((_, Some(quality))) => Some(quality),
        Some((name, None)) => return Reply::Failed(format!("`{name}` is not a tessellation: draft, medium, high, ultra, \"detail 0-100\" or \"custom <deviation> <angle>°\"")),
    };
    // Divided again from the CAD source kept with the project, when there
    // is one and no other file was named.
    let kept = roots
        .first()
        .and_then(|r| app.project.document().tree.get(*r))
        .and_then(|n| n.metadata.get(tequila_scene::document::BREP))
        .and_then(|id| app.project.document().sources.get(id))
        .cloned();
    let recorded = tequila_scene::reimport::source_file(app.project.document(), &roots).map(std::path::PathBuf::from);
    let read = match (quality, path, kept) {
        (Some(quality), None, Some(bytes)) => {
            let name = recorded.as_ref().and_then(|p| p.file_stem()).map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "Model".into());
            Some(tequila_import::read_cad(&bytes, &name, recorded.clone(), quality))
        }
        _ => None,
    };
    let file = match path {
        Some(path) => std::path::PathBuf::from(path),
        None => match tequila_scene::reimport::source_file(app.project.document(), &roots) {
            Some(file) => std::path::PathBuf::from(file),
            None => return Reply::Failed("this model records no file; give a path".into()),
        },
    };
    let read = read.unwrap_or_else(|| tequila_import::read_file_with(&file, tequila_import::reload_quality(app.project.document(), &roots, quality)));
    let model = match read {
        Ok(model) => model,
        Err(error) => return Reply::Failed(error.to_string()),
    };
    match app.project.update_read(model, &roots) {
        Ok(report) => {
            let mut out = Object::new();
            out.set("matched", report.matched as f64)
                .set("added", Value::Array(report.added.iter().map(|n| Value::String(n.clone())).collect()))
                .set(
                    "removed",
                    Value::Array(
                        report
                            .removed
                            .iter()
                            .map(|(id, name)| {
                                let mut entry = Object::new();
                                entry.set("id", id.0 as f64).set("name", name.clone());
                                entry.build()
                            })
                            .collect(),
                    ),
                );
            Reply::Value(out.build())
        }
        Err(error) => Reply::Failed(error),
    }
}

/// A PBR texture pack as materials, the first put on `nodes` or on the
/// selection. The same route the File menu and the Material tab take.
/// The material library, as a script reaches it: presets put on parts
/// through the bus, like a drop from the browser, and the user's own
/// library added to, exported from or tidied - the browser re-reading it,
/// so the person sees what the script did.
fn library(app: &mut TequilaApp, request: &tequila_scripting::protocol::LibraryRequest) -> Reply {
    use tequila_scripting::document::{library_request, LibraryOutcome};
    // Looking changes nothing: answered without reading the library again
    // for the panel.
    if request.action == "search" {
        let all = tequila_scripting::document::library(&crate::library_tab::user_library_path());
        let words = request.search.as_deref().or(request.name.as_deref());
        return Reply::Value(tequila_scripting::document::library_search(&all, words, request.category.as_deref(), request.limit.unwrap_or(20)));
    }
    let selection: Vec<NodeId> = app.project.selection.nodes().collect();
    let pack = |path: &std::path::Path, size: f32, name: String, category: String, tags: Vec<String>| {
        tequila_import::texture_set::library_entry(path, size, name, category, tags).map_err(|e| e.to_string())
    };
    match library_request(request, app.project.document(), &selection, &crate::library_tab::user_library_path(), &pack) {
        Ok(outcome @ LibraryOutcome::Commands(..)) => {
            let reply = carry_out(app, outcome);
            app.library.note_used(&request.name.clone().unwrap_or_default());
            reply
        }
        Ok(outcome) => {
            app.library.reload();
            carry_out(app, outcome)
        }
        Err(error) => Reply::Failed(error),
    }
}

/// A `scene.set_shape` from a script, given a mesh of its own where it
/// named none, or named the one the part already has: the viewport keeps
/// what it built for a mesh by its key, and a new shape under the old key
/// read back right and went on being drawn as the old one.
fn with_fresh_mesh(mut command: tequila_scene::Command, document: &tequila_scene::document::SceneDocument) -> tequila_scene::Command {
    if let tequila_scene::Command::SetShape { node, mesh, .. } = &mut command {
        let current = match document.tree.get(*node).map(|part| &part.kind) {
            Some(tequila_scene::tree::NodeKind::Part { mesh }) => Some(*mesh),
            _ => None,
        };
        if mesh.0 == tequila_scripting::protocol::UNSET_MESH || Some(*mesh) == current {
            let (keys, _, _) = tequila_scene::command::reserve_keys(document, 1, 0, 0);
            *mesh = keys[0];
        }
    }
    command
}

/// `add_shape`: a simple shape as a new part, as Add › Shape adds one, and
/// of the sizes asked for where any were. One step to undo.
fn add_shape(app: &mut TequilaApp, shape: &str, sizes: [Option<f32>; 4]) -> Reply {
    use tequila_scene::shapes::{Dimension, Shape};
    let Some(shape) = Shape::from_key(shape) else {
        return Reply::Failed(format!("`{shape}` is not a shape"));
    };
    let (payload, id) = tequila_scene::shapes::add(app.project.document(), shape, None);
    // Inside a batch the batch is the step; alone, this is.
    let own_step = !app.project.in_group();
    if own_step {
        app.project.begin_group();
    }
    let failed = |app: &mut TequilaApp, error: String| {
        if own_step {
            app.project.abandon_group();
        }
        Reply::Failed(error)
    };
    if let Err(error) = app.project.apply(tequila_scene::Command::Import { payload: Box::new(payload) }) {
        return failed(app, error.to_string());
    }
    let Some(mut spec) = app.project.document().tree.get(id).and_then(|part| part.shape) else {
        return failed(app, "the shape was not added".into());
    };
    let dimensions = [Dimension::Width, Dimension::Depth, Dimension::Height, Dimension::Radius];
    if sizes.iter().any(Option::is_some) {
        for (dimension, size) in dimensions.into_iter().zip(sizes) {
            if let Some(size) = size {
                spec.set(dimension, size);
            }
        }
        let (keys, _, _) = tequila_scene::command::reserve_keys(app.project.document(), 1, 0, 0);
        if let Err(error) = app.project.apply(tequila_scene::Command::SetShape { node: id, shape: spec, mesh: keys[0] }) {
            return failed(app, error.to_string());
        }
    }
    if own_step {
        app.project.end_group();
    }
    app.project.end_interaction();
    let mut out = Object::new();
    out.set("node", id.0 as f64).set("shape", shape.key());
    // The sizes it has, by the names this shape gives them.
    let mut sized = Object::new();
    for &(dimension, label) in spec.dimensions() {
        let key = match dimension {
            Dimension::Width => "width",
            Dimension::Depth => "depth",
            Dimension::Height => "height",
            Dimension::Radius => "radius",
        };
        sized.set(key, spec.get(dimension));
        let _ = label;
    }
    out.set("size", sized.build());
    out.set("note", "Sizes are metres. It stands beside what is in the scene, on the floor: move it with scene.set_transform, resize it with scene.set_shape.");
    Reply::Value(out.build())
}

/// Studio presets (`docs/studio-presets.md`): listed, applied by id, the
/// scene's studio saved as one, installed, exported, deleted, and every view
/// rendered.
fn studio_preset(app: &mut TequilaApp, request: &Value) -> Reply {
    use tequila_format::studio_preset as presets;
    use tequila_scripting::studio_presets as shared;
    let action = request.get("action").and_then(|a| a.as_str()).unwrap_or("").to_ascii_lowercase();
    let path = |what: &str| request.get("path").and_then(|v| v.as_str()).map(std::path::PathBuf::from).ok_or_else(|| format!("`{action}` needs {what} \"path\""));
    let done = |result: Result<(), String>| match result {
        Ok(()) => Reply::Done,
        Err(e) => Reply::Failed(e),
    };
    match action.as_str() {
        "list" => Reply::Value(shared::list(crate::studio_presets::product_radius(&app.project))),
        "apply" => {
            let (file, options) = match shared::named(request, "apply").and_then(|file| shared::options(request).map(|o| (file, o))) {
                Ok(found) => found,
                Err(e) => return Reply::Failed(e),
            };
            let dress = request.get("dress").and_then(|v| v.as_bool()).unwrap_or(false);
            match crate::studio_presets::apply(&mut app.project, &file, options, dress) {
                Ok(applied) => {
                    app.camera.adopt(app.project.camera());
                    app.submit();
                    let mut out = Object::new();
                    out.set("applied", file.preset.id.clone())
                        .set("views", applied.views as f64)
                        .set("lights", applied.lights as f64)
                        .set("cameras", applied.cameras as f64)
                        .set("scale", applied.scale)
                        .set("dressed", applied.dressed as f64)
                        .set("note", "one undo step; the first view is applied - studio.apply or queue studio=<name> for the others");
                    Reply::Value(out.build())
                }
                Err(e) => Reply::Failed(e),
            }
        }
        "save" => {
            let thumbnail = crate::studio_presets::thumbnail_png(&app.image);
            match crate::studio_presets::save(&app.project, &shared::save_as(request), thumbnail.as_deref()) {
                Ok(file) => {
                    app.library.reload_studios();
                    Reply::Value(shared::describe(&file, false))
                }
                Err(e) => Reply::Failed(e),
            }
        }
        "delete" => {
            let result = shared::named(request, "delete").and_then(|file| presets::delete(&file));
            app.library.reload_studios();
            done(result)
        }
        "install" => match path("the package's or the folder's").and_then(|from| presets::install(&from, &crate::library_tab::user_library_path())) {
            Ok(installed) => {
                app.library.reload();
                app.library.reload_studios();
                let mut out = Object::new();
                out.set("installed", installed.preset.preset.id.clone())
                    .set("path", installed.preset.path.display().to_string())
                    .set("materials", Value::Array(installed.materials.into_iter().map(Value::String).collect()));
                Reply::Value(out.build())
            }
            Err(e) => Reply::Failed(e),
        },
        "export" => done(path("the package's").and_then(|to| shared::named(request, "export").and_then(|file| presets::export(&file, &to)))),
        "render_all" => {
            if app.project.document().studios.is_empty() {
                return Reply::Failed("there are no Snapshots (`studios` here); apply a studio preset first".into());
            }
            let ids = app.queue_studios(None);
            let mut out = Object::new();
            out.set("jobs", ids.iter().map(|&id| Value::from(id as f64)).collect::<Vec<_>>()).set("count", ids.len() as f64);
            Reply::Value(out.build())
        }
        other => Reply::Failed(format!("`{other}` is not a studio preset action")),
    }
}

/// A material of the caller's own, from a recipe: made, changed, read back,
/// shown on a ball or kept in the library (`tequila_scripting::material`).
fn material(app: &mut TequilaApp, request: &tequila_scripting::protocol::MaterialRequest) -> Reply {
    let selection: Vec<NodeId> = app.project.selection.nodes().collect();
    match tequila_scripting::material::material_request(request, app.project.document(), &selection, &crate::library_tab::user_library_path()) {
        Ok(outcome) => {
            if request.action == "save" {
                app.library.reload();
            }
            carry_out(app, outcome)
        }
        Err(error) => Reply::Failed(error),
    }
}

/// Plugins made and driven by a script or an AI app: written into the
/// user's plugins folder, listed, run, their logs read. Turning one with code
/// on is asked of the person in the Plugins window, never done here.
fn plugin(app: &mut TequilaApp, request: &tequila_scripting::protocol::PluginRequest) -> Reply {
    use crate::plugins::Origin;
    let id = request.plugin.clone().unwrap_or_default();
    let strings = |items: &mut dyn Iterator<Item = String>| Value::Array(items.map(Value::String).collect());
    match request.action.as_str() {
        "guide" => Reply::Value(crate::plugins::guide()),
        "list" => {
            let mut list = Vec::new();
            for plugin in &app.plugins.plugins {
                let id = &plugin.manifest.id;
                let mut entry = Object::new();
                entry
                    .set("id", id.as_str())
                    .set("name", plugin.manifest.name.as_str())
                    .set("version", plugin.manifest.version.as_str())
                    .set("description", plugin.manifest.description.as_str())
                    .set("origin", if plugin.origin == Origin::Bundled { "example" } else { "user" })
                    .set("enabled", app.plugins.is_enabled(id))
                    .set("runs_code", plugin.runs_code())
                    .set("running", app.plugins.hosts.contains_key(id))
                    .set("commands", strings(&mut plugin.manifest.commands.iter().map(|c| c.id.clone())))
                    .set("panels", strings(&mut plugin.manifest.panels.iter().map(|p| p.id.clone())))
                    .set("events", strings(&mut plugin.manifest.events.iter().cloned()))
                    .set("folder", plugin.folder.display().to_string());
                if let Some(failure) = app.plugins.failures.get(id) {
                    entry.set("failure", failure.as_str());
                }
                list.push(entry.build());
            }
            let mut out = Object::new();
            out.set("plugins", Value::Array(list))
                .set("problems", strings(&mut app.plugins.problems.iter().cloned()))
                .set("python", crate::plugins::python().is_some())
                .set("folder", app.plugins.user_folder().display().to_string());
            Reply::Value(out.build())
        }
        "write" => {
            // An existing user plugin is written where it is; a new one, or
            // one of the examples made the person's own, in a folder named
            // for its id.
            let existing = app.plugins.get(&id).filter(|p| p.origin == Origin::User).map(|p| p.folder.clone());
            let folder = existing.clone().unwrap_or_else(|| app.plugins.user_folder().join(&id));
            match crate::plugins::write_files(&folder, &id, &request.files) {
                Ok(folder) => {
                    app.plugins.reload();
                    // A plugin that was not the person's own before - new,
                    // or an example taken over - is not trusted for being
                    // written: they turn it on, and are asked. Nor is one
                    // whose code the asker wants the person to look at again.
                    let runs_code = app.plugins.get(&id).is_some_and(|p| p.runs_code());
                    let was_on = app.plugins.is_enabled(&id);
                    if runs_code && was_on && (existing.is_none() || request.ask) {
                        let _ = app.plugins.set_enabled(&id, false);
                        if request.ask {
                            app.plugins_window.ask_to_enable(&id);
                        }
                    }
                    let restarted = app.plugins.hosts.contains_key(&id) || app.plugins.failures.contains_key(&id);
                    if restarted {
                        app.plugins.restart(&id);
                    }
                    let mut out = Object::new();
                    out.set("id", id.as_str())
                        .set("folder", folder.display().to_string())
                        .set("written", request.files.len() as f64)
                        .set("enabled", app.plugins.is_enabled(&id))
                        .set("restarted", restarted);
                    Reply::Value(out.build())
                }
                Err(error) => Reply::Failed(error),
            }
        }
        _ if app.plugins.get(&id).is_none() => Reply::Failed(format!("no plugin `{id}`; `plugin list` names them")),
        "log" => {
            let wanted = request.lines.unwrap_or(40).max(1);
            let log = app.plugins.logs.get(&id);
            let lines: Vec<String> = log.map(|l| l.iter().skip(l.len().saturating_sub(wanted)).cloned().collect()).unwrap_or_default();
            let mut out = Object::new();
            out.set("id", id.as_str())
                .set("lines", strings(&mut lines.into_iter()))
                .set("total", app.plugins.logged.get(&id).copied().unwrap_or(0) as f64)
                .set("running", app.plugins.hosts.contains_key(&id));
            if let Some(failure) = app.plugins.failures.get(&id) {
                out.set("failure", failure.as_str());
            }
            Reply::Value(out.build())
        }
        "run" => {
            let command = request.command.clone().unwrap_or_default();
            let known = app.plugins.get(&id).is_some_and(|p| p.manifest.commands.iter().any(|c| c.id == command) || p.manifest.panels.iter().any(|panel| panel.commands().contains(&command.as_str())))
                // Or one of a panel its code laid out while it runs.
                || app.plugins.panels.iter().any(|open| open.plugin == id && open.spec.commands().contains(&command.as_str()));
            if !known {
                return Reply::Failed(format!("`{id}` has no command `{command}`"));
            }
            if !app.plugins.is_enabled(&id) {
                return Reply::Failed(format!("`{id}` is off; `plugin enable` asks the person to turn it on"));
            }
            let panel = app.plugins.get(&id).and_then(|p| p.manifest.commands.iter().find(|c| c.id == command)).and_then(|c| c.panel.clone());
            match app.plugins.run(&id, &command, &request.values) {
                Ok(()) => {
                    let mut out = Object::new();
                    match panel {
                        Some(panel) => out.set("opened_panel", panel),
                        None => out.set("sent", true).set("note", "it runs on its own; `plugin log` shows what it printed, `finished` when done, and any traceback"),
                    };
                    Reply::Value(out.build())
                }
                Err(error) => Reply::Failed(error),
            }
        }
        "enable" => {
            let mut out = Object::new();
            if app.plugins.is_enabled(&id) {
                out.set("enabled", true);
            } else if app.plugins.get(&id).is_some_and(|p| p.runs_code()) {
                app.plugins_window.ask_to_enable(&id);
                out.set("enabled", false)
                    .set("asked", true)
                    .set("note", "it runs Python, so Tequila is asking the person to turn it on; `plugin list` shows when they have");
            } else {
                if let Err(error) = app.plugins.set_enabled(&id, true) {
                    return Reply::Failed(error);
                }
                out.set("enabled", true);
            }
            Reply::Value(out.build())
        }
        "restart" => {
            app.plugins.restart(&id);
            Reply::Done
        }
        other => Reply::Failed(format!("`{other}` is not a plugin action")),
    }
}

/// Commands as one undo step, all or none, then the answer.
fn carry_out(app: &mut TequilaApp, outcome: tequila_scripting::document::LibraryOutcome) -> Reply {
    use tequila_scripting::document::LibraryOutcome;
    match outcome {
        LibraryOutcome::Commands(commands, value) => {
            app.project.begin_group();
            for command in commands {
                if let Err(error) = app.project.apply(command) {
                    app.project.abandon_group();
                    return Reply::Failed(error.to_string());
                }
            }
            app.project.end_group();
            app.project.end_interaction();
            Reply::Value(value)
        }
        LibraryOutcome::Done(value) => Reply::Value(value),
    }
}

/// `substance`: Adobe Substance materials (`docs/02` §5.6), through the same
/// routes as the File menu and the Material tab (`crate::substance`).
fn substance(app: &mut TequilaApp, request: &Value) -> Reply {
    use tequila_scripting::substance as shared;
    let action = request.get("action").and_then(|a| a.as_str()).unwrap_or("").to_ascii_lowercase();
    let path = || request.get("path").and_then(|v| v.as_str()).map(std::path::PathBuf::from);
    // The material a request is about: named, or the selected part's.
    let material = |app: &TequilaApp| -> Result<tequila_scene::tree::MaterialKey, String> {
        let key = match request.get("material").and_then(|v| v.as_index()) {
            Some(id) => tequila_scene::tree::MaterialKey(id as u64),
            None => app
                .project
                .selection
                .active()
                .and_then(|n| app.project.document().tree.get(n))
                .and_then(|n| n.material)
                .ok_or("name the Substance material as \"material\", or select a part that has one")?,
        };
        match app.project.document().materials.get(key) {
            Some(d) if d.substance.is_some() => Ok(key),
            Some(d) => Err(format!("`{}` is not a Substance material", d.name)),
            None => Err(format!("there is no material {}", key.0)),
        }
    };
    let state_of = |app: &TequilaApp, key: tequila_scene::tree::MaterialKey| -> Value {
        let definition = app.project.document().materials.get(key);
        let link = definition.and_then(|d| d.substance.as_deref());
        let (state, detail) = match app.substance.state(key) {
            Some(crate::substance::State::Rendered) => ("rendered", None),
            Some(crate::substance::State::Waiting) => ("waiting", None),
            Some(crate::substance::State::Rendering) => ("rendering", None),
            Some(crate::substance::State::Failed(e)) => ("failed", Some(e.clone())),
            Some(crate::substance::State::NoTools) => ("no_tools", Some(tequila_import::substance::bridge::INSTALL_HINT.to_string())),
            Some(crate::substance::State::Missing) => ("missing", None),
            Some(crate::substance::State::Unreadable(e)) => ("unreadable", Some(e.clone())),
            Some(crate::substance::State::Shared(owner)) => ("shared", Some(format!("shares its maps with `{owner}`; give it maps of its own in the Material tab"))),
            None => ("unknown", None),
        };
        let mut out = Object::new();
        out.set("material", key.0 as f64)
            .set("name", definition.map(|d| d.name.clone()).unwrap_or_default())
            .set("state", state)
            .set_some("detail", detail);
        if let Some(link) = link {
            out.set("substance", tequila_format::substance_to_json(link));
            let maps: Vec<Value> = link
                .maps
                .iter()
                .filter_map(|(output, texture)| {
                    let source = app.project.document().textures.get(*texture)?;
                    let mut map = Object::new();
                    map.set("output", output.clone()).set("file", source.path.display().to_string()).set("exists", source.path.is_file());
                    Some(map.build())
                })
                .collect();
            out.set("maps", Value::Array(maps));
        }
        out.build()
    };
    match action.as_str() {
        "info" => {
            let Some(file) = path() else { return Reply::Failed("`info` needs the file's \"path\"".into()) };
            match app.substance.describe(&file) {
                Ok(described) => Reply::Value(shared::info(&file, &described, &app.substance.tools)),
                Err(error) => Reply::Failed(error),
            }
        }
        "tools" => {
            if let Some(given) = request.get("path") {
                let folder = given.as_str().filter(|s| !s.is_empty()).map(std::path::PathBuf::from);
                if let Err(error) = app.substance.set_tools_folder(folder) {
                    return Reply::Failed(error);
                }
            } else {
                app.substance.find_tools();
            }
            Reply::Value(shared::tools(&app.substance.tools))
        }
        "open" => {
            let Some(file) = path() else { return Reply::Failed("`open` needs the file's \"path\"".into()) };
            let named: Vec<NodeId> = match request.get("nodes") {
                Some(Value::Array(ids)) => ids.iter().filter_map(|v| v.as_index()).map(|i| NodeId(i as u64)).collect(),
                _ => app.project.selection.nodes().collect(),
            };
            let targets = match named.iter().find(|n| app.project.document().tree.get(**n).is_none()) {
                Some(_) => named,
                None => tequila_scene::apply::parts_of(app.project.document(), named),
            };
            let graph = request.get("graph").and_then(|v| v.as_str()).map(str::to_string);
            let mut renders = std::mem::take(&mut app.substance);
            let opened = crate::substance::open(&mut app.project, &mut renders, &file, targets, graph.as_deref());
            app.substance = renders;
            match opened {
                Ok(opened) => {
                    let mut out = Object::new();
                    out.set(
                        "materials",
                        Value::Array(
                            opened
                                .materials
                                .iter()
                                .map(|(key, name)| {
                                    let mut entry = Object::new();
                                    entry.set("id", key.0 as f64).set("name", name.clone());
                                    entry.build()
                                })
                                .collect(),
                        ),
                    )
                    .set("assigned_to", opened.assigned.len() as f64)
                    .set("maps", Value::Array(opened.maps.iter().map(|m| Value::String(m.to_string())).collect()))
                    .set("can_render", opened.can_render)
                    .set("status", crate::substance::status(&opened));
                    app.project.status = crate::substance::status(&opened);
                    Reply::Value(out.build())
                }
                Err(error) => Reply::Failed(error),
            }
        }
        "set" => {
            let key = match material(app) {
                Ok(key) => key,
                Err(e) => return Reply::Failed(e),
            };
            let mut link = app.project.document().materials.get(key).and_then(|d| d.substance.as_deref()).cloned().expect("checked above");
            let described = match app.substance.describe(&link.file) {
                Ok(described) => described,
                Err(error) => return Reply::Failed(format!("its settings cannot be read, so they cannot be checked: {error}")),
            };
            let Some(graph) = described.graph(Some(&link.graph)).cloned() else {
                return Reply::Failed(format!("{} has no graph {}", link.file.display(), link.graph));
            };
            if request.get("reset").and_then(|v| v.as_bool()).unwrap_or(false) {
                link.values = crate::substance::starting_values(&graph);
                link.images.clear();
            }
            if let Some(label) = request.get("preset").and_then(|v| v.as_str()) {
                let Some(preset) = graph.presets.iter().find(|p| p.label.eq_ignore_ascii_case(label)) else {
                    let known: Vec<&str> = graph.presets.iter().map(|p| p.label.as_str()).collect();
                    return Reply::Failed(format!("there is no preset `{label}`; the presets are {}", known.join(", ")));
                };
                link.values.extend(preset.values_for(&graph));
            }
            match shared::values(request, &graph) {
                Ok(values) => link.values.extend(values),
                Err(e) => return Reply::Failed(e),
            }
            if let Some(pixels) = request.get("output_size").and_then(|v| v.as_f64()) {
                match shared::output_size(pixels) {
                    Ok(size) => {
                        link.values.insert("$outputsize".into(), size);
                    }
                    Err(e) => return Reply::Failed(e),
                }
            }
            if let Some(seed) = request.get("seed").and_then(|v| v.as_f64()) {
                link.values.insert("$randomseed".into(), format!("{}", seed.round() as i64));
            }
            if let Some(Value::Object(images)) = request.get("images") {
                for (id, file) in images {
                    match file.as_str().filter(|s| !s.is_empty()) {
                        Some(file) => {
                            link.images.insert(id.clone(), std::path::PathBuf::from(file));
                        }
                        None => {
                            link.images.remove(id);
                        }
                    }
                }
            }
            if let Err(error) = app.project.apply(tequila_scene::Command::SetSubstance { material: key, substance: Some(Box::new(link)) }) {
                return Reply::Failed(error.to_string());
            }
            app.project.end_interaction();
            let mut renders = std::mem::take(&mut app.substance);
            renders.poll(&mut app.project);
            app.substance = renders;
            Reply::Value(state_of(app, key))
        }
        "status" => match request.get("material") {
            Some(_) => match material(app) {
                Ok(key) => Reply::Value(state_of(app, key)),
                Err(e) => Reply::Failed(e),
            },
            None => {
                let keys: Vec<_> = app.project.document().materials.iter().filter(|(_, d)| d.substance.is_some()).map(|(k, _)| k).collect();
                let mut out = Object::new();
                out.set("materials", Value::Array(keys.into_iter().map(|k| state_of(app, k)).collect()))
                    .set("tools", shared::tools(&app.substance.tools));
                Reply::Value(out.build())
            }
        },
        "wait" => {
            // Blocks the window while it waits, as `render` does: for a script
            // that wants its maps before it renders.
            let limit = request.get("timeout").and_then(|v| v.as_f64()).unwrap_or(120.0).clamp(0.0, 600.0);
            let mut renders = std::mem::take(&mut app.substance);
            let said = renders.wait(&mut app.project, std::time::Duration::from_secs_f64(limit));
            let busy = renders.busy();
            app.substance = renders;
            let keys: Vec<_> = app.project.document().materials.iter().filter(|(_, d)| d.substance.is_some()).map(|(k, _)| k).collect();
            let mut out = Object::new();
            out.set("finished", !busy)
                .set("said", Value::Array(said.into_iter().map(Value::String).collect()))
                .set("materials", Value::Array(keys.into_iter().map(|k| state_of(app, k)).collect()));
            Reply::Value(out.build())
        }
        other => Reply::Failed(format!("`{other}` is not a substance action")),
    }
}

fn texture_set(app: &mut TequilaApp, path: &str, nodes: &[u64]) -> Reply {
    let named: Vec<NodeId> = if nodes.is_empty() {
        app.project.selection.nodes().collect()
    } else {
        nodes.iter().map(|&n| NodeId(n)).collect()
    };
    // A node that is not there is still reported by the load; a group
    // stands for its parts.
    let targets = match named.iter().find(|n| app.project.document().tree.get(**n).is_none()) {
        Some(_) => named,
        None => tequila_scene::apply::parts_of(app.project.document(), named),
    };
    let loaded = match crate::texture_pack::load(&mut app.project, std::path::Path::new(path), targets) {
        Ok(loaded) => loaded,
        Err(error) => return Reply::Failed(error),
    };
    let report = &loaded.report;
    let materials = report
        .materials
        .iter()
        .zip(&report.maps)
        .map(|((key, name), maps)| {
            let mut entry = Object::new();
            entry.set("id", key.0 as f64).set("name", name.clone()).set(
                "maps",
                Value::Array(
                    maps.iter()
                        .map(|(slot, file)| {
                            let mut map = Object::new();
                            map.set("slot", slot.label()).set("file", file.clone());
                            map.build()
                        })
                        .collect(),
                ),
            );
            entry.build()
        })
        .collect();
    let mut out = Object::new();
    out.set("materials", Value::Array(materials))
        .set("assigned_to", loaded.assigned.len() as f64)
        .set("notes", Value::Array(report.notes.iter().map(|n| Value::String(n.clone())).collect()));
    Reply::Value(out.build())
}

/// Read a model and put it in the document.
///
/// The importer produces a `scene.import` command and this applies it through
/// the bus like any other, so a scripted import is undoable, journalled, and
/// indistinguishable from one done through the File menu.
/// A script's `up`, read: none for the setting's.
fn up_axis(key: Option<&str>) -> Result<Option<tequila_import::UpAxis>, Reply> {
    match key {
        None => Ok(None),
        Some(key) => tequila_import::UpAxis::from_key(key)
            .map(Some)
            .ok_or_else(|| Reply::Failed(format!("`up` is file, y, z, x, -y, -z or -x, not {key:?}"))),
    }
}

/// What a script asked to be done with a file's own lighting: "blender",
/// "tequila", or "ask" as the person would be; nothing, the setting.
fn lighting_choice(key: Option<&str>) -> Result<Option<crate::import_settings::BlenderLights>, Reply> {
    match key {
        None => Ok(None),
        Some(key) => crate::import_settings::BlenderLights::from_key(key)
            .map(Some)
            .ok_or_else(|| Reply::Failed(format!("`lighting` is blender, tequila or ask, not {key:?}"))),
    }
}

fn import(app: &mut TequilaApp, path: &str, parent: Option<u64>, up: Option<tequila_import::UpAxis>, lighting: Option<crate::import_settings::BlenderLights>) -> Reply {
    let path = std::path::PathBuf::from(path);
    if !path.is_file() {
        return Reply::Failed(format!("{} is not a file", path.display()));
    }
    let model = match tequila_import::read_file(&path) {
        Ok(model) => model,
        Err(error) => return Reply::Failed(error.to_string()),
    };
    finish_import(app, &path, parent.map(NodeId), model, up, lighting)
}

/// Put a model read from `path` into the scene, under `parent`, and say what
/// came in.
fn finish_import(app: &mut TequilaApp, path: &std::path::Path, parent: Option<NodeId>, model: tequila_import::ReadModel, up: Option<tequila_import::UpAxis>, lighting: Option<crate::import_settings::BlenderLights>) -> Reply {
    // As the File menu imports: the CAD file's bytes kept, so the model
    // divides again without its file, and a guessed unit applied in the
    // same undo step.
    // A model imported into the untouched starter scene takes the starter
    // sphere's place, in one undo step, as the File menu's does.
    let starter = if parent.is_none() { app.untouched_starter() } else { None };
    if let Some(demo) = &starter {
        app.project.begin_group();
        let _ = app.project.apply(tequila_scene::Command::DeleteNodes { nodes: demo.clone() });
    }
    let before = app.node_ids();
    app.project.import_up_override = up;
    let imported = app.project.import_read_under(model, parent);
    app.project.import_up_override = None;
    if starter.is_some() {
        if imported.is_ok() {
            app.project.end_group();
        } else {
            app.project.abandon_group();
        }
    }
    let report = match imported {
        Ok((report, _)) => report,
        Err(error) => return Reply::Failed(error),
    };
    app.plugin_imported(path, &before);
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let lit = app.file_lighting(&name, &report, lighting);

    let mut out = Object::new();
    // What was done with a file's own lighting - a Blender scene's lights
    // and world - and how many lights it had.
    if let Some(lit) = lit {
        let lights = report.setup.as_ref().and_then(|s| s.lighting.as_ref()).map_or(0, |l| l.lights.len());
        out.set("lighting", lit).set("lights", lights as f64);
    }
    out.set("path", path.display().to_string())
        .set("nodes", report.nodes as f64)
        .set("meshes", report.meshes_kept as f64)
        .set("triangles", report.triangles as f64)
        .set("textures", report.textures as f64)
        // Which unit the geometry was taken as, and whether that was read
        // from the file or guessed from its size. A model that came in at a
        // thousand times its intended scale is the most common import
        // surprise there is, and this is where a script can notice.
        .set("unit", format!("{:?}", report.source_unit))
        .set("unit_was_guessed", report.unit_was_guessed);
    // The warnings are the whole value of an import report. A script that
    // cannot see "this file wanted a texture I could not read" will ship the
    // render anyway.
    out.set(
        "warnings",
        Value::Array(
            report
                .warnings
                .iter()
                .map(|w| Value::String(w.clone()))
                .collect(),
        ),
    );
    Reply::Value(out.build())
}

/// Write the project out.
fn save(app: &mut TequilaApp, path: Option<&str>) -> Reply {
    let target = match path {
        Some(path) => std::path::PathBuf::from(path),
        None => match app.project.path.clone() {
            Some(path) => path,
            None => {
                return Reply::Failed(
                    "this project has never been saved, so a path is needed".into(),
                )
            }
        },
    };
    match app.project.save(&target) {
        Ok(()) => {
            let mut out = Object::new();
            out.set("path", absolute(&target));
            Reply::Value(out.build())
        }
        Err(error) => Reply::Failed(error.to_string()),
    }
}

/// A path a client can actually find again.
///
/// A relative path in a request is resolved against the *application's*
/// working directory, which is rarely the client's — so a reply that echoed
/// what it was given would send the caller looking in the wrong place. Asking
/// where the file really went costs nothing and removes a whole class of
/// "it said it worked and there is nothing there".
fn absolute(path: &std::path::Path) -> String {
    std::path::absolute(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .display()
        .to_string()
}

/// Render the document as it stands, to a file.
///
/// Synchronous, and it blocks the frame loop for as long as it takes. That is
/// the right trade for a scripted render: the client asked for a finished
/// picture and has nothing to do until it exists, and a progress protocol for
/// an operation nobody is watching would be machinery for its own sake.
/// A wireframe of the view to a PNG, as Render wireframe draws one: the
/// document's Wireframe settings, at the size asked for.
fn wireframe_to_file(app: &mut TequilaApp, path: &str, width: usize, height: usize) -> Result<Value, String> {
    if !(1..=16384).contains(&width) || !(1..=16384).contains(&height) {
        return Err("width and height must be between 1 and 16384 pixels".into());
    }
    let started = std::time::Instant::now();
    let settings = tequila_scene::render::RenderSettings { width, height, ..app.project.document().render.clone() };
    let scene = app.project.scene();
    let output = crate::batch::wireframe_output(&scene, &app.camera.camera, &settings)?;
    output
        .write(std::path::Path::new(path), tequila_format::output::ImageFormat::Png(tequila_format::psd::Depth::Eight))
        .map_err(|e| e.to_string())?;
    let mut out = Object::new();
    out.set("path", absolute(std::path::Path::new(path)))
        .set("width", width as f64)
        .set("height", height as f64)
        .set("wireframe", true)
        .set("edges", settings.wireframe.edges.key())
        .set("seconds", started.elapsed().as_secs_f64());
    Ok(out.build())
}

fn render_to_file(
    app: &mut TequilaApp,
    path: &str,
    width: usize,
    height: usize,
    samples: u32,
) -> Result<Value, String> {
    use tequila_render_core::framebuffer::Framebuffer;
    use tequila_render_core::scheduler::ProgressiveSchedule;
    use tequila_render_cpu::{render_pass, Device, EmbreeIntersector, RenderContext};

    // This render runs on the window's own thread and holds a full-float
    // framebuffer, so it is bounded: 40000 by 40000 asked for over a hundred
    // gigabytes and took the application down, and a billion samples froze
    // it for hours. `queue` is the way to render big or long.
    if !(1..=16384).contains(&width) || !(1..=16384).contains(&height) {
        return Err("width and height must be between 1 and 16384 pixels".into());
    }
    if width * height > 40_000_000 {
        return Err(format!("{width} × {height} is more than 40 megapixels; use `queue` for a render that big"));
    }
    if !(1..=16_384).contains(&samples) {
        return Err("samples must be between 1 and 16384; use `queue` for more".into());
    }
    let device = Device::shared().map_err(|e| e.to_string())?;
    let scene = app.project.scene();
    let intersector =
        EmbreeIntersector::build(&device, (*scene).clone()).map_err(|e| e.to_string())?;

    let mut framebuffer = Framebuffer::new(width, height);
    let settings = &app.project.document().render;
    let context = RenderContext {
        camera: app.camera.camera,
        config: app.project.integrator_config(),
        reject_fireflies: settings.reject_fireflies,
        clamp_indirect: settings.clamp_indirect,
        clamp_direct: settings.clamp_direct,
        ..RenderContext::default()
    };
    let mut schedule = ProgressiveSchedule::default();
    schedule.update(60_000);
    let started = std::time::Instant::now();
    render_pass(
        &intersector,
        &mut framebuffer,
        &context,
        &schedule,
        samples,
    );

    // Scripted exports use the same output-quality settings as queued renders.
    // Filter a copy, leaving the accumulation and its guides untouched.
    // An image with alpha carries its foreground alone; see `Pixel::mean_foreground`.
    let foreground = settings.alpha_mode.transparent_background();
    let silhouette = settings.alpha_mode == tequila_scene::render::AlphaMode::Silhouette;
    let denoised = if settings.denoise {
        let buffers = framebuffer.to_denoiser_buffers_with(foreground);
        Some(tequila_denoise::Denoiser::shared()
            .map_err(|e| format!("Could not initialize the requested denoiser: {e}"))?
            .denoise(width, height, &buffers.color, &buffers.albedo, &buffers.normal,
                tequila_denoise::DenoiseSettings {
                    quality: tequila_denoise::Quality::High,
                    strength: settings.denoise_strength,
                    prefilter_guides: tequila_denoise::prefilter_guides(settings.prefilter_guides, samples),
                })
            .map_err(|e| format!("Denoising failed: {e}"))?)
    } else { None };

    let mut color = Vec::with_capacity(width * height);
    let mut alpha = Vec::with_capacity(width * height);
    for y in 0..height {
        for x in 0..width {
            color.push(match &denoised {
                Some(image) => {
                    let i = (y * width + x) * 3;
                    tequila_core::spectrum::Spectrum::from_rendering_rgb(Vec3 {
                        x: image.data[i], y: image.data[i + 1], z: image.data[i + 2],
                    })
                }
                None if foreground => framebuffer.pixel(x, y).mean_foreground(),
                None => framebuffer.pixel(x, y).mean(),
            });
            alpha.push(framebuffer.pixel(x, y).alpha());
        }
    }

    let (color, alpha) = if silhouette {
        tequila_render_cpu::Silhouette::trace(&intersector, &context.camera, width, height, 24, context.scene_seed).cut(&color)
    } else {
        (color, alpha)
    };

    // The document's own look, not a neutral one: a script checking a material
    // should see what the person looking at the viewport sees.
    let style = app.project.document().image_style;
    let display = app.project.display_pipeline();
    let output = tequila_format::output::RenderOutput {
        width,
        height,
        color,
        alpha,
        layers: Vec::new(),
        style,
        display,
        // The document's choice, as a render from the Render window makes.
        alpha_mode: crate::batch::output_alpha(&app.project.document().render),
    };
    output
        .write(
            std::path::Path::new(path),
            tequila_format::output::ImageFormat::Png(tequila_format::psd::Depth::Eight),
        )
        .map_err(|e| e.to_string())?;

    let mut out = Object::new();
    out.set("path", absolute(std::path::Path::new(path)))
        .set("width", width as f64)
        .set("height", height as f64)
        .set("samples", samples as f64)
        .set("denoised", denoised.is_some())
        .set("seconds", started.elapsed().as_secs_f64());
    Ok(out.build())
}

impl TequilaApp {
    /// Hand over the window as a PNG, once egui has one to give.
    ///
    /// The capture is an event rather than a return value, so this runs on
    /// every frame and does its work on whichever frame the image turns up.
    /// The client is already waiting on the file rather than on the reply,
    /// which is what the `pending` in that reply was telling it.
    pub(crate) fn serve_screenshot(&mut self, ctx: &egui::Context) {
        let Some(path) = self.pending_screenshot.clone() else {
            self.screenshot_requested = false;
            return;
        };
        // Frames until it is in: the window draws only when asked.
        ctx.request_repaint();
        // A window of its own is captured as it draws itself.
        if self.screenshot_window.is_some() {
            self.settle_window_capture();
            return;
        }
        // Asked to wait for the picture: not taken until the viewport shows
        // the scene as it now stands, clearly, or the time given is up.
        if let Some((asked, seconds)) = self.screenshot_settle {
            if !self.picture_settled(asked.elapsed()) && asked.elapsed().as_secs_f32() < seconds {
                return;
            }
            self.screenshot_settle = None;
        }
        let image = ctx.input(|input| {
            input.events.iter().find_map(|event| match event {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        match image {
            Some(image) => {
                self.pending_screenshot = None;
                self.screenshot_requested = false;
                // Just the viewport when asked: what a script inspecting a
                // material wants to see is the picture, not the panels.
                let image = if std::mem::take(&mut self.screenshot_viewport)
                    && self.viewport_rect.is_positive()
                {
                    std::sync::Arc::new(image.region(&self.viewport_rect, Some(ctx.pixels_per_point())))
                } else {
                    image
                };
                if let Err(error) = write_png(&path, &image) {
                    self.project.status =
                        format!("The screenshot could not be written: {error}");
                }
            }
            None => {
                // A minimized window has no pixels to read back: egui would
                // read a framebuffer zero pixels wide, and that panics. So
                // the screenshot waits for the window to be restored.
                let minimized = ctx.input(|i| i.viewport().minimized.unwrap_or(false) || !i.screen_rect().is_positive());
                if minimized {
                    self.project.status = "A screenshot is waiting for Tequila's window to be restored".into();
                } else if !self.screenshot_requested {
                    self.screenshot_requested = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot);
                }
            }
        }
    }
}

impl TequilaApp {
    /// Whether the viewport's picture is fit to judge a look by, `waited`
    /// after it was asked about ([`picture_settled`]).
    pub(crate) fn picture_settled(&self, waited: std::time::Duration) -> bool {
        picture_settled(self.shading, &self.image, self.orchestrator.latest_asked(), waited)
    }

    /// Finish with a capture of one of the windows once it is written, or
    /// once its window has closed and it never will be.
    pub(crate) fn settle_window_capture(&mut self) {
        let Some(kind) = self.screenshot_window else { return };
        let finished = match crate::windows::capture_done() {
            Some(result) => Some(result),
            None if !self.window_open(kind) => {
                crate::windows::cancel_capture();
                Some(Err(format!("the {} window closed first", kind.key())))
            }
            None => None,
        };
        if let Some(result) = finished {
            self.pending_screenshot = None;
            self.screenshot_window = None;
            if let Err(error) = result {
                self.project.status = format!("The screenshot could not be written: {error}");
            }
        }
    }
}

/// Whether a picture is fit to judge a look by: `wanted` is the view asked
/// for, `image` what the viewport shows, `asked` when the newest request
/// for a picture was made, and `waited` how long ago this was first asked.
///
/// A change restarts the Rendered view, which goes on showing the picture
/// from before for a moment - of another view altogether, if the view was
/// just switched - and then a dark, grainy one that clears. So a picture is
/// settled when it is of the Rendered view, answers the newest request, and
/// has enough samples for how it is shown: fewer when it is denoised. The
/// quick views are drawn whole each frame and settle in a moment.
pub(crate) fn picture_settled(wanted: crate::orchestrator::Shading, image: &crate::orchestrator::DisplayImage, asked: Option<std::time::Instant>, waited: std::time::Duration) -> bool {
    use crate::orchestrator::Shading;
    /// A request that restarts nothing (the same scene, asked again another
    /// way) leaves the picture's stamp behind it. After this long the
    /// picture shown is taken to answer it.
    const GRACE: std::time::Duration = std::time::Duration::from_secs(5);
    if wanted != Shading::Rendered {
        return waited >= std::time::Duration::from_millis(150);
    }
    if image.shading != Shading::Rendered {
        return false;
    }
    let newest = match (image.asked, asked) {
        (Some(shown), Some(asked)) => shown >= asked || asked.elapsed() >= GRACE,
        _ => false,
    };
    let enough = if image.denoised { 16 } else { 64 };
    newest && (image.samples >= enough || image.converged_fraction >= 0.95)
}

pub(crate) fn write_png(path: &std::path::Path, image: &egui::ColorImage) -> Result<(), String> {
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut encoder = png::Encoder::new(file, image.width() as u32, image.height() as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    let bytes: Vec<u8> = image
        .pixels
        .iter()
        .flat_map(|pixel| pixel.to_array())
        .collect();
    writer.write_image_data(&bytes).map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())
}

#[cfg(test)]
mod scripting_tests {
    use super::*;

    #[test]
    fn discovery_examples_and_material_definitions_are_machine_readable() {
        let api = tequila_scripting::document::api(OPERATIONS, QUERIES, LIMITS);
        let wire = tequila_format::json_write::to_string(&api);
        assert!(tequila_format::json::parse(wire.as_bytes()).is_ok());
        assert!(!api.get("material_parameters").unwrap().as_array().is_empty());
        for example in api.get("examples").unwrap().as_array() {
            tequila_scripting::protocol::parse_request(&tequila_format::json_write::to_string(example.get("request").unwrap())).unwrap();
        }
        let doc = tequila_scene::demo::demo_document(tequila_scene::demo::DemoMaterial::Plastic, 0.3);
        let description = tequila_format::scene_description(&doc);
        let parsed = tequila_format::json::parse(description.as_bytes()).unwrap();
        for key in ["tree", "units", "environment", "lighting", "cameras", "render"] { assert!(parsed.get(key).is_some()); }
        let result = materials(&doc);
        for material in result.get("materials").unwrap().as_array() {
            assert!(material.get("definition").unwrap().get("graph").is_some() || material.get("definition").unwrap().get("base_color").is_some());
        }
    }
}

/// The handler, end to end: real requests, parsed by the real parser, answered
/// by the real handler, on a real application — built without a journal,
/// a socket or a window, so nothing here touches the machine it runs on.
#[cfg(test)]
mod handler_tests {
    use super::*;
    use crate::scripting_tab::Outcome;
    use tequila_scripting::protocol::parse_request;

    fn ask(app: &mut TequilaApp, line: &str) -> Reply {
        let request = parse_request(line).unwrap_or_else(|e| panic!("{line}: {e}"));
        handle(app, &request)
    }

    /// An import a script asks for over the channel is read on another
    /// thread and answered on a later frame, the window drawing meanwhile;
    /// the client gets the import's report, and the parts are in the scene.
    /// Read on the window's thread, it stood still for the whole read: 22 s
    /// for a 79 MB STEP assembly. Driven here over a real socket, the frames
    /// standing in for the window's.
    #[test]
    fn a_scripted_import_is_read_while_the_window_draws() {
        use std::io::{BufRead, Write};
        let mut app = TequilaApp::for_tests();
        let folder = std::env::temp_dir().join(format!("tequila-scripted-import-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let open = tequila_scripting::server::Channel::start_at(&folder.join("channel.json")).expect("a channel");
        let record = tequila_format::json::parse(&std::fs::read(folder.join("channel.json")).unwrap()).unwrap();
        let port = record.get("port").and_then(Value::as_f64).unwrap() as u16;
        let token = record.get("token").and_then(Value::as_str).unwrap().to_string();
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../crates/tequila-import/tests/data/two_bodies.step").replace('\\', "/");
        let client = std::thread::spawn(move || {
            let mut stream = std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)).expect("connects");
            writeln!(stream, r#"{{"id":5,"token":"{token}","op":"import","path":"{path}"}}"#).unwrap();
            stream.flush().unwrap();
            let mut line = String::new();
            std::io::BufReader::new(stream).read_line(&mut line).expect("an answer");
            line
        });
        let ctx = egui::Context::default();
        let (mut frames, mut asked) = (0, false);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !client.is_finished() {
            assert!(std::time::Instant::now() < deadline, "the import was never answered");
            open.drain_with_responders(|arrived, responder| match arrived {
                tequila_scripting::server::Arrived::Request(request) => match &request.operation {
                    Operation::Import { path, parent, .. } => {
                        asked = true;
                        begin_import(&mut app, request, path, *parent, responder, &ctx);
                    }
                    _ => responder.answer(&handle(&mut app, request)),
                },
                tequila_scripting::server::Arrived::Own(_) => responder.answer(&Reply::Done),
            });
            poll_imports(&mut app);
            if asked {
                frames += 1;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let line = client.join().unwrap();
        let reply = tequila_format::json::parse(line.trim().as_bytes()).unwrap();
        assert_eq!(reply.get("ok").and_then(Value::as_bool), Some(true), "{line}");
        assert!(reply.get("result").and_then(|r| r.get("nodes")).and_then(Value::as_f64).unwrap_or(0.0) > 0.0, "{line}");
        assert!(frames > 1, "answered on the frame it was asked, so read on the window's thread");
        let parts = app.project.document().tree.iter().filter(|n| matches!(n.kind, tequila_scene::NodeKind::Part { .. })).count();
        assert!(parts >= 2, "the two bodies are not in the scene ({parts} parts)");
        assert!(app.script_imports.is_empty());
        drop(open);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[track_caller]
    fn value(app: &mut TequilaApp, line: &str) -> Value {
        match ask(app, line) {
            Reply::Value(value) => value,
            Reply::Done => Value::Null,
            Reply::Failed(message) => panic!("{line} failed: {message}"),
        }
    }

    #[track_caller]
    fn failure(app: &mut TequilaApp, line: &str) -> String {
        match ask(app, line) {
            Reply::Failed(message) => message,
            other => panic!("{line} should have failed, got {other:?}"),
        }
    }

    /// Two node ids from the demo document. Any nodes: renaming is what the
    /// tests do with them, and a group renames like a part.
    fn two_parts(app: &mut TequilaApp) -> (u64, u64) {
        let nodes = value(app, r#"{"op":"query","what":"nodes"}"#);
        let ids: Vec<u64> = nodes
            .get("nodes")
            .unwrap()
            .as_array()
            .iter()
            .map(|n| n.get("id").unwrap().as_f64().unwrap() as u64)
            .collect();
        assert!(ids.len() >= 2, "the demo scene has at least two nodes: {ids:?}");
        (ids[0], ids[1])
    }

    fn name_of(app: &TequilaApp, id: u64) -> String {
        app.project.document().tree.get(NodeId(id)).unwrap().name.clone()
    }

    fn rename(id: u64, name: &str) -> String {
        format!(r#"{{"op":"apply","command":{{"command":"scene.rename","node":{id},"name":"{name}"}}}}"#)
    }

    /// A script opens Preferences at a page or a search, and reads and
    /// changes settings through `preferences`.
    #[test]
    fn a_script_opens_preferences_and_changes_a_setting() {
        let mut app = TequilaApp::for_tests();
        let state = value(&mut app, r#"{"op":"ui","preferences_page":"navigation"}"#);
        assert_eq!(state.get("preferences").and_then(Value::as_bool), Some(true));
        assert_eq!(state.get("preferences_page").and_then(Value::as_str), Some("navigation"));
        assert!(failure(&mut app, r#"{"op":"ui","preferences_page":"cellar"}"#).contains("general, interface, viewport"));
        value(&mut app, r#"{"op":"ui","preferences_search":"zoom"}"#);
        assert_eq!(app.preferences.search, "zoom");
        value(&mut app, r#"{"op":"ui","preferences":false}"#);
        assert!(!app.preferences.open);

        let reply = value(&mut app, r#"{"op":"preferences","set":{"navigation.zoom_speed":2,"viewport.statistics":true}}"#);
        assert!(reply.get("settings").is_some_and(|s| s.as_array().len() == crate::preferences::SETTINGS.len()));
        assert_eq!(app.prefs.zoom_speed, 2.0);
        assert!(app.show_hud);
        assert!(failure(&mut app, r#"{"op":"preferences","set":{"navigation.zoom_speed":"fast"}}"#).contains("a number"));
        value(&mut app, r#"{"op":"preferences","reset":"all"}"#);
        assert_eq!(app.prefs, crate::preferences::Prefs::default());
    }

    /// A script adds a shape of the size it wants in one request and one
    /// undo step. There was no such request: an assistant asked for a
    /// pedestal imported a stand-in and reshaped it, in four tries.
    #[test]
    fn a_script_adds_a_shape_of_a_size_as_one_step() {
        let mut app = TequilaApp::for_tests();
        let before = app.project.document().tree.iter().count();
        let added = value(&mut app, r#"{"op":"add_shape","shape":"cylinder","width":0.3,"height":0.15}"#);
        let id = NodeId(added.get("node").and_then(Value::as_f64).expect("the new part's id") as u64);
        let size = added.get("size").expect("its sizes");
        let near = |key: &str, wanted: f64| size.get(key).and_then(Value::as_f64).is_some_and(|got| (got - wanted).abs() < 1e-6);
        assert!(near("width", 0.3) && near("height", 0.15), "{size:?}");
        assert!(size.get("depth").is_none() && size.get("radius").is_none(), "a cylinder has no depth: {size:?}");
        {
            let document = app.project.document();
            let part = document.tree.get(id).expect("the part is in the scene");
            assert!(part.visible, "added hidden");
            let mesh = part.mesh().expect("a part with a mesh");
            let bounds = document.geometry.get(mesh).expect("the mesh was built").bounds();
            assert!((bounds.max.x - bounds.min.x - 0.3).abs() < 1e-3 && (bounds.max.y - bounds.min.y - 0.15).abs() < 1e-3, "built at another size: {bounds:?}");
        }
        // The shape and its size are one step.
        app.project.undo();
        assert_eq!(app.project.document().tree.iter().count(), before, "undo left something of the shape behind");

        // Without sizes it comes at the size Add › Shape gives it; in a
        // batch it is part of the batch's step.
        let plain = value(&mut app, r#"{"op":"add_shape","shape":"sphere"}"#);
        assert!(plain.get("size").and_then(|s| s.get("width")).and_then(Value::as_f64).unwrap() > 0.0);
        let count = app.project.document().tree.iter().count();
        value(&mut app, r#"{"op":"batch","ops":[{"op":"add_shape","shape":"cube","width":0.2},{"op":"add_shape","shape":"plane"}]}"#);
        assert_eq!(app.project.document().tree.iter().count(), count + 2);
        app.project.undo();
        assert_eq!(app.project.document().tree.iter().count(), count, "a batch of two shapes was more than one step");
    }

    /// A part reshaped by a script is built under a mesh of its own. The
    /// viewport keeps what it built for a mesh by its key, so a new shape
    /// under the old key read back right and went on being drawn as the
    /// old one.
    #[test]
    fn a_reshaped_part_is_given_a_mesh_of_its_own() {
        let mut app = TequilaApp::for_tests();
        let added = value(&mut app, r#"{"op":"add_shape","shape":"cube"}"#);
        let id = added.get("node").and_then(Value::as_f64).unwrap() as u64;
        let mesh_of = |app: &TequilaApp| app.project.document().tree.get(NodeId(id)).and_then(|part| part.mesh()).expect("a mesh");
        let first = mesh_of(&app);

        // Naming no mesh.
        value(&mut app, &format!(r#"{{"op":"apply","command":{{"command":"scene.set_shape","node":{id},"shape":{{"shape":"cylinder","width":0.3,"height":0.15}}}}}}"#));
        let second = mesh_of(&app);
        assert_ne!(second, first, "reshaped under the mesh it had");
        let document = app.project.document();
        let bounds = document.geometry.get(second).expect("the new mesh was built").bounds();
        assert!((bounds.max.y - bounds.min.y - 0.15).abs() < 1e-3, "{bounds:?}");
        assert_eq!(document.tree.get(NodeId(id)).and_then(|part| part.shape).map(|spec| spec.shape.key()), Some("cylinder"));

        // Naming the mesh it has, as a script that read the part would.
        value(&mut app, &format!(r#"{{"op":"apply","command":{{"command":"scene.set_shape","node":{id},"mesh":{},"shape":{{"shape":"cylinder","width":0.3,"height":0.4}}}}}}"#, second.0));
        let third = mesh_of(&app);
        assert!(third != second && third != first, "reshaped under a mesh in use");
    }

    /// The jobs the window alone could do, over the channel: a material's
    /// graph changed a node at a time, each a step to undo; a part's layout
    /// read island by island; a model subdivided, and its numbers read in
    /// another unit.
    #[test]
    fn a_script_edits_a_graph_reads_a_layout_and_improves_a_model() {
        let mut app = TequilaApp::for_tests();
        let materials = value(&mut app, r#"{"op":"query","what":"materials"}"#);
        let material = materials.get("materials").unwrap().as_array()[0].get("id").and_then(Value::as_index).unwrap();
        let depth = app.project.bus().depth();
        let added = value(&mut app, &format!(r#"{{"op":"graph","action":"add","material":{material},"node":"noise_texture","inputs":{{"Scale":80}}}}"#));
        let noise = added.get("added").and_then(Value::as_index).unwrap();
        let wired = value(&mut app, &format!(r#"{{"op":"graph","action":"connect","material":{material},"from":{noise},"output":"Fac","input":"specular_roughness"}}"#));
        assert_eq!(wired.get("connected").and_then(Value::as_str), Some(format!("{noise}.Fac > surface.specular_roughness").as_str()));
        assert_eq!(app.project.bus().depth(), depth + 2, "each edit is a step of its own");
        let read = value(&mut app, &format!(r#"{{"op":"graph","action":"read","material":{material}}}"#));
        assert_eq!(read.get("driven").unwrap().as_array()[0].as_str(), Some("specular_roughness"));
        value(&mut app, r#"{"op":"undo"}"#);
        let read = value(&mut app, &format!(r#"{{"op":"graph","action":"read","material":{material}}}"#));
        assert!(read.get("driven").unwrap().as_array().is_empty(), "one undo took the wire off and left the node");
        assert_eq!(read.get("count").and_then(Value::as_index), Some(1));
        // In a batch they are the batch's one step, and a wrong one takes
        // the others back with it.
        let message = failure(&mut app, &format!(r#"{{"op":"batch","ops":[{{"op":"graph","action":"add","material":{material},"node":"gradient"}},{{"op":"graph","action":"remove","material":{material},"node":99}}]}}"#));
        assert!(message.contains("no node 99") && message.contains("taken back"), "{message}");
        assert!(value(&mut app, r#"{"op":"graph","action":"catalogue","search":"leather"}"#).get("count").and_then(Value::as_index).unwrap() >= 1);

        let nodes = value(&mut app, r#"{"op":"query","what":"nodes"}"#);
        let part = nodes.get("nodes").unwrap().as_array().iter().find(|n| n.get("kind").and_then(Value::as_str) == Some("part")).and_then(|n| n.get("id")).and_then(Value::as_index).unwrap();
        value(&mut app, &format!(r#"{{"op":"apply","command":{{"command":"scene.unwrap_uvs","node":{part}}}}}"#));
        let layout = value(&mut app, &format!(r#"{{"op":"uv","node":{part}}}"#));
        let islands = layout.get("islands").and_then(Value::as_index).unwrap();
        assert!(islands >= 1 && layout.get("list").unwrap().as_array()[0].get("centre").is_some(), "{layout:?}");
        // A cut along every sharp edge of a ball finds none, and says so.
        assert!(failure(&mut app, &format!(r#"{{"op":"uv","action":"cut","node":{part},"sharper_than":80}}"#)).contains("nothing to cut"));

        let was = value(&mut app, &format!(r#"{{"op":"improve","node":{part}}}"#)).get("triangles_before").and_then(Value::as_index).unwrap();
        let finer = value(&mut app, &format!(r#"{{"op":"improve","node":{part},"subdivide":1}}"#));
        assert_eq!(finer.get("triangles_after").and_then(Value::as_index), Some(was * 4));
        value(&mut app, r#"{"op":"undo"}"#);
        let sized = value(&mut app, &format!(r#"{{"op":"model_units","node":{part},"unit":"cm"}}"#));
        assert!((sized.get("scaled_by").and_then(Value::as_f64).unwrap() - 0.01).abs() < 1e-9);
        value(&mut app, r#"{"op":"undo"}"#);
    }

    /// A script zooms the Render window's stage and says where it looks,
    /// as the toolbar does, and `query ui` reads it back; Pause is refused
    /// with nothing rendering to pause.
    #[test]
    fn a_script_zooms_the_render_window_and_pauses_only_a_render() {
        let mut app = TequilaApp::for_tests();
        let view = |app: &mut TequilaApp| value(app, r#"{"op":"query","what":"ui"}"#).get("render_view").cloned().expect("query ui says how the stage is");
        assert_eq!(view(&mut app).get("zoom").and_then(Value::as_str), Some("fit"));
        let zoomed = value(&mut app, r#"{"op":"ui","render_view":{"zoom":"200%","at":[0.25,0.75]}}"#);
        let stage = zoomed.get("render_view").unwrap();
        assert_eq!(stage.get("zoom").and_then(Value::as_f64), Some(2.0));
        assert_eq!(stage.get("at").unwrap().as_array().iter().filter_map(Value::as_f64).collect::<Vec<_>>(), [0.25, 0.75]);
        assert!(app.render_window.open, "zoomed, the window shows");
        value(&mut app, r#"{"op":"ui","render_view":{"zoom":"fit"}}"#);
        assert_eq!(view(&mut app).get("zoom").and_then(Value::as_str), Some("fit"));
        assert!(failure(&mut app, r#"{"op":"ui","render_view":{"pause":true}}"#).contains("nothing is rendering"));
        assert_eq!(view(&mut app).get("paused").and_then(Value::as_bool), Some(false));
    }

    /// A turntable's frames are queued over the channel, one job a frame,
    /// and a queue is emptied by one request: the job named, or all.
    #[test]
    fn a_script_queues_a_turntable_and_stops_what_is_waiting() {
        let mut app = TequilaApp::for_tests();
        let directory = std::env::temp_dir().join(format!("tequila-channel-frames-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        let folder = directory.display().to_string().replace('\\', "/");
        assert!(failure(&mut app, r#"{"op":"queue","frames":true}"#).contains("animation.set"));
        app.project
            .apply(tequila_scene::Command::SetAnimation { animation: Some(Box::new(tequila_scene::animation::Animation::turntable(4, 24.0, 360.0))) })
            .unwrap();
        let before = app.project.document().product_turn;
        let window = app.render_window.open;
        let queued = value(&mut app, &format!(r#"{{"op":"queue","frames":true,"folder":"{folder}","filename":"turn","width":64,"height":48,"samples":1}}"#));
        assert_eq!(queued.get("count").and_then(Value::as_index), Some(4), "{queued:?}");
        assert_eq!(queued.get("already_rendered").and_then(Value::as_index), Some(0));
        assert_eq!(app.project.document().product_turn, before, "queueing left the product turned");
        assert_eq!(app.render_window.open, window, "a script's request opened the Render window");
        let ids: Vec<u64> = queued.get("jobs").unwrap().as_array().iter().map(|id| id.as_f64().unwrap() as u64).collect();
        // Some of them, by their numbers.
        let some = value(&mut app, &format!(r#"{{"op":"queue","frames":true,"first":1,"last":2,"folder":"{folder}","filename":"turn","width":64,"height":48,"samples":1}}"#));
        assert_eq!(some.get("count").and_then(Value::as_index), Some(2));

        // One that is waiting is taken out; the rest stay.
        let waiting = |app: &TequilaApp| app.project.queue().jobs().iter().filter(|job| job.state == tequila_scene::render::JobState::Queued).count();
        let last = *ids.last().unwrap();
        let state = app.project.queue().get(last).map(|job| job.state);
        if state == Some(tequila_scene::render::JobState::Queued) {
            let had = waiting(&app);
            let stopped = value(&mut app, &format!(r#"{{"op":"stop","job":{last}}}"#));
            assert_eq!(stopped.get("removed").unwrap().as_array()[0].as_f64(), Some(last as f64));
            assert_eq!(waiting(&app), had - 1);
            assert!(app.project.queue().get(last).is_none());
        }
        assert!(failure(&mut app, r#"{"op":"stop","job":99999}"#).contains("no job 99999"));
        let all = value(&mut app, r#"{"op":"stop","all":true}"#);
        assert!(!all.get("removed").unwrap().as_array().is_empty());
        assert_eq!(waiting(&app), 0, "nothing is left waiting");
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// Preferences are read a page at a time, and a change answers with
    /// what changed: the whole list, which a script still gets by asking
    /// for nothing, is too long for an assistant to read.
    #[test]
    fn preferences_are_read_a_page_at_a_time() {
        let mut app = TequilaApp::for_tests();
        let length = |value: &Value| tequila_scripting::client::one_line(value).len();
        let whole = value(&mut app, r#"{"op":"preferences"}"#);
        assert!(whole.get("settings").is_some() && whole.get("shortcuts").is_some());
        let pages = value(&mut app, r#"{"op":"preferences","brief":true}"#);
        let listed = pages.get("pages").unwrap().as_array();
        assert!(listed.len() >= 8 && length(&pages) < 2_000, "{} characters", length(&pages));
        let mut counted = 0;
        for page in listed {
            let name = page.get("page").and_then(Value::as_str).unwrap();
            let one = value(&mut app, &format!(r#"{{"op":"preferences","brief":true,"page":"{name}"}}"#));
            assert!(length(&one) < 12_000, "page {name} is {} characters", length(&one));
            assert_eq!(one.get("count").and_then(Value::as_index), page.get("settings").and_then(Value::as_index), "{name}");
            counted += one.get("count").and_then(Value::as_index).unwrap();
        }
        assert_eq!(counted, whole.get("settings").unwrap().as_array().len() + whole.get("shortcuts").unwrap().as_array().len(), "every setting is on a page");
        let found = value(&mut app, r#"{"op":"preferences","brief":true,"search":"zoom speed"}"#);
        assert!(found.get("settings").unwrap().as_array().iter().any(|s| s.get("key").and_then(Value::as_str) == Some("navigation.zoom_speed")));
        let changed = value(&mut app, r#"{"op":"preferences","brief":true,"set":{"navigation.zoom_speed":2}}"#);
        assert!(length(&changed) < 300, "{changed:?}");
        let now = &changed.get("changed").unwrap().as_array()[0];
        assert_eq!((now.get("key").and_then(Value::as_str), now.get("value").and_then(Value::as_f64)), (Some("navigation.zoom_speed"), Some(2.0)));
        let reset = value(&mut app, r#"{"op":"preferences","brief":true,"reset":"navigation.zoom_speed"}"#);
        assert_eq!(reset.get("changed").unwrap().as_array().len(), 1);
        assert!(failure(&mut app, r#"{"op":"preferences","page":"colours"}"#).contains("`page` is one of"));
    }

    /// The library searched, a command looked up, and whether the picture
    /// has finished, each over the channel as an assistant asks them.
    #[test]
    fn a_script_searches_the_library_and_looks_up_a_command() {
        let mut app = TequilaApp::for_tests();
        let found = value(&mut app, r#"{"op":"library","action":"search","search":"aluminium spun"}"#);
        let names: Vec<&str> = found.get("presets").unwrap().as_array().iter().filter_map(|p| p.get("name").and_then(Value::as_str)).collect();
        assert!(names.contains(&"Aluminium Spun"), "{names:?}");
        let categories = value(&mut app, r#"{"op":"library","action":"search"}"#);
        assert!(categories.get("categories").is_some());

        let page = value(&mut app, r#"{"op":"help","command":"scene.set_shape"}"#);
        assert!(page.get("example").is_some() && page.get("mind").is_some());
        assert!(failure(&mut app, r#"{"op":"help","command":"scene.reshape"}"#).contains("scene.set_shape"));
        let api = value(&mut app, r#"{"op":"query","what":"api"}"#);
        let operations: Vec<&str> = api.get("operations").unwrap().as_array().iter().filter_map(Value::as_str).collect();
        assert!(operations.contains(&"add_shape") && operations.contains(&"help"), "{operations:?}");

        let state = value(&mut app, r#"{"op":"ui"}"#);
        assert!(state.get("picture_samples").is_some() && state.get("picture_settled").and_then(Value::as_bool).is_some());
    }

    /// A screenshot waits for the picture. Outside the Rendered view that
    /// is a moment. In it, the picture has to be of that view, answer the
    /// newest request, and have gathered enough to look at - fewer samples
    /// when it is denoised - or have mostly converged. The first try in a
    /// running copy called the Solid view's picture, still up a moment
    /// after the switch to Rendered, finished at 0 samples.
    #[test]
    fn a_screenshot_waits_for_the_picture_to_finish() {
        use crate::orchestrator::{DisplayImage, Shading};
        use std::time::{Duration, Instant};
        let second = Duration::from_secs(1);
        let asked = Instant::now();
        let quick = DisplayImage::default();
        assert!(!picture_settled(Shading::Fast, &quick, None, Duration::from_millis(50)));
        assert!(picture_settled(Shading::Fast, &quick, None, Duration::from_millis(200)));

        // Rendered asked for, the quick view's picture still up.
        assert!(!picture_settled(Shading::Rendered, &quick, Some(asked), Duration::from_secs(30)), "another view's picture passed for the Rendered one");

        let rendered = |samples: u32, denoised: bool, converged: f32, stamp: Instant| DisplayImage { shading: Shading::Rendered, samples, denoised, converged_fraction: converged, asked: Some(stamp), ..DisplayImage::default() };
        assert!(!picture_settled(Shading::Rendered, &rendered(8, false, 0.0, asked), Some(asked), second), "eight samples of a grainy picture passed for finished");
        assert!(picture_settled(Shading::Rendered, &rendered(64, false, 0.0, asked), Some(asked), second));
        assert!(!picture_settled(Shading::Rendered, &rendered(16, false, 0.0, asked), Some(asked), second));
        assert!(picture_settled(Shading::Rendered, &rendered(16, true, 0.0, asked), Some(asked), second));
        assert!(picture_settled(Shading::Rendered, &rendered(4, false, 0.97, asked), Some(asked), second));

        // A fine picture of the scene before the last change is not one of
        // the scene: it answers an older request.
        let before = asked - Duration::from_secs(2);
        assert!(!picture_settled(Shading::Rendered, &rendered(500, false, 1.0, before), Some(asked), second), "the picture from before the change passed for the new one");
        // Unless the request is old enough to have been one that restarted
        // nothing.
        let long_ago = asked - Duration::from_secs(30);
        assert!(picture_settled(Shading::Rendered, &rendered(500, false, 1.0, long_ago - second), Some(long_ago), second));
        // And never with no picture, or no request, at all.
        assert!(!picture_settled(Shading::Rendered, &DisplayImage { shading: Shading::Rendered, samples: 500, ..DisplayImage::default() }, Some(asked), second));

        // The application's own, with nothing asked of the renderer yet.
        let app = TequilaApp::for_tests();
        let _ = app.picture_settled(second);
    }

    /// A script hides and shows the selection's outline and the gizmo, as
    /// Shift+H and Shift+G do, and reads back which are shown.
    #[test]
    fn a_script_hides_the_outline_and_the_gizmo() {
        let mut app = TequilaApp::for_tests();
        let state = value(&mut app, r#"{"op":"ui"}"#);
        assert_eq!(state.get("selection_outline").and_then(Value::as_bool), Some(true));
        assert_eq!(state.get("gizmo").and_then(Value::as_bool), Some(true));
        let state = value(&mut app, r#"{"op":"ui","selection_outline":false,"gizmo":false}"#);
        assert_eq!(state.get("selection_outline").and_then(Value::as_bool), Some(false));
        assert_eq!(state.get("gizmo").and_then(Value::as_bool), Some(false));
        assert!(!app.show_selection_outline && !app.show_gizmo);
        value(&mut app, r#"{"op":"ui","selection_outline":true,"gizmo":true}"#);
        assert!(app.show_selection_outline && app.show_gizmo);
    }

    /// A script imports a model, works on it, and reloads it after the file
    /// changed: the part it worked on keeps its new name, and the reply says
    /// what was added and what was hidden.
    /// A scripted import keeps a CAD file's own bytes with the project, as
    /// the File menu's does, so the model can be divided again without the
    /// file. It named the source on the model and kept nothing.
    #[test]
    fn a_scripted_cad_import_keeps_its_source() {
        let mut app = TequilaApp::for_tests();
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../crates/tequila-import/tests/data/two_bodies.step").replace('\\', "/");
        let reply = ask(&mut app, &format!(r#"{{"op":"import","path":"{path}"}}"#));
        assert!(!matches!(reply, Reply::Failed(_)), "{reply:?}");
        let document = app.project.document();
        let named: Vec<&String> = document.tree.iter().filter_map(|n| n.metadata.get(tequila_scene::document::BREP)).collect();
        assert!(!named.is_empty(), "the model names no source");
        assert!(named.iter().all(|id| document.sources.get(id).is_some()), "the model names a source the project does not keep");
    }

    /// A script sees a CAD file's layers and attributes - each node's, and
    /// the scene's list of layers with whether they are shown - and shows a
    /// switched-off layer by name, as one command.
    #[test]
    fn a_script_reads_layers_and_metadata_and_shows_a_layer() {
        let mut app = TequilaApp::for_tests();
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../crates/tequila-import/tests/data/layers.step").replace('\\', "/");
        let reply = ask(&mut app, &format!(r#"{{"op":"import","path":"{path}"}}"#));
        assert!(!matches!(reply, Reply::Failed(_)), "{reply:?}");
        let layer = |app: &mut TequilaApp, name: &str| -> String {
            let context = value(app, r#"{"op":"query","what":"context"}"#);
            let layers = context.get("scene").and_then(|s| s.get("layers")).expect("the scene lists its layers").as_array().to_vec();
            let entry = layers.iter().find(|l| l.get("name").and_then(Value::as_str) == Some(name)).unwrap_or_else(|| panic!("no layer {name}: {layers:?}"));
            assert!(!entry.get("nodes").unwrap().as_array().is_empty());
            entry.get("shown").and_then(Value::as_str).unwrap().to_string()
        };
        assert_eq!(layer(&mut app, "Outer"), "all");
        assert_eq!(layer(&mut app, "Construction"), "none");

        let nodes = value(&mut app, r#"{"op":"query","what":"nodes"}"#);
        let node = |name: &str| nodes.get("nodes").unwrap().as_array().iter().find(|n| n.get("name").and_then(Value::as_str) == Some(name)).cloned().unwrap();
        let part = node("Box");
        let on: Vec<&str> = part.get("layers").unwrap().as_array().iter().filter_map(Value::as_str).collect();
        assert_eq!(on, ["Outer"]);
        assert_eq!(node("Housing").get("metadata").and_then(|m| m.get("Finish")).and_then(Value::as_str), Some("Mold-Tech 11010"));

        value(&mut app, r#"{"op":"apply","command":{"command":"scene.set_layer_visibility","layer":"Construction","visible":true}}"#);
        assert_eq!(layer(&mut app, "Construction"), "all");
        let message = failure(&mut app, r#"{"op":"apply","command":{"command":"scene.set_layer_visibility","layer":"Hatching","visible":false}}"#);
        assert!(message.contains("Hatching"), "{message}");
    }

    /// A file that does not say its unit comes in at the unit its size
    /// suggests, from a script as from the File menu: 120 by 80 is
    /// millimetres, so 0.12 m wide, not 120 m.
    #[test]
    fn a_scripted_import_takes_the_unit_it_guesses() {
        let mut app = TequilaApp::for_tests();
        let directory = std::env::temp_dir().join(format!("tequila-scripted-units-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let file = directory.join("plate.obj");
        std::fs::write(&file, "v 0 0 0\nv 120 0 0\nv 120 80 0\nv 0 80 0\nf 1 2 3 4\n").unwrap();
        let path = file.display().to_string().replace('\\', "/");
        let reply = ask(&mut app, &format!(r#"{{"op":"import","path":"{path}"}}"#));
        assert!(!matches!(reply, Reply::Failed(_)), "{reply:?}");
        let document = app.project.document();
        assert!(!document.tree.iter().any(|n| n.name == "Demo"), "the starter sphere stayed beside the model");
        let top = document.tree.iter().find(|n| n.name.starts_with("plate")).expect("the model").id;
        let bounds = document.tree.bounds(top, &|m| document.geometry.get(m).map(|m| m.bounds()));
        let width = bounds.max.x - bounds.min.x;
        assert!((width - 0.12).abs() < 1e-3, "120 units came in {width} wide");
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// A model drawn Z up, imported by a script with `"up": "z"`, stands
    /// up: its height along the file's Z comes in along Y. A wrong `up` is
    /// refused by name.
    #[test]
    fn a_scripted_import_stands_a_z_up_model_up() {
        let mut app = TequilaApp::for_tests();
        let directory = std::env::temp_dir().join(format!("tequila-scripted-up-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let file = directory.join("tower.obj");
        // 0.1 square, 0.3 tall along Z, in metres-sized numbers.
        std::fs::write(&file, "v 0 0 0\nv 0.1 0 0\nv 0.1 0.1 0\nv 0 0.1 0\nv 0 0 0.3\nv 0.1 0 0.3\nv 0.1 0.1 0.3\nv 0 0.1 0.3\nf 1 2 3 4\nf 5 6 7 8\n").unwrap();
        let path = file.display().to_string().replace('\\', "/");
        let message = failure(&mut app, &format!(r#"{{"op":"import","path":"{path}","up":"sideways"}}"#));
        assert!(message.contains("`up`"), "{message}");
        let reply = ask(&mut app, &format!(r#"{{"op":"import","path":"{path}","up":"z"}}"#));
        assert!(!matches!(reply, Reply::Failed(_)), "{reply:?}");
        let document = app.project.document();
        let top = document.tree.iter().find(|n| n.name.starts_with("tower")).expect("the model").id;
        let size = document.tree.bounds(top, &|m| document.geometry.get(m).map(|m| m.bounds())).diagonal();
        assert!(size.y > size.z * 2.5, "it stands 3 times as tall as it is deep: {size:?}");
        assert_eq!(app.project.import_up_override, None, "the script's choice was for that import alone");
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_scripted_reimport_keeps_the_work() {
        let directory = std::env::temp_dir().join(format!("tequila-channel-reimport-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let file = directory.join("bracket.obj");
        let obj = |parts: &[(&str, f32)]| {
            let mut text = String::new();
            for (i, (name, s)) in parts.iter().enumerate() {
                let b = i * 3 + 1;
                text.push_str(&format!("o {name}\nv 0 0 0\nv {s} 0 0\nv 0 {s} 0\nf {} {} {}\n", b, b + 1, b + 2));
            }
            text
        };
        std::fs::write(&file, obj(&[("Housing", 1.0), ("Clip", 0.2)])).unwrap();
        let path = file.display().to_string().replace('\\', "/");

        let mut app = TequilaApp::for_tests();
        value(&mut app, &format!(r#"{{"op":"import","path":"{path}"}}"#));
        let housing = app.project.document().tree.iter().find(|n| n.name == "Housing").unwrap().id;
        value(&mut app, &rename(housing.0, "Case"));

        std::fs::write(&file, obj(&[("Housing", 2.0), ("Lid", 1.0)])).unwrap();
        let answer = value(&mut app, &format!(r#"{{"op":"reimport","node":{}}}"#, housing.0));
        assert!(answer.get("matched").unwrap().as_f64().unwrap() >= 1.0);
        let added: Vec<&str> = answer.get("added").unwrap().as_array().iter().filter_map(|v| v.as_str()).collect();
        assert!(added.contains(&"Lid"), "{added:?}");
        let removed = answer.get("removed").unwrap().as_array();
        assert_eq!(removed.len(), 1);
        let part = app.project.document().tree.get(housing).expect("the housing kept its id");
        assert_eq!(part.name, "Case", "the rename was lost");

        assert!(failure(&mut app, r#"{"op":"reimport","node":99999}"#).contains("no node"));
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// A plain scripted reload of a CAD model divides it as finely as it
    /// was, not at the default; a tessellation asked for wins.
    #[test]
    fn a_scripted_reload_keeps_the_models_tessellation() {
        let directory = std::env::temp_dir().join(format!("tequila-channel-reload-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let file = directory.join("fixture.step");
        std::fs::write(&file, include_bytes!("../../crates/tequila-import/tests/data/two_bodies.step")).unwrap();
        let mut app = TequilaApp::for_tests();
        value(&mut app, &format!(r#"{{"op":"import","path":"{}"}}"#, file.display().to_string().replace('\\', "/")));
        let pin = app.project.document().tree.iter().find(|n| n.name == "Pin").expect("a pin").id;
        let divided = |app: &TequilaApp| {
            let document = app.project.document();
            let root = tequila_scene::reimport::import_roots(document, pin)[0];
            let quality = document.tree.get(root).unwrap().metadata.get(tequila_import::step::TESSELLATION).cloned();
            let mesh = document.tree.get(pin).unwrap().mesh().expect("a mesh");
            (quality.unwrap_or_default(), document.geometry.get(mesh).unwrap().indices.len() / 3)
        };
        let reload = format!(r#"{{"op":"reimport","node":{}}}"#, pin.0);
        let at = |t: &str| format!(r#"{{"op":"reimport","node":{},"tessellation":"{t}"}}"#, pin.0);

        let medium = divided(&app);
        value(&mut app, &at("ultra"));
        let ultra = divided(&app);
        assert!(ultra.1 > medium.1, "{ultra:?} from {medium:?}");
        value(&mut app, &reload);
        assert_eq!(divided(&app), ultra, "a plain reload changed the tessellation");
        value(&mut app, &at("draft"));
        assert_eq!(divided(&app).0, "Draft", "the tessellation asked for lost to the one saved");
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn every_query_answers() {
        let mut app = TequilaApp::for_tests();
        for what in ["api", "context", "scene", "nodes", "materials", "selection", "camera", "commands", "ui", "jobs", "history"] {
            let answer = value(&mut app, &format!(r#"{{"op":"query","what":"{what}"}}"#));
            assert!(!matches!(answer, Value::Null), "{what} answered nothing");
        }
    }

    /// The catalog a script sees is the whole catalog, and every name in it
    /// is one the parser accepts as a command.
    #[test]
    fn the_commands_query_lists_the_whole_catalog() {
        let mut app = TequilaApp::for_tests();
        let answer = value(&mut app, r#"{"op":"query","what":"commands"}"#);
        let names = answer.get("commands").unwrap().as_array();
        assert_eq!(names.len(), tequila_scene::Command::CATALOG.len());
        for name in ["scene.split_parts", "material.set_mapping", "environment.set_sky"] {
            assert!(names.iter().any(|n| n.as_str() == Some(name)), "{name} is missing");
        }
    }

    /// The api carries an example of every command, and each is one apply
    /// accepts. Five of forty-nine had one; a script or the Assistant had to
    /// guess the fields of the rest.
    #[test]
    fn the_api_has_an_example_of_every_command() {
        let mut app = TequilaApp::for_tests();
        let api = value(&mut app, r#"{"op":"query","what":"api"}"#);
        let examples = api.get("command_examples").expect("command examples");
        for name in tequila_scene::Command::CATALOG {
            let example = examples.get(name).unwrap_or_else(|| panic!("no example of `{name}`"));
            let line = tequila_format::json_write::to_string(example);
            tequila_format::journal::decode(&line).unwrap_or_else(|e| panic!("`{name}`'s example does not parse: {e}"));
        }
    }

    /// The api lists every pattern, and each one as listed is exactly what
    /// material.set_procedural takes: sent straight back, it applies and
    /// lands on the material unchanged.
    #[test]
    fn the_api_lists_every_procedural_in_the_shape_the_command_takes() {
        let mut app = TequilaApp::for_tests();
        let api = value(&mut app, r#"{"op":"query","what":"api"}"#);
        let listed = api.get("procedurals").expect("the api lists procedurals").as_array().to_vec();
        let catalog = tequila_texture::procedural::Procedural::catalog();
        assert_eq!(listed.len(), catalog.len());
        let material = app.project.document().materials.iter().next().expect("the demo has a material").0;
        for (entry, expected) in listed.iter().zip(catalog) {
            let request = format!(
                r#"{{"op":"apply","command":{{"command":"material.set_procedural","material":{},"param":"specular_roughness","seed":7,"procedural":{}}}}}"#,
                material.0,
                tequila_format::json_write::to_string(entry)
            );
            value(&mut app, &request);
            let graph = &app.project.document().materials.get(material).unwrap().graph;
            let (applied, seed) = tequila_scene::command::procedural_of(graph, tequila_materials::material_type::Param::SpecularRoughness)
                .unwrap_or_else(|| panic!("{} did not land", expected.label()));
            assert_eq!((applied, seed), (expected, 7), "{} came back changed", expected.label());
        }
    }

    #[test]
    fn a_batch_is_one_undo_step() {
        let mut app = TequilaApp::for_tests();
        let (a, b) = two_parts(&mut app);
        let (old_a, old_b) = (name_of(&app, a), name_of(&app, b));

        let answer = value(&mut app, &format!(r#"{{"op":"batch","ops":[{},{}]}}"#, rename(a, "First"), rename(b, "Second")));
        assert_eq!(answer.get("count").and_then(|c| c.as_f64()), Some(2.0));
        assert_eq!((name_of(&app, a), name_of(&app, b)), ("First".into(), "Second".into()));

        let undone = value(&mut app, r#"{"op":"undo"}"#);
        assert_eq!(undone.get("commands").and_then(|c| c.as_f64()), Some(2.0), "the reply says how much came back");
        assert_eq!((name_of(&app, a), name_of(&app, b)), (old_a, old_b), "one undo took the whole batch back");
    }

    /// The case atomic exists for: the batch fails half-way, and the half
    /// that worked must not be left in the scene.
    #[test]
    fn a_failed_batch_leaves_the_scene_as_it_was() {
        let mut app = TequilaApp::for_tests();
        let (a, _) = two_parts(&mut app);
        let before = name_of(&app, a);
        let undo_before = app.project.undo_step();

        let message = failure(&mut app, &format!(r#"{{"op":"batch","ops":[{},{{"op":"select","nodes":[999999]}}]}}"#, rename(a, "Half done")));
        assert!(message.contains("operation 2 of 2"), "{message}");
        assert!(message.contains("taken back"), "{message}");
        assert_eq!(name_of(&app, a), before);
        assert_eq!(app.project.undo_step(), undo_before, "nothing new to undo");
        assert!(!app.project.can_redo(), "and nothing to redo into");
    }

    #[test]
    fn a_non_atomic_batch_keeps_what_worked() {
        let mut app = TequilaApp::for_tests();
        let (a, _) = two_parts(&mut app);
        let message = failure(&mut app, &format!(r#"{{"op":"batch","atomic":false,"ops":[{},{{"op":"select","nodes":[999999]}}]}}"#, rename(a, "Kept")));
        assert!(message.contains("kept"), "{message}");
        assert_eq!(name_of(&app, a), "Kept");
    }

    #[test]
    fn undo_and_quit_are_refused_inside_a_batch() {
        let mut app = TequilaApp::for_tests();
        let (a, _) = two_parts(&mut app);
        let before = name_of(&app, a);
        let message = failure(&mut app, &format!(r#"{{"op":"batch","ops":[{},{{"op":"undo"}}]}}"#, rename(a, "X")));
        assert!(message.contains("cannot be part of a batch"), "{message}");
        assert_eq!(name_of(&app, a), before);
        assert!(failure(&mut app, r#"{"op":"batch","ops":[{"op":"quit","discard":true}]}"#).contains("quit"));
        assert!(!app.quit_requested);
    }

    /// A script can open the Assistant and ask it something, and reads back
    /// what it is doing; the Assistant is never part of a batch.
    #[test]
    fn a_script_drives_the_assistant() {
        let mut app = TequilaApp::for_tests();
        let status = value(&mut app, r#"{"op":"assistant","open":true}"#);
        assert_eq!(status.get("open").and_then(Value::as_bool), Some(true));
        assert_eq!(status.get("working").and_then(Value::as_bool), Some(false));
        // Nothing is connected in a test application: the request is
        // answered with what to do, in the transcript.
        let status = value(&mut app, r#"{"op":"assistant","ask":"Make the strap velvet"}"#);
        let kinds: Vec<&str> = status.get("transcript").unwrap().as_array().iter().filter_map(|e| e.get("kind").and_then(Value::as_str)).collect();
        assert_eq!(kinds, ["problem"], "{status:?}");
        assert!(parse_request(r#"{"op":"assistant","ask":"  "}"#).unwrap_err().to_string().contains("ask"));
        assert!(failure(&mut app, r#"{"op":"batch","ops":[{"op":"assistant","ask":"hello"}]}"#).contains("batch"));
    }

    #[test]
    fn a_script_draws_on_the_view() {
        let mut app = TequilaApp::for_tests();
        app.viewport_rect = eframe::egui::Rect::from_min_size(eframe::egui::Pos2::ZERO, eframe::egui::vec2(600.0, 400.0));
        let status = value(&mut app, r#"{"op":"assistant","draw":true}"#);
        assert_eq!(status.get("drawing").and_then(|d| d.get("marks")).and_then(|n| n.as_f64()), Some(0.0));
        let marks = r#"{"op":"assistant","draw":{"marks":[{"circle":[0.4,0.4,0.6,0.6]},{"arrow":[0.9,0.1,0.7,0.3],"colour":"blue"},{"line":[[0.1,0.1],[0.2,0.2]]},{"text":"more shine","at":[0.6,0.5]}]}}"#;
        let status = value(&mut app, marks);
        assert_eq!(status.get("drawing").and_then(|d| d.get("marks")).and_then(|n| n.as_f64()), Some(4.0));
        for wrong in [r#"{"circle":[0.4,0.4,0.6]}"#, r#"{"arrow":[0,0,2,1]}"#, r#"{"text":"here"}"#, r#"{"line":[]}"#, r#"{"circle":[0,0,1,1],"colour":"mauve"}"#, "{}"] {
            failure(&mut app, &format!(r#"{{"op":"assistant","draw":{{"marks":[{wrong}]}}}}"#));
        }
        assert_eq!(app.sketch.marks().len(), 4);
        assert!(value(&mut app, r#"{"op":"assistant","draw":false}"#).get("drawing").is_none());
        assert!(failure(&mut app, r#"{"op":"assistant","draw":{"add":true}}"#).contains("no marks"));
    }

    /// A script never closes the window on someone's work by default.
    #[test]
    fn quit_refuses_unsaved_work_unless_told() {
        let mut app = TequilaApp::for_tests();
        let (a, _) = two_parts(&mut app);
        value(&mut app, &rename(a, "Unsaved"));

        let message = failure(&mut app, r#"{"op":"quit"}"#);
        assert!(message.contains("unsaved"), "{message}");
        assert!(!app.quit_requested);

        // Nowhere to save to, so save:true must fail and not close either.
        assert!(failure(&mut app, r#"{"op":"quit","save":true}"#).contains("save"));
        assert!(!app.quit_requested);

        value(&mut app, r#"{"op":"quit","discard":true}"#);
        assert!(app.quit_requested);
    }

    #[test]
    fn ui_switches_panels_and_refuses_bad_names_whole() {
        let mut app = TequilaApp::for_tests();
        let state = value(&mut app, r#"{"op":"ui","tab":"material","console":true,"render_window":true,"viewport":"rendered"}"#);
        assert_eq!(state.get("tab").and_then(|t| t.as_str()), Some("material"));
        assert!(app.console.open && app.render_window.open && app.show_project);
        assert_eq!(app.shading, crate::orchestrator::Shading::Rendered);

        // One bad field changes nothing, not everything before it.
        let message = failure(&mut app, r#"{"op":"ui","console":false,"tab":"nonsense"}"#);
        assert!(message.contains("scene"), "the refusal lists the real tabs: {message}");
        assert!(app.console.open, "the console was not closed by a refused request");
    }

    /// A script switching the viewport tells the renderer, as the toolbar
    /// does. Leaving Rendered from a script did not: the window drew Solid
    /// while the renderer went on with Cycles - on the graphics card, holding
    /// its gigabytes, to the last of its samples - until something else asked
    /// again, a turn of the view. Measured on a Mac, a scripted Solid still
    /// had Cycles rendering 15 s later, and the view it keeps for a look back
    /// (`orchestrator::CYCLES_KEPT`) was never let go.
    #[test]
    fn a_scripted_view_switch_reaches_the_renderer() {
        let mut app = TequilaApp::for_tests();
        // A viewport the size a window would give it, which the renderer is
        // only asked for once it has.
        app.viewport_size = (160, 120);
        // Tequila's renderer, which any test machine has.
        let settings = tequila_scene::render::RenderSettings {
            engine: tequila_scene::render::RenderEngine::Tequila,
            ..app.project.render_settings().clone()
        };
        app.project.apply(tequila_scene::Command::SetRenderSettings { settings: Box::new(settings) }).unwrap();
        app.set_view_mode(crate::view_mode::ViewMode::Rendered);
        let shading = |app: &TequilaApp| app.orchestrator.request().map(|r| r.shading);
        assert_eq!(shading(&app), Some(crate::orchestrator::Shading::Rendered));

        for (view, expected) in [
            ("solid", crate::orchestrator::Shading::Fast),
            ("rendered", crate::orchestrator::Shading::Rendered),
            ("material", crate::orchestrator::Shading::Fast),
            ("rendered", crate::orchestrator::Shading::Rendered),
            ("wireframe", crate::orchestrator::Shading::Fast),
        ] {
            value(&mut app, &format!(r#"{{"op":"ui","viewport":"{view}"}}"#));
            assert_eq!(shading(&app), Some(expected), "the renderer was not told of `viewport {view}`");
        }
    }

    /// The Project's Studios tab is Snapshots now, and the Library keeps
    /// Studios: a script that opens the tab by its old name still gets it.
    #[test]
    fn the_snapshots_tab_answers_to_studios_and_the_library_keeps_studios() {
        let mut app = TequilaApp::for_tests();
        let state = value(&mut app, r#"{"op":"ui","tab":"studios"}"#);
        assert_eq!(state.get("tab").and_then(|t| t.as_str()), Some("snapshots"));
        let state = value(&mut app, r#"{"op":"ui","tab":"material"}"#);
        assert_eq!(state.get("tab").and_then(|t| t.as_str()), Some("material"));
        let state = value(&mut app, r#"{"op":"ui","tab":"Snapshots"}"#);
        assert_eq!(state.get("tab").and_then(|t| t.as_str()), Some("snapshots"));

        let state = value(&mut app, r#"{"op":"ui","library_section":"studios"}"#);
        assert_eq!(state.get("library_section").and_then(|t| t.as_str()), Some("studios"));
        let message = failure(&mut app, r#"{"op":"ui","library_section":"snapshots"}"#);
        assert!(message.contains("`studios`"), "the refusal names the Library's sections: {message}");
    }

    /// The composition guides from a script: a list shows just those, the
    /// A script puts a page's sections in its own order, back in the
    /// default, and holds one part-way through a drag on its page; a name
    /// the page does not have changes nothing.
    /// A script adds a flag to the studio as the Lighting page's button
    /// does: a part the camera does not see, its node answered; and a
    /// piece the kit has not is refused, naming those it has.
    #[test]
    fn a_script_adds_a_flag_to_the_studio() {
        let mut app = TequilaApp::for_tests();
        let reply = value(&mut app, r#"{"op":"studio_kit","piece":"flag"}"#);
        let node = tequila_scene::tree::NodeId(reply.get("node").and_then(|n| n.as_index()).expect("a node") as u64);
        let flag = app.project.document().tree.get(node).expect("the flag");
        assert!(!flag.rays.camera, "the camera sees the flag");
        let refused = tequila_scripting::protocol::parse_request(r#"{"op":"studio_kit","piece":"umbrella"}"#).unwrap_err();
        assert!(refused.0.contains("softbox"), "{}", refused.0);
    }

    #[test]
    fn a_script_orders_the_inspectors_sections_and_holds_a_drag() {
        let mut app = TequilaApp::for_tests();
        let order = |state: &Value, page: &str| -> Vec<String> {
            state.get("sections").and_then(|s| s.get(page)).map(|v| v.as_array().iter().filter_map(|k| k.as_str().map(str::to_string)).collect()).unwrap_or_default()
        };
        let state = value(&mut app, r#"{"op":"query","what":"ui"}"#);
        assert_eq!(order(&state, "environment"), ["turn", "background", "ground", "sky", "pins"]);

        let state = value(&mut app, r#"{"op":"ui","sections":{"environment":["pins"],"studios":["configurator"]}}"#);
        assert_eq!(order(&state, "environment"), ["pins", "turn", "background", "ground", "sky"]);
        assert_eq!(order(&state, "snapshots"), ["configurator", "turntable", "exploded", "model_sets", "variants"], "`studios` names the Snapshots page");

        let message = failure(&mut app, r#"{"op":"ui","sections":{"camera":["match"],"environment":["lens"]}}"#);
        assert!(message.contains("no section `lens`") && message.contains("pins"), "the refusal lists the page's sections: {message}");
        assert_eq!(app.sections.order("camera")[0], "lens", "a refused request changed nothing");
        assert!(failure(&mut app, r#"{"op":"ui","section_drag":["kitchen","pins",0]}"#).contains("no page `kitchen`"));

        let state = value(&mut app, r#"{"op":"ui","section_drag":["environment","sky",0]}"#);
        assert_eq!(state.get("tab").and_then(|t| t.as_str()), Some("environment"), "the page with the drag is shown");
        let held: Vec<String> = state.get("sections").and_then(|s| s.get("held")).map(|v| v.as_array().iter().map(|k| k.as_str().map(str::to_string).unwrap_or_else(|| k.as_f64().unwrap_or(-1.0).to_string())).collect()).unwrap_or_default();
        assert_eq!(held, ["environment", "sky", "0"]);
        assert_eq!(order(&state, "environment")[0], "pins", "holding a drag moves nothing");

        let state = value(&mut app, r#"{"op":"ui","section_drag":false,"sections":{"environment":null}}"#);
        assert_eq!(order(&state, "environment"), ["turn", "background", "ground", "sky", "pins"]);
        assert_eq!(order(&state, "snapshots")[0], "configurator", "another page kept its order");
        value(&mut app, r#"{"op":"ui","sections":false}"#);
        assert_eq!(app.sections, crate::sections::Store::default());

        // The Environment map kept in view, and let scroll again.
        let state = value(&mut app, r#"{"op":"ui","map_in_view":true}"#);
        assert_eq!(state.get("sections").and_then(|s| s.get("map_in_view")).and_then(|v| v.as_bool()), Some(true));
        let state = value(&mut app, r#"{"op":"ui","map_in_view":false}"#);
        assert_eq!(state.get("sections").and_then(|s| s.get("map_in_view")).and_then(|v| v.as_bool()), Some(false));
    }

    /// one-sided ones turn by name, false hides them and keeps the choice,
    /// and a name that is no guide changes nothing.
    #[test]
    fn a_script_shows_turns_and_hides_the_composition_guides() {
        use crate::composition::{Corner, Guide, Slope};
        let mut app = TequilaApp::for_tests();
        let state = value(&mut app, r#"{"op":"ui","guides":["thirds","Golden spiral"]}"#);
        let guides = state.get("guides").expect("the guides, in the state");
        assert_eq!(guides.get("shown").and_then(|v| v.as_bool()), Some(true));
        let shown: Vec<&str> = guides.get("show").map(|v| v.as_array().iter().filter_map(|n| n.as_str()).collect()).unwrap_or_default();
        assert_eq!(shown, ["thirds", "golden_spiral"]);

        value(&mut app, r#"{"op":"ui","guides":{"spiral":"top_left","spiral_flip":true,"golden_triangle":"falling","pyramid":"down"}}"#);
        assert_eq!((app.guides.spiral, app.guides.spiral_flip, app.guides.triangle, app.guides.pyramid_down), (Corner::TopLeft, true, Slope::Falling, true));
        assert!(app.guides.is_chosen(Guide::GoldenSpiral), "turning them left the choice alone");

        let message = failure(&mut app, r#"{"op":"ui","guides":{"show":["thirds","wobbly"],"spiral":"bottom_left"}}"#);
        assert!(message.contains("golden_spiral"), "the refusal lists the guides: {message}");
        assert_eq!(app.guides.spiral, Corner::TopLeft, "a refused request changed nothing");
        assert!(failure(&mut app, r#"{"op":"ui","guides":{"pyramid":"sideways"}}"#).contains("`up` or `down`"));

        value(&mut app, r#"{"op":"ui","guides":false}"#);
        assert!(!app.guides.visible() && app.guides.is_chosen(Guide::Thirds), "hidden, still chosen");
        value(&mut app, r#"{"op":"ui","guides":[]}"#);
        assert_eq!(app.guides.chosen().count(), 0);

        value(&mut app, r#"{"op":"ui","guides":{"menu":true}}"#);
        assert_eq!(app.open_guides_menu, Some(true), "the toolbar's menu, to open on the next frame");
    }

    /// A screenshot asked of a minimized window waits for it to come back,
    /// rather than reading a framebuffer with no pixels, which panics.
    #[test]
    fn a_screenshot_waits_while_the_window_is_minimized() {
        let mut app = TequilaApp::for_tests();
        let path = std::env::temp_dir().join(format!("tequila-minimized-{}.png", std::process::id()));
        let text = path.display().to_string().replace('\\', "/");
        value(&mut app, &format!(r#"{{"op":"screenshot","path":"{text}"}}"#));
        let ctx = egui::Context::default();
        let asks_for_pixels = |app: &mut TequilaApp, minimized: bool| {
            let mut input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0))),
                ..Default::default()
            };
            input.viewports.entry(egui::ViewportId::ROOT).or_default().minimized = Some(minimized);
            let output = ctx.run(input, |ctx| app.serve_screenshot(ctx));
            output
                .viewport_output
                .get(&egui::ViewportId::ROOT)
                .is_some_and(|v| v.commands.iter().any(|c| matches!(c, egui::ViewportCommand::Screenshot)))
        };
        assert!(!asks_for_pixels(&mut app, true), "a minimized window was asked for its pixels");
        assert!(app.pending_screenshot.is_some(), "the screenshot was given up");
        assert!(asks_for_pixels(&mut app, false), "the restored window was not asked for its pixels");
    }

    #[test]
    fn ui_opens_and_closes_the_graph_editor() {
        let mut app = TequilaApp::for_tests();
        let key = app.project.document().materials.iter().next().expect("the demo has materials").0;
        let state = value(&mut app, &format!(r#"{{"op":"ui","graph":{}}}"#, key.0));
        assert_eq!(state.get("graph").and_then(|g| g.as_f64()), Some(key.0 as f64));
        assert!(app.graph_editor.open);

        assert!(failure(&mut app, r#"{"op":"ui","graph":987654}"#).contains("no material"));
        assert!(app.graph_editor.open, "a refused request leaves the editor as it was");

        let state = value(&mut app, r#"{"op":"ui","graph":false}"#);
        assert!(state.get("graph").is_some_and(|g| matches!(g, Value::Null)));
        assert!(!app.graph_editor.open);
    }

    /// A script brings a material into the open graph as the browser does,
    /// and is told when there is no such material or no graph open.
    #[test]
    fn a_script_brings_a_material_into_the_graph() {
        let mut app = TequilaApp::for_tests();
        let key = app.project.document().materials.iter().next().expect("the demo has materials").0;
        assert!(failure(&mut app, &format!(r#"{{"op":"ui","graph_bring":{{"material":{}}}}}"#, key.0)).contains("not open"));
        assert!(failure(&mut app, &format!(r#"{{"op":"ui","graph":{},"graph_bring":{{"library":"No such material"}}}}"#, key.0)).contains("no material named"));
        assert!(!app.graph_editor.open, "a refused request opens nothing");
        assert!(failure(&mut app, r#"{"op":"ui","graph_bring":{"material":987654}}"#).contains("no material 987654"));
        assert!(tequila_scripting::protocol::parse_request(r#"{"id":1,"op":"ui","graph_bring":"brass"}"#).is_err());
        value(&mut app, &format!(r#"{{"op":"ui","graph":{0},"graph_bring":{{"material":{0}}}}}"#, key.0));
        assert!(app.graph_editor.open);
        value(&mut app, r#"{"op":"ui","graph_bring":{"setup":"blend"}}"#);
        assert!(failure(&mut app, r#"{"op":"ui","graph_bring":{"setup":"sandwich"}}"#).contains("no setup sandwich"));
    }

    /// The graph editor's browser is a setting, shown and hidden as any
    /// other, and a script types in its search, which shows it.
    #[test]
    fn a_script_shows_hides_and_searches_the_graph_browser() {
        let mut app = TequilaApp::for_tests();
        assert!(app.graph_editor.show_browser, "the browser shows until it is hidden");
        value(&mut app, r#"{"op":"preferences","set":{"interface.graph_browser":false}}"#);
        assert!(!app.graph_editor.show_browser);
        assert!(!app.prefs.graph_browser);
        value(&mut app, r#"{"op":"ui","graph_search":"noise"}"#);
        assert!(app.graph_editor.show_browser, "searching it shows it");
        assert_eq!(app.graph_editor.browser_search(), "noise");
    }

    #[test]
    fn look_moves_the_camera_undoably() {
        let mut app = TequilaApp::for_tests();
        let start = app.camera.camera.position();

        let top = value(&mut app, r#"{"op":"look","view":"top"}"#);
        assert!(top.get("pitch").and_then(|p| p.as_f64()).unwrap() > 80.0, "top looks down");
        assert!((app.camera.camera.position() - start).length() > 1e-3);

        value(&mut app, r#"{"op":"look","from":[0,1,4],"at":[0,1,0],"focal_length":85}"#);
        let camera = value(&mut app, r#"{"op":"query","what":"camera"}"#);
        assert_eq!(camera.get("focal_length").and_then(|f| f.as_f64()), Some(85.0));
        let position = app.camera.camera.position();
        assert!((position.z - 4.0).abs() < 1e-3 && (position.y - 1.0).abs() < 1e-3, "{position:?}");

        value(&mut app, r#"{"op":"undo"}"#);
        value(&mut app, r#"{"op":"undo"}"#);
        assert!((app.camera.camera.position() - start).length() < 1e-3, "two undos, back where it started");

        assert!(failure(&mut app, r#"{"op":"look","from":[0,1,0],"at":[0,1,0]}"#).contains("standing on"));
        assert!(failure(&mut app, r#"{"op":"look","view":"sideways"}"#).contains("front"));
    }

    /// `look` focuses on a part or a point as Pick focus does: the focus
    /// distance the point's depth along the view axis, the blur on, one step
    /// to undo. What it cannot focus on is refused and changes nothing.
    #[test]
    fn look_focuses_on_a_part_or_a_point() {
        let mut app = TequilaApp::for_tests();
        app.sync_viewport_camera();
        app.project.end_interaction();
        let (part, _) = two_parts(&mut app);
        let before = app.project.camera().clone();
        assert!(!before.camera.f_number.is_finite(), "the demo camera starts sharp all through");

        let reply = value(&mut app, &format!(r#"{{"op":"look","focus_part":{part}}}"#));
        let middle = tequila_scene::gizmo::selection_bounds(app.project.document(), &[NodeId(part)]).unwrap().center();
        let camera = app.project.camera().camera;
        let depth = tequila_scene::focus::focus_depth(&camera, middle).unwrap();
        assert!((camera.focus_distance - depth).abs() < 1e-5, "focused at {}, the part's middle is {depth} deep", camera.focus_distance);
        assert_eq!(camera.f_number, tequila_scene::focus::BLUR_F_NUMBER, "the blur came on");
        assert_eq!(reply.get("blur").and_then(Value::as_bool), Some(true), "the reply says the blur is on");
        assert!((reply.get("focus_distance").and_then(Value::as_f64).unwrap() as f32 - depth).abs() < 1e-5);
        assert_eq!(app.camera.camera, camera, "the view's camera is the document's");
        value(&mut app, r#"{"op":"undo"}"#);
        assert_eq!(*app.project.camera(), before, "one undo puts it back");

        // The target is on the axis, so its depth is the camera's distance to it.
        let target = app.camera.target;
        value(&mut app, &format!(r#"{{"op":"look","focus":[{},{},{}]}}"#, target.x, target.y, target.z));
        assert!((app.project.camera().camera.focus_distance - app.camera.distance).abs() < 1e-4 * app.camera.distance);

        let focused = app.project.camera().clone();
        assert!(failure(&mut app, &format!(r#"{{"op":"look","focus":[0,0,0],"focus_part":{part}}}"#)).contains("not both"));
        assert!(failure(&mut app, r#"{"op":"look","focus_part":987654}"#).contains("no part 987654"));
        let behind = app.camera.camera.position() - app.camera.camera.forward();
        assert!(failure(&mut app, &format!(r#"{{"op":"look","focus":[{},{},{}]}}"#, behind.x, behind.y, behind.z)).contains("behind"));
        assert!(failure(&mut app, r#"{"op":"look","view":"top","focus":[0,1000,0]}"#).contains("behind"), "a refused focus does not move the camera either");
        assert_eq!(*app.project.camera(), focused, "a refusal changed the camera");
    }

    /// `ui` turns the viewport's Pick focus on and off, as the Camera tab's
    /// button does, and `query ui` says whether it is on.
    #[test]
    fn a_script_turns_pick_focus_on_and_off() {
        let mut app = TequilaApp::for_tests();
        app.measure.toggle();
        let state = value(&mut app, r#"{"op":"ui","pick_focus":true}"#);
        assert_eq!(state.get("pick_focus").and_then(Value::as_bool), Some(true));
        assert!(!app.measure.active(), "measuring was not put away");
        let state = value(&mut app, r#"{"op":"ui","pick_focus":false}"#);
        assert_eq!(state.get("pick_focus").and_then(Value::as_bool), Some(false));

        app.camera.camera.projection = tequila_render_core::camera::Projection::Orthographic { scale: 1.0 };
        assert!(failure(&mut app, r#"{"op":"ui","pick_focus":true}"#).contains("orthographic"));
        assert!(!app.focus_pick.armed());
    }

    /// Nothing a script does to a material moves the view: a library preset
    /// put on a part, a material made, shown on a ball, remade, set, unlinked
    /// or assigned, on its own or in a batch, kept or taken back. An
    /// assistant reported the view "jumping closer after material changes";
    /// it was the person at the window, turning and zooming to look at each
    /// change, and this holds the other half of that finding in place. The
    /// view is tried both as the person has just left it, a frame before the
    /// document hears of it, and once the document has it.
    #[test]
    fn a_material_change_leaves_the_view_where_it_was() {
        let mut app = TequilaApp::for_tests();
        // A second part beside the demo scene's one, so a material can be
        // shared and a part unlinked from it.
        value(&mut app, r#"{"op":"add_shape","shape":"cube","width":0.1}"#);
        let nodes = value(&mut app, r#"{"op":"query","what":"nodes"}"#);
        let parts: Vec<u64> = nodes
            .get("nodes")
            .unwrap()
            .as_array()
            .iter()
            .filter(|n| n.get("kind").and_then(Value::as_str) == Some("part"))
            .map(|n| n.get("id").unwrap().as_f64().unwrap() as u64)
            .collect();
        assert!(parts.len() >= 2, "two parts to work on: {parts:?}");
        let (a, b) = (parts[0], parts[1]);
        let ball = std::env::temp_dir().join(format!("tequila-view-test-{}.png", std::process::id()));
        let ball = ball.to_string_lossy().replace('\\', "/");
        let recipe = r##"{"name":"Speckled","type":"plastic","base_color":"#c0392b","patterns":[{"param":"bump","procedural":{"kind":"leather"},"size":0.002,"depth":0.0001}]}"##;
        let material = |app: &TequilaApp, node: u64| app.project.document().tree.get(NodeId(node)).and_then(|part| part.material).map(|key| key.0);

        for told in [false, true] {
            // A view of the person's own: turned, moved aside and closer.
            app.camera.orbit((140.0, -60.0), 800.0);
            app.camera.pan((35.0, 20.0), 800.0, 1.5);
            app.camera.zoom(2.0);
            if told {
                app.sync_viewport_camera();
            }
            let view = app.camera;
            let saved = app.project.camera().clone();
            let same = |app: &TequilaApp, after: &str| {
                assert!(app.camera.camera == view.camera && app.camera.target == view.target, "the view moved after {after}");
                assert!(*app.project.camera() == saved, "the document's camera moved after {after}");
            };

            value(&mut app, &format!(r#"{{"op":"library","action":"apply","name":"Aluminium Spun","nodes":[{a}]}}"#));
            same(&app, "a library preset");
            value(&mut app, &format!(r#"{{"op":"library","action":"apply","name":"Aluminium Spun","nodes":[{b}],"unlink":true}}"#));
            same(&app, "a library preset of the part's own");
            let made = value(&mut app, &format!(r#"{{"op":"material","action":"create","recipe":{recipe},"nodes":[{a}]}}"#));
            let made = made.get("material").and_then(Value::as_f64).expect("the new material's id") as u64;
            same(&app, "a material made");
            value(&mut app, &format!(r#"{{"op":"material","action":"preview","material":{made},"path":"{ball}"}}"#));
            let _ = std::fs::remove_file(&ball);
            same(&app, "a material shown on a ball");
            value(&mut app, &format!(r#"{{"op":"material","action":"update","material":{made},"recipe":{}}}"#, recipe.replace("#c0392b", "#2255aa")));
            same(&app, "a material remade");
            value(&mut app, &format!(r#"{{"op":"apply","command":{{"command":"material.set_parameter","material":{made},"parameter":"specular_roughness","value":0.2}}}}"#));
            same(&app, "a parameter set");
            value(&mut app, &format!(r#"{{"op":"apply","command":{{"command":"material.assign","nodes":[{a},{b}],"material":{made}}}}}"#));
            same(&app, "a material assigned");
            value(&mut app, &format!(r#"{{"op":"apply","command":{{"command":"material.unlink","node":{b}}}}}"#));
            assert_ne!(material(&app, b), Some(made), "the part has a material of its own");
            same(&app, "a part unlinked");
            value(
                &mut app,
                &format!(
                    r#"{{"op":"batch","ops":[{{"op":"library","action":"apply","name":"Aluminium Spun","nodes":[{a}]}},{{"op":"apply","command":{{"command":"material.set_parameter","material":{made},"parameter":"specular_roughness","value":0.5}}}}]}}"#
                ),
            );
            same(&app, "a batch of material changes");
            let message = failure(
                &mut app,
                &format!(r#"{{"op":"batch","ops":[{{"op":"library","action":"apply","name":"Aluminium Spun","nodes":[{b}]}},{{"op":"select","nodes":[999999]}}]}}"#),
            );
            assert!(message.contains("taken back"), "{message}");
            same(&app, "a batch taken back");
            // Back through every one of them, and forward again.
            for _ in 0..8 {
                value(&mut app, r#"{"op":"undo"}"#);
                same(&app, "a material change undone");
            }
            for _ in 0..8 {
                value(&mut app, r#"{"op":"redo"}"#);
                same(&app, "a material change redone");
            }
        }
    }

    /// The view found somewhere else between two scripted requests was moved
    /// by hand, and `query ui` counts it: once however far the person went,
    /// and never for what a script did to the camera itself, or its undo.
    #[test]
    fn a_view_moved_between_requests_is_counted_as_the_persons() {
        let mut app = TequilaApp::for_tests();
        let count = |app: &mut TequilaApp| value(app, r#"{"op":"query","what":"ui"}"#).get("view_moves_by_hand").and_then(Value::as_f64);
        assert_eq!(count(&mut app), Some(0.0));

        // A script's own camera work, and taking it back.
        value(&mut app, r#"{"op":"look","view":"top"}"#);
        value(&mut app, r#"{"op":"frame","all":true}"#);
        value(&mut app, r#"{"op":"undo"}"#);
        let part = app.project.document().tree.iter().find(|n| n.mesh().is_some()).unwrap().id.0;
        value(&mut app, &format!(r#"{{"op":"library","action":"apply","name":"Aluminium Spun","nodes":[{part}]}}"#));
        assert_eq!(count(&mut app), Some(0.0), "nothing a script did is the person's");

        // The person turns and zooms, over several frames, then stops.
        app.camera.orbit((140.0, -60.0), 800.0);
        app.sync_viewport_camera();
        app.camera.zoom(2.0);
        assert_eq!(count(&mut app), Some(1.0), "found moved, once");
        assert_eq!(count(&mut app), Some(1.0), "and not again while it stays");

        // Their Frame button, their undo.
        app.frame(true);
        value(&mut app, r#"{"op":"query","what":"camera"}"#);
        app.undo();
        assert_eq!(count(&mut app), Some(3.0));

        // A change of focus is no move.
        app.camera.camera.focus_distance += 0.1;
        assert_eq!(count(&mut app), Some(3.0));
    }

    /// A network render with no farm set up says what is missing, rather
    /// than queuing into nothing.
    #[test]
    fn a_network_render_without_a_farm_says_what_is_missing() {
        let mut app = TequilaApp::for_tests();
        std::env::remove_var("TEQUILA_FARM_TOKEN");
        let message = failure(&mut app, r#"{"op":"queue","network":true}"#);
        assert!(message.contains("token"), "{message}");
    }

    #[test]
    fn queue_adds_a_background_job_without_touching_the_document() {
        let mut app = TequilaApp::for_tests();
        let settings = app.project.render_settings().clone();
        let job = value(&mut app, r#"{"op":"queue","name":"Tiny","width":320,"height":200,"samples":4}"#);
        let id = job.get("job").and_then(|j| j.as_f64()).unwrap();

        let jobs = value(&mut app, r#"{"op":"query","what":"jobs"}"#);
        let listed = jobs.get("jobs").unwrap().as_array();
        let entry = listed.iter().find(|j| j.get("id").and_then(|i| i.as_f64()) == Some(id)).expect("listed");
        assert_eq!(entry.get("state").and_then(|s| s.as_str()), Some("queued"));
        assert_eq!(entry.get("width").and_then(|w| w.as_f64()), Some(320.0));
        assert_eq!(app.project.render_settings(), &settings, "the overrides are the job's, not the document's");

        assert!(failure(&mut app, r#"{"op":"queue","width":4}"#).contains("between"));
        assert!(failure(&mut app, r#"{"op":"queue","camera":99}"#).contains("camera"));
        assert!(failure(&mut app, r#"{"op":"stop"}"#).contains("nothing"));
    }

    /// What a person watching the console sees when an assistant acts.
    #[test]
    fn a_remote_batch_is_spelled_out_in_the_console() {
        let mut app = TequilaApp::for_tests();
        let (a, b) = two_parts(&mut app);
        let mut request = parse_request(&format!(r#"{{"op":"batch","ops":[{},{}]}}"#, rename(a, "P"), rename(b, "Q"))).unwrap();
        request.peer = "127.0.0.1:50000".into();
        assert!(matches!(handle(&mut app, &request), Reply::Value(_)));
        let shown = app.console.text();
        assert!(shown.contains("127.0.0.1:50000  batch of 2"), "{shown}");
        assert_eq!(shown.matches("· scene.rename").count(), 2, "{shown}");
        assert_eq!(app.activity.newest_first().next().map(|e| e.outcome), Some(Outcome::Ok));
    }

    /// A script opens a project and starts a new one: refused over unsaved
    /// work unless it says what to do with it, the project remembered in
    /// File > Open recent, and Help > About opened on request.
    #[test]
    fn a_script_opens_and_starts_projects() {
        let mut app = TequilaApp::for_tests();
        let folder = std::env::temp_dir().join(format!("tequila-channel-open-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("kettle.tequila");
        let mut document = tequila_scene::demo::demo_document(tequila_scene::demo::DemoMaterial::Plastic, 0.3);
        document.meta.name = "Kettle".into();
        tequila_format::save(&file, &document, &tequila_format::Preserved::default()).unwrap();
        let path = file.display().to_string().replace('\\', "/");
        let node = app.project.document().tree.iter().next().unwrap().id;
        value(&mut app, &format!(r#"{{"op":"apply","command":{{"command":"scene.rename","node":{},"name":"Unsaved"}}}}"#, node.0));
        assert!(failure(&mut app, &format!(r#"{{"op":"open","path":"{path}"}}"#)).contains("unsaved"));
        value(&mut app, &format!(r#"{{"op":"open","path":"{path}","discard":true}}"#));
        assert_eq!(app.project.document().meta.name, "Kettle");
        assert_eq!(app.project.path.as_deref(), Some(file.as_path()));
        let ui = value(&mut app, r#"{"op":"query","what":"ui"}"#);
        let recent: Vec<&str> = ui.get("recent").unwrap().as_array().iter().filter_map(Value::as_str).collect();
        assert!(recent.first().is_some_and(|r| r.ends_with("kettle.tequila")), "{recent:?}");
        value(&mut app, r#"{"op":"new"}"#);
        assert!(app.project.path.is_none());
        let names: Vec<String> = app.project.document().tree.iter().map(|n| n.name.clone()).collect();
        assert_eq!(names, vec!["Demo".to_string(), "Sphere".to_string()], "a new project is the starter scene");
        value(&mut app, r#"{"op":"ui","about":true}"#);
        assert!(app.show_about);
        assert_eq!(value(&mut app, r#"{"op":"query","what":"ui"}"#).get("about").and_then(Value::as_bool), Some(true));
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// An AI app makes a plugin through the channel: it is written, listed,
    /// off; asking to turn it on asks the person, and it does not run until
    /// they say yes. A material pack has no code, and is turned on at once.
    #[test]
    fn a_plugin_is_written_listed_and_asked_for() {
        use tequila_format::json_write::{to_string, Object};
        let root = std::env::temp_dir().join(format!("tequila-channel-plugins-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut app = TequilaApp::for_tests();
        // Never the person's own plugins folder.
        app.plugins = crate::plugins::Plugins::load_from(vec![(root.clone(), crate::plugins::Origin::User)], root.join("enabled.json"));
        let write = |id: &str, files: &[(&str, &str)]| {
            let mut map = Object::new();
            for (path, text) in files {
                map.set(path, *text);
            }
            let mut request = Object::new();
            request.set("id", 1.0).set("op", "plugin").set("action", "write").set("plugin", id).set("files", map.build());
            to_string(&request.build())
        };
        let manifest = r#"{"id":"my.hello","name":"Hello","main":"main.py","commands":[{"id":"go"}]}"#;
        let main = "import tequila_plugin as plugin\n\n@plugin.command('go')\ndef go(fs, values):\n    plugin.status('hi')\n";
        let written = value(&mut app, &write("my.hello", &[("plugin.json", manifest), ("main.py", main)]));
        assert_eq!(written.get("enabled").and_then(Value::as_bool), Some(false));
        assert!(root.join("my.hello").join("main.py").is_file());
        assert!(failure(&mut app, &write("my.hello", &[("../x.py", "")])).contains("inside the plugin"));

        let list = value(&mut app, r#"{"op":"plugin","action":"list"}"#);
        let hello = list.get("plugins").unwrap().as_array().iter().find(|p| p.get("id").and_then(Value::as_str) == Some("my.hello")).cloned().expect("listed");
        assert_eq!(hello.get("runs_code").and_then(Value::as_bool), Some(true));
        assert_eq!(hello.get("commands").unwrap().as_array()[0].as_str(), Some("go"));

        assert!(failure(&mut app, r#"{"id":1,"op":"plugin","action":"run","plugin":"my.hello","command":"go"}"#).contains("is off"));
        assert!(failure(&mut app, r#"{"id":1,"op":"plugin","action":"run","plugin":"my.hello","command":"nope"}"#).contains("no command"));
        let asked = value(&mut app, r#"{"id":1,"op":"plugin","action":"enable","plugin":"my.hello"}"#);
        assert_eq!(asked.get("asked").and_then(Value::as_bool), Some(true));
        assert!(!app.plugins.is_enabled("my.hello"), "turned on without the person");
        assert_eq!(app.plugins_window.confirm_enable.as_deref(), Some("my.hello"));
        assert!(app.plugins_window.open);

        let pack = r#"{"id":"my.woods","name":"Woods","materials":"materials"}"#;
        value(&mut app, &write("my.woods", &[("plugin.json", pack)]));
        let enabled = value(&mut app, r#"{"id":1,"op":"plugin","action":"enable","plugin":"my.woods"}"#);
        assert_eq!(enabled.get("enabled").and_then(Value::as_bool), Some(true));
        assert!(app.plugins.is_enabled("my.woods"));

        // On, then changed by the built-in assistant (`ask`): turned off, and
        // the person asked again before the new code runs.
        app.plugins.set_enabled("my.hello", true).unwrap();
        app.plugins_window.confirm_enable = None;
        let mut rewrite = tequila_format::json::parse(write("my.hello", &[("main.py", main)]).as_bytes()).unwrap();
        if let Value::Object(map) = &mut rewrite {
            map.insert("ask".into(), Value::Bool(true));
        }
        let rewritten = value(&mut app, &to_string(&rewrite));
        assert_eq!(rewritten.get("enabled").and_then(Value::as_bool), Some(false));
        assert!(!app.plugins.is_enabled("my.hello"), "changed code was left on without asking");
        assert_eq!(app.plugins_window.confirm_enable.as_deref(), Some("my.hello"));
        // Without `ask` - an AI app the person connected with full access -
        // a plugin that is on stays on, restarting with the new code.
        app.plugins.set_enabled("my.hello", true).unwrap();
        value(&mut app, &write("my.hello", &[("main.py", main)]));
        assert!(app.plugins.is_enabled("my.hello"));

        let log = value(&mut app, r#"{"id":1,"op":"plugin","action":"log","plugin":"my.hello"}"#);
        assert_eq!(log.get("total").and_then(Value::as_f64), Some(0.0));
        assert!(failure(&mut app, r#"{"id":1,"op":"plugin","action":"log","plugin":"my.nobody"}"#).contains("no plugin"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
