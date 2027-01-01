//! The Render window's Command line section: this project's render as a line
//! to paste into a terminal, a script or a scheduled task, for a render with
//! no window open.
//!
//! The line opens the *file*, so it renders the project as last saved with
//! nothing more to say than where the picture goes: size, samples, camera,
//! lighting and look are all in there (`crates/tequila-cli`). What a saved
//! project cannot tell the command line - it writes PNG and JPEG, whole
//! pictures only - is said under the line rather than discovered in the
//! result.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use tequila_format::output::{expand_template, NameFields};
use tequila_format::short_command::{self, Status};
use tequila_scene::render::{OutputFormat, RenderSettings};

/// What the line renders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum What {
    #[default]
    View,
    Snapshots,
    Configurations,
    /// The turntable's frames, first and last.
    Frames(u32, u32),
}

impl What {
    fn label(self) -> &'static str {
        match self {
            What::View => "This view",
            What::Snapshots => "Every Snapshot",
            What::Configurations => "Every configuration",
            What::Frames(..) => "Turntable frames",
        }
    }

    fn same_kind(self, other: What) -> bool {
        self.label() == other.label()
    }
}

/// The file the line writes: the Render window's own name for it, the part
/// that differs from one picture to the next left for the renderer to fill.
fn output(folder: &Path, settings: &RenderSettings, fields: &NameFields, what: What) -> String {
    let own = |text: &str| text.to_string();
    let (fields, token) = match what {
        What::View => (fields.clone(), None),
        // A Snapshot has a camera and a product of its own.
        What::Snapshots => (NameFields { studio: own("{view}"), camera: own("{camera}"), product: own("{product}"), ..fields.clone() }, Some("{view}")),
        What::Configurations => (NameFields { configuration: own("{configuration}"), ..fields.clone() }, Some("{configuration}")),
        What::Frames(..) => (NameFields { frame: None, ..fields.clone() }, Some("{frame}")),
    };
    let mut name = expand_template(&settings.filename_template, &fields);
    if let Some(token) = token.filter(|token| !name.contains(token)) {
        name = format!("{name}_{token}");
    }
    let extension = if settings.format == OutputFormat::Jpeg { "jpg" } else { "png" };
    let path = folder.join(format!("{name}.{extension}"));
    // As the window's own renders: a picture already there is kept.
    let path = if what == What::View { tequila_format::output::first_free(path) } else { path };
    path.to_string_lossy().into_owned()
}

/// The whole line. `program` is `tequila` where that is set up, else the
/// full path of the command-line renderer.
pub fn line(program: &str, project: &Path, output: &str, what: What, windows: bool) -> String {
    let mut line = word(program, windows);
    // PowerShell takes a quoted word for text to print, not a program to run.
    if windows && !line.starts_with(program) {
        line.insert_str(0, "& ");
    }
    line.push_str(&format!(" {} -o {}", word(&project.to_string_lossy(), windows), word(output, windows)));
    match what {
        What::View => {}
        What::Snapshots => line.push_str(" --all-studios"),
        What::Configurations => line.push_str(" --all-configurations"),
        What::Frames(first, last) => line.push_str(&format!(" --frames {first}-{last}")),
    }
    line
}

/// `text` as one word: as it is where nothing in it means anything to a
/// shell, else quoted, for PowerShell and the Command Prompt alike on
/// Windows.
fn word(text: &str, windows: bool) -> String {
    let plain = |c: char| c.is_alphanumeric() || "/._-+:".contains(c) || (windows && c == '\\');
    if !text.is_empty() && text.chars().all(plain) {
        text.to_string()
    } else if !windows {
        short_command::quoted(text)
    } else if text.contains(['$', '`']) {
        // PowerShell fills these in between double quotes, and not between
        // single ones, which the Command Prompt does not know.
        format!("'{}'", text.replace('\'', "''"))
    } else {
        format!("\"{text}\"")
    }
}

/// What these settings ask for that the command line leaves out.
fn left_out(settings: &RenderSettings) -> Vec<String> {
    let mut out = Vec::new();
    if !matches!(settings.format, OutputFormat::Png | OutputFormat::Jpeg) {
        out.push(format!("{} (it writes PNG)", settings.format.label()));
    }
    if settings.region.is_some() {
        out.push("the region (it renders the whole picture)".into());
    }
    if settings.effective_write_passes() {
        out.push("render passes".into());
    }
    if !settings.layers.is_empty() {
        out.push("render layers".into());
    }
    if settings.write_xmp || settings.write_text_metadata {
        out.push("sidecar files".into());
    }
    out
}

/// A name for the program a person starts a line in.
fn terminal() -> &'static str {
    if cfg!(target_os = "macos") {
        "Terminal"
    } else if cfg!(windows) {
        "Windows Terminal or PowerShell"
    } else {
        "a terminal"
    }
}

#[derive(Default)]
pub struct CommandLinePanel {
    what: What,
    /// When the line was last copied, to say so for a moment.
    copied: Option<f64>,
    /// What `tequila` does, and when that was looked at: it is a file, and
    /// this is drawn sixty times a second.
    status: Option<(Status, f64)>,
    /// The short command being set up. On a Mac that can wait on a password.
    installing: Option<Receiver<Result<(), String>>>,
    problem: Option<String>,
}

/// What the section needs to know of the project.
pub struct Subject<'a> {
    pub project: Option<&'a Path>,
    pub unsaved: bool,
    pub settings: &'a RenderSettings,
    pub folder: &'a Path,
    pub fields: NameFields,
    pub snapshots: usize,
    pub configurations: bool,
    pub frames: Option<(u32, u32)>,
    /// The command-line renderer, when it is there, and where `tequila`
    /// goes ([`short_command::place`]).
    pub program: Option<PathBuf>,
    pub place: Option<PathBuf>,
}

impl CommandLinePanel {
    pub fn ui(&mut self, ui: &mut egui::Ui, subject: &Subject) {
        crate::theme::note(ui, format!("Renders this project without opening Tequila. Paste the line into {}.", terminal()));
        let Some(project) = subject.project else {
            crate::theme::note(ui, "Save the project first: the line opens its file.");
            return;
        };
        let Some(program) = subject.program.as_deref() else {
            crate::theme::note(ui, "The command-line renderer, tequila-cli, is missing from beside Tequila. Installing Tequila again brings it back.");
            return;
        };

        let mut choices = vec![What::View];
        if subject.snapshots > 0 {
            choices.push(What::Snapshots);
        }
        if subject.configurations {
            choices.push(What::Configurations);
        }
        if let Some((first, last)) = subject.frames {
            choices.push(What::Frames(first, last));
        }
        // The kind chosen, with today's frames - or the view, once what was
        // chosen is no longer in the project.
        self.what = choices.iter().copied().find(|c| c.same_kind(self.what)).unwrap_or_default();
        if choices.len() > 1 {
            egui::ComboBox::from_id_salt("command-line-what").selected_text(self.what.label()).show_ui(ui, |ui| {
                for choice in choices {
                    ui.selectable_value(&mut self.what, choice, choice.label());
                }
            });
        }

        let now = ui.input(|i| i.time);
        let status = self.status(subject.place.as_deref(), program, now);
        let shown = if status == Status::Ready { "tequila".to_string() } else { program.to_string_lossy().into_owned() };
        let output = output(subject.folder, subject.settings, &subject.fields, self.what);
        let line = line(&shown, project, &output, self.what, cfg!(windows));

        egui::Frame::none().fill(ui.visuals().extreme_bg_color).rounding(6.0).inner_margin(egui::Margin::same(8.0)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(egui::Label::new(egui::RichText::new(&line).small().monospace()).wrap());
        });
        let just = self.copied.is_some_and(|at| now - at < 2.0);
        if ui.button(if just { "Copied" } else { "Copy command" }).clicked() {
            ui.ctx().copy_text(line);
            self.copied = Some(now);
        }
        if just {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
        }

        if subject.unsaved {
            ui.label(egui::RichText::new("You have unsaved changes. The line renders the project as last saved.").small().color(crate::theme::p().accent));
        }
        let left_out = left_out(subject.settings);
        if !left_out.is_empty() {
            crate::theme::note(ui, format!("Left out without the window: {}.", left_out.join(", ")));
        }
        self.short_command(ui, status, program, subject.place.as_deref());
    }

    fn status(&mut self, place: Option<&Path>, program: &Path, now: f64) -> Status {
        if let Some((status, _)) = self.status.as_ref().filter(|(_, at)| (0.0..1.0).contains(&(now - at))) {
            return status.clone();
        }
        let status = place.map_or(Status::Taken, |place| short_command::status(place, program));
        self.status = Some((status.clone(), now));
        status
    }

    /// The offer to have `tequila` in place of the whole path.
    fn short_command(&mut self, ui: &mut egui::Ui, status: Status, program: &Path, place: Option<&Path>) {
        if let Some(done) = self.installing.as_ref().and_then(|r| r.try_recv().ok()) {
            self.installing = None;
            self.status = None;
            self.problem = done.err();
        }
        let Some(place) = place.filter(|_| matches!(status, Status::Missing | Status::Another)) else { return };
        let mut hover = format!("Adds one small file, {}, so you can type tequila in any terminal instead of the whole path.", place.display());
        if cfg!(target_os = "macos") {
            hover.push_str(" macOS may ask for your password.");
        }
        let busy = self.installing.is_some();
        if ui.add_enabled(!busy, egui::Button::new("Shorten it to \u{201c}tequila\u{201d}\u{2026}")).on_hover_text(hover).clicked() {
            let (send, receive) = std::sync::mpsc::channel();
            let (program, place, ctx) = (program.to_path_buf(), place.to_path_buf(), ui.ctx().clone());
            self.problem = None;
            self.installing = Some(receive);
            std::thread::spawn(move || {
                send.send(short_command::install(&place, &program)).ok();
                ctx.request_repaint();
            });
        }
        if let Some(problem) = &self.problem {
            crate::theme::note(ui, format!("The short command was not set up: {problem}."));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields() -> NameFields {
        NameFields { project: "Shoe".into(), camera: "Hero 3/4".into(), date: "2027-01-01".into(), ..Default::default() }
    }

    #[test]
    fn a_line_is_what_a_person_would_type() {
        let project = Path::new("/Users/me/shoe.tequila");
        assert_eq!(line("tequila", project, "/Users/me/shoe.png", What::View, false), "tequila /Users/me/shoe.tequila -o /Users/me/shoe.png");
        assert_eq!(
            line("/Applications/Tequila.app/Contents/MacOS/tequila-cli", Path::new("/a b/it's.tequila"), "/a b/{view}.png", What::Snapshots, false),
            r"/Applications/Tequila.app/Contents/MacOS/tequila-cli '/a b/it'\''s.tequila' -o '/a b/{view}.png' --all-studios"
        );
        assert_eq!(line("tequila", project, "/f_{frame}.png", What::Frames(0, 35), false), "tequila /Users/me/shoe.tequila -o '/f_{frame}.png' --frames 0-35");
    }

    #[test]
    fn a_windows_line_works_in_powershell_and_the_command_prompt() {
        let project = Path::new(r"C:\My Work\shoe.tequila");
        assert_eq!(line("tequila", project, r"C:\out\a.png", What::View, true), r#"tequila "C:\My Work\shoe.tequila" -o C:\out\a.png"#);
        // A program with a space in its path has to be called, in PowerShell.
        assert_eq!(line(r"C:\My Apps\tequila-cli.exe", Path::new(r"C:\a.tequila"), r"C:\a.png", What::View, true), r#"& "C:\My Apps\tequila-cli.exe" C:\a.tequila -o C:\a.png"#);
        assert_eq!(word(r"C:\cost $5's.png", true), r"'C:\cost $5''s.png'");
        assert_eq!(word(r"C:\{configuration}.png", true), r#""C:\{configuration}.png""#);
    }

    /// The names the window would give, with what changes from one picture
    /// to the next left for the renderer.
    #[test]
    fn each_picture_of_many_gets_a_name_of_its_own() {
        let folder = std::env::temp_dir().join("tequila-no-such-folder");
        let settings = RenderSettings { filename_template: "{project}_{camera}_{date}".into(), ..Default::default() };
        let name = |what| Path::new(&output(&folder, &settings, &fields(), what)).file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(name(What::View), "Shoe_Hero 3-4_2027-01-01.png");
        assert_eq!(name(What::Snapshots), "Shoe_{camera}_2027-01-01_{view}.png");
        assert_eq!(name(What::Configurations), "Shoe_Hero 3-4_2027-01-01_{configuration}.png");
        assert_eq!(name(What::Frames(0, 3)), "Shoe_Hero 3-4_2027-01-01_{frame}.png");
        let named = RenderSettings { filename_template: "{view} of {project}".into(), format: OutputFormat::Jpeg, ..Default::default() };
        assert!(output(&folder, &named, &fields(), What::Snapshots).ends_with("{view} of Shoe.jpg"));
    }

    #[test]
    fn what_the_command_line_leaves_out_is_said() {
        let plain = RenderSettings { write_xmp: false, write_text_metadata: false, ..Default::default() };
        assert!(left_out(&plain).is_empty(), "{:?}", left_out(&plain));
        let exr = RenderSettings { format: OutputFormat::Exr, write_passes: true, ..plain };
        assert_eq!(left_out(&exr), ["EXR (it writes PNG)", "render passes"]);
    }

    /// One frame of the section; what it says, each with its middle, and
    /// what it copied.
    fn frame(ctx: &egui::Context, panel: &mut CommandLinePanel, subject: &Subject, time: f64, events: Vec<egui::Event>) -> (Vec<(String, egui::Pos2)>, String) {
        let input = egui::RawInput { time: Some(time), events, screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(420.0, 900.0))), ..Default::default() };
        let out = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| panel.ui(ui, subject));
        });
        let said = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some((t.galley.text().to_string(), t.pos + t.galley.size() / 2.0)),
                _ => None,
            })
            .collect();
        (said, out.platform_output.copied_text)
    }

    fn click(ctx: &egui::Context, panel: &mut CommandLinePanel, subject: &Subject, time: f64, button: &str) -> String {
        let (said, _) = frame(ctx, panel, subject, time, vec![]);
        let at = said.iter().find(|(text, _)| text.contains(button)).unwrap_or_else(|| panic!("no {button:?} in {said:?}")).1;
        let press = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        frame(ctx, panel, subject, time + 0.02, vec![egui::Event::PointerMoved(at), press(true)]);
        frame(ctx, panel, subject, time + 0.04, vec![press(false)]).1
    }

    /// The two buttons, clicked: the line shown is the line copied, and
    /// once `tequila` is set up the line begins with it.
    #[test]
    fn copying_gives_the_line_and_shortening_makes_it_short() {
        let folder = std::env::temp_dir().join(format!("tequila-command-line-panel-{}", std::process::id()));
        std::fs::remove_dir_all(&folder).ok();
        let settings = RenderSettings::default();
        let (project, program, place) = (folder.join("shoe.tequila"), folder.join("tequila-cli"), folder.join("bin").join("tequila"));
        let mut subject = Subject {
            project: None,
            unsaved: false,
            settings: &settings,
            folder: &folder,
            fields: fields(),
            snapshots: 0,
            configurations: false,
            frames: None,
            program: Some(program.clone()),
            place: Some(place.clone()),
        };
        let (ctx, mut panel) = (egui::Context::default(), CommandLinePanel::default());
        let says = |said: &[(String, egui::Pos2)], what: &str| said.iter().any(|(text, _)| text.contains(what));

        // Nothing to copy until there is a file to open.
        let (said, _) = frame(&ctx, &mut panel, &subject, 1.0, vec![]);
        assert!(says(&said, "Save the project first") && !says(&said, "Copy command"), "{said:?}");

        subject.project = Some(&project);
        let copied = click(&ctx, &mut panel, &subject, 2.0, "Copy command");
        assert!(copied.contains("tequila-cli") && copied.contains("shoe.tequila") && copied.contains(" -o "), "{copied}");
        let (said, _) = frame(&ctx, &mut panel, &subject, 2.1, vec![]);
        assert!(says(&said, &copied) && says(&said, "Copied") && !says(&said, "unsaved"), "{said:?}");

        subject.unsaved = true;
        click(&ctx, &mut panel, &subject, 5.0, "Shorten it");
        for _ in 0..200 {
            if short_command::status(&place, &program) == Status::Ready {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let (said, _) = frame(&ctx, &mut panel, &subject, 8.0, vec![]);
        assert!(says(&said, "unsaved") && !says(&said, "Shorten it"), "{said:?}");
        let copied = click(&ctx, &mut panel, &subject, 9.0, "Copy command");
        assert!(copied.starts_with("tequila "), "{copied}");
        std::fs::remove_dir_all(&folder).ok();
    }
}
