//! The material library browser (`docs/04-UX-SPEC.md` §9).
//!
//! ## Thumbnails are rendered, and rendered lazily
//!
//! §9 asks for previews "rendered by the actual renderer ... generated lazily on
//! first display, cached ... keyed by content hash". Both halves matter and they
//! pull against each other.
//!
//! Rendering them for real is what makes a thumbnail a promise rather than an
//! illustration — a library of approximations teaches people to ignore it and
//! apply materials one at a time to find out what they look like. But path
//! tracing sixty spheres the moment a window opens is a visible stall, and a
//! browser that hitches when you scroll is worse than one with plain swatches.
//!
//! The library's own presets ship with their thumbnails, rendered with the
//! release (`thumbnails/look-N` beside them), so opening the shelf for the
//! first time renders nothing: three hundred spheres path traced on the
//! user's machine, the best part of an hour of a core, was the first
//! session's shelf going grey a screenful at a time.
//!
//! Anything else - the user's own materials, a plugin's, a preset changed
//! since its thumbnail was made - is rendered by one worker in the
//! background (`previews`), the tiles on screen first, then the rest of the
//! shelf, whether or not the window is drawing. The UI only uploads finished
//! pictures. Every preview is cached by content hash, in memory and on disk
//! for every later launch. Pending tiles show a neutral placeholder.

use eframe::egui;
use tequila_format::library::{self, LibraryEntry};
use tequila_materials::openpbr::Material;
use tequila_render_core::environment::Environment;
use tequila_render_cpu::{Device, PreviewSettings};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

/// How long a frame may spend reading kept thumbnails from disk before it
/// leaves the rest for the next, so opening the library never hitches.
const DISK_BUDGET: std::time::Duration = std::time::Duration::from_millis(8);

/// The browser's width as it first opens, and the narrowest its edge drags
/// to: narrower, the row of filters runs out of room.
pub const PANEL_WIDTH: f32 = 260.0;

/// The widest the browser's edge drags to: six thumbnails across at the
/// usual preview size, thirteen at the smallest.
pub const MAX_PANEL_WIDTH: f32 = 720.0;

/// What a browser dragged wide leaves the viewport, at the least.
const VIEWPORT_KEEPS: f32 = 480.0;

/// The browser's side panel's name, which egui keeps its width under.
const PANEL_ID: &str = "library";

/// The widths the browser's edge drags between, in a window leaving the
/// browser and the viewport `room` points between them.
pub fn width_range(room: f32) -> egui::Rangef {
    egui::Rangef::new(PANEL_WIDTH, (room - VIEWPORT_KEEPS).clamp(PANEL_WIDTH, MAX_PANEL_WIDTH))
}

/// The browser's side panel at `width`, the width it was left at, held to
/// what the window leaves the viewport; and what it is shown at.
///
/// It was a fixed width, and that was a guarantee: a resizable egui panel
/// takes the width of what it drew the frame before, so contents asking for
/// a little more widened it a little more each frame, until the viewport
/// had nothing left. Its edge drags now, and the guarantee is kept another
/// way: the panel is told its width every frame, and takes a new one only
/// while its edge is being dragged ([`keep_dragged_width`]). Whatever its
/// contents draw, it stays as wide as it was put.
pub fn panel(ctx: &egui::Context, width: f32) -> (egui::SidePanel, Shown) {
    let range = width_range(ctx.available_rect().width());
    let shown = Shown { width: width.clamp(range.min, range.max), range };
    let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(shown.width, 1.0));
    ctx.data_mut(|d| d.insert_persisted(egui::Id::new(PANEL_ID), egui::containers::panel::PanelState { rect }));
    (egui::SidePanel::left(PANEL_ID).resizable(true).width_range(range).default_width(shown.width), shown)
}

/// The width the browser's panel is shown at this frame, and the widths
/// its edge drags between.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shown {
    pub width: f32,
    range: egui::Rangef,
}

/// Keep the width the browser's edge is being dragged to, the panel drawn
/// at `drawn`: where the pointer is, as egui measures it, and not the
/// width of what was drawn in it. A browser held narrower by a narrower
/// window is not being dragged, and keeps its width for when the window
/// is wide again.
pub fn keep_dragged_width(ctx: &egui::Context, width: &mut f32, drawn: egui::Rect, shown: Shown) {
    // egui's name for a side panel's edge (`containers/panel.rs`): a test
    // drags it, and fails if egui calls it something else.
    let edge = egui::Id::new(PANEL_ID).with("__resize");
    if ctx.dragged_id() != Some(edge) {
        return;
    }
    if let Some(at) = ctx.input(|i| i.pointer.interact_pos()) {
        *width = (at.x - drawn.left()).clamp(shown.range.min, shown.range.max);
    }
}

/// A virtual folder, in the order §9 lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Shelf {
    #[default]
    All,
    Favorites,
    Recent,
    /// Materials already in the open document.
    InProject,
    /// The user's own: the ones they made, imported or copied.
    Mine,
}

impl Shelf {
    pub const ALL: [Shelf; 5] = [
        Shelf::All,
        Shelf::Mine,
        Shelf::Favorites,
        Shelf::Recent,
        Shelf::InProject,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Shelf::All => "All",
            Shelf::Favorites => "Favorites",
            Shelf::Recent => "Recent",
            Shelf::InProject => "In project",
            Shelf::Mine => "Mine",
        }
    }
}

/// What the user picked, for the caller to act on. Entries are named by
/// their file: an index would point at another entry the moment the
/// library is read again.
#[derive(Clone, Debug)]
pub enum LibraryAction {
    /// Remove a user entry, asked and confirmed. The browser has already
    /// checked it is the user's own; the guard in `tequila-format` checks
    /// again.
    Delete(String),
    /// Make a material, as the New material dialog describes it.
    Create(Box<crate::library_dialogs::NewMaterial>),
    /// A copy in the user's own library, to change.
    Duplicate(String),
    /// New name, category and tags for one of the user's own.
    EditDetails(crate::library_dialogs::Details),
    /// One of the user's own, replaced by the selected part's material.
    UpdateFromSelection(String),
    /// A material package of an entry, to save somewhere.
    Export(String),
    /// A material file, into the user's library.
    ImportFile,
    /// The user's library folder, opened.
    OpenFolder,
    /// Apply to the current selection (§3.3: double-click with a selection).
    ApplyToSelection(Box<LibraryEntry>),
    /// A drag began; the viewport handles the drop.
    BeganDrag(Box<LibraryEntry>),
    /// Make materials from a downloaded texture pack: `true` to pick a
    /// folder, `false` a ZIP or one of its maps.
    ImportTexturePack(bool),
    /// Make a material from an Adobe Substance file, with its settings.
    ImportSubstance,
    /// Something asked of the Studios section.
    Studio(crate::studio_shelf::StudioAction),
}

/// What the browser shows: materials, or whole studios.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Section {
    #[default]
    Materials,
    Studios,
}

/// How the shelf shows its materials.
///
/// One size of thumbnail suited nobody all the time: three hundred
/// materials are a long scroll two across, a name is what is looked for as
/// often as a look, and choosing between two blues wants to know what
/// each is made of.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum View {
    /// A grid of pictures with their names: the look first.
    #[default]
    Thumbnails,
    /// Small pictures alone, many across: the whole shelf at a glance,
    /// each name in its tooltip.
    Icons,
    /// A line each - a swatch, the name, what it is: the name first.
    List,
    /// A row each with the picture large beside the name, what it is, its
    /// category and whose it is.
    Cards,
}

impl View {
    pub const ALL: [View; 4] = [View::Thumbnails, View::Icons, View::List, View::Cards];

    /// Its name in the settings and a script.
    pub fn key(self) -> &'static str {
        match self {
            View::Thumbnails => "thumbnails",
            View::Icons => "icons",
            View::List => "list",
            View::Cards => "cards",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            View::Thumbnails => "Thumbnails",
            View::Icons => "Icons",
            View::List => "List",
            View::Cards => "Cards",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            View::Thumbnails => "Pictures with their names",
            View::Icons => "Small pictures, many across: the whole shelf at a glance",
            View::List => "A line each: the most names on screen",
            View::Cards => "A row each, with what the material is and whose",
        }
    }

    pub fn from_key(key: &str) -> Option<View> {
        View::ALL.into_iter().find(|v| v.key().eq_ignore_ascii_case(key.trim()))
    }

    /// How many across, how wide each is and how tall a row, in a shelf
    /// `width` wide whose thumbnails are set to `thumbnail` points.
    fn layout(self, width: f32, thumbnail: f32, label: f32) -> Layout {
        let share = |columns: usize| ((width - GAP * (columns as f32 - 1.0)) / columns as f32).floor();
        let grid = |each: f32, label: f32| {
            let columns = columns_for(width, each);
            let size = share(columns).max(24.0);
            Layout { columns, size, row: size + label, picture: size }
        };
        // A list and the cards are one across in the browser as it opens,
        // and share a browser dragged wide enough for two out between them.
        let lines = |least: f32, row: f32, picture: f32| {
            let columns = across(width, least);
            Layout { columns, size: share(columns), row, picture }
        };
        match self {
            View::Thumbnails => grid(thumbnail, 4.0 + label),
            View::Icons => grid(ICON, 0.0),
            View::List => lines(LIST_LEAST, LIST_ROW, LIST_ROW - 6.0),
            View::Cards => lines(CARD_LEAST, CARD_ROW, CARD_ROW - 12.0),
        }
    }
}

/// A view's measurements: tiles across, a tile's width, a row's height and
/// the side of the picture in it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Layout {
    columns: usize,
    size: f32,
    row: f32,
    picture: f32,
}

/// The space between tiles, and between rows of them.
const GAP: f32 = 8.0;
/// An icon's side, about: the tiles share the width out.
const ICON: f32 = 40.0;
/// The height of a line of the list, and of a card.
const LIST_ROW: f32 = 32.0;
const CARD_ROW: f32 = 72.0;
/// The narrowest a line of the list and a card are drawn, side by side in
/// a wide browser.
const LIST_LEAST: f32 = 220.0;
const CARD_LEAST: f32 = 260.0;

pub struct LibraryTab {
    entries: Vec<LibraryEntry>,
    /// Each entry's [`entry_key`], worked out when the entries are read.
    ///
    /// Asked for every tile on every frame, and not cheap: it formats every
    /// parameter of the material and hashes its whole graph. Done per frame
    /// it was most of the application's frame time — 16 of 17 ms with the
    /// procedural library open.
    keys: Vec<u64>,
    problems: Vec<String>,
    query: String,
    shelf: Shelf,
    category: Option<String>,
    /// What the materials shown are for, one of `library::USES`.
    use_: Option<&'static str>,
    favorites: BTreeSet<String>,
    recent: Vec<String>,
    /// Where the two shelves are kept between launches; none in a test.
    /// Kept in memory only, they were empty after every restart and every
    /// update.
    shelf_files: Option<ShelfFiles>,
    /// Rendered previews, keyed by the material's content.
    thumbnails: HashMap<u64, egui::TextureHandle>,
    /// How many pixels across a tile is drawn, so how many its preview is
    /// rendered at ([`tile_pixels`]).
    tile_pixels: usize,
    /// The tiles on screen still waiting for a preview, last first.
    queued: Vec<usize>,
    /// The worker that makes previews, in the background.
    previews: crate::previews::Previews,
    /// Where the library's shipped thumbnails are for this look, if it has
    /// any; none in a test that renders its own.
    shipped: Option<std::path::PathBuf>,
    /// Each entry's shipped thumbnail, when it has one made from it as it is.
    shipped_files: Vec<Option<std::path::PathBuf>>,
    /// Counted up whenever the entries are read again.
    generation: u64,
    /// What the worker was last given: the keys of the tiles on screen, and
    /// the generation and tile size the rest of the shelf was queued for.
    sent: (Vec<u64>, Option<(u64, usize)>),
    /// Whether the rest of the shelf is made in the background too. Off in
    /// the tests, which would otherwise path trace the whole library.
    background: bool,
    device: Option<Arc<Device>>,
    environment: Arc<Environment>,
    /// Thumbnails kept from earlier launches.
    disk: Arc<crate::thumbnail::DiskCache>,
    pub thumbnail_size: f32,
    /// How the shelf is shown (Preferences keeps it).
    pub view: View,
    new_material: crate::library_dialogs::NewMaterialDialog,
    details: crate::library_dialogs::DetailsDialog,
    confirm_delete: crate::library_dialogs::ConfirmDelete,
    /// When the user's folder was last looked at, and what was in it: a
    /// preset dropped into the folder by hand, or by another copy of the
    /// application, shows up without a restart.
    watched: (std::time::Instant, u64),
    /// The user's own folder, read beside the standard library:
    /// [`user_library_path`], or for a test a folder of its own, so that what
    /// a person has saved on the computer running it is not on its shelf.
    mine: std::path::PathBuf,
    /// The enabled plugins' material folders, and the plugins' names.
    plugin_folders: Vec<(std::path::PathBuf, String)>,
    pub section: Section,
    /// Studio presets, the other section.
    pub studios: crate::studio_shelf::StudioShelf,
    /// How wide the browser's panel was dragged (Preferences keeps it).
    pub width: f32,
}

impl LibraryTab {
    pub fn new(environment: Arc<Environment>) -> LibraryTab {
        let mut tab = LibraryTab::with_cache(environment, Arc::new(crate::thumbnail::DiskCache::persistent()));
        tab.keep_shelves(ShelfFiles::beside_library());
        tab
    }

    /// Read the Favorites and Recent shelves from `files`, and write them
    /// back there whenever they change.
    pub fn keep_shelves(&mut self, files: ShelfFiles) {
        self.favorites = read_names(&files.favorites).into_iter().collect();
        self.recent = read_names(&files.recent);
        self.recent.truncate(RECENT);
        self.shelf_files = Some(files);
    }

    fn toggle_favorite(&mut self, name: &str) {
        if !self.favorites.remove(name) {
            self.favorites.insert(name.to_string());
        }
        if let Some(files) = &self.shelf_files {
            write_names(&files.favorites, self.favorites.iter());
        }
    }

    /// The same, keeping thumbnails in `disk`.
    pub fn with_cache(environment: Arc<Environment>, disk: Arc<crate::thumbnail::DiskCache>) -> LibraryTab {
        LibraryTab::reading(environment, disk, user_library_path())
    }

    /// The same, the user's own materials read from `mine`.
    fn reading(environment: Arc<Environment>, disk: Arc<crate::thumbnail::DiskCache>, mine: std::path::PathBuf) -> LibraryTab {
        let (mut entries, mut problems) =
            library::read_directory_from(&standard_library_path(), library::Source::Standard);
        // The user's own, appended and then sorted with the rest — one shelf,
        // not two. A material somebody saved is a material, and putting it in
        // a separate list would mean remembering which list a thing is in
        // before being able to look for it.
        let (own, mut own_problems) = library::read_directory_from(&mine, library::Source::User);
        entries.extend(own);
        problems.append(&mut own_problems);
        library::sort(&mut entries);
        let mut tab = LibraryTab {
            keys: entries.iter().map(entry_key).collect(),
            entries,
            problems,
            query: String::new(),
            shelf: Shelf::All,
            category: None,
            use_: None,
            favorites: BTreeSet::new(),
            recent: Vec::new(),
            shelf_files: None,
            thumbnails: HashMap::new(),
            tile_pixels: 96,
            queued: Vec::new(),
            previews: Default::default(),
            shipped: shipped_folder(),
            shipped_files: Vec::new(),
            generation: 0,
            sent: (Vec::new(), None),
            background: true,
            device: Device::shared().ok(),
            environment,
            disk,
            thumbnail_size: 96.0,
            view: View::default(),
            new_material: Default::default(),
            details: Default::default(),
            confirm_delete: Default::default(),
            watched: (std::time::Instant::now(), folder_signature(&mine)),
            mine,
            plugin_folders: Vec::new(),
            section: Section::Materials,
            studios: Default::default(),
            width: PANEL_WIDTH,
        };
        tab.find_shipped();
        tab
    }

    /// Which entries have a thumbnail shipped with the library that was made
    /// from them as they are now.
    fn find_shipped(&mut self) {
        let folder = self.shipped.clone();
        self.shipped_files = self
            .entries
            .iter()
            .map(|entry| {
                let folder = folder.as_ref()?;
                if entry.source != library::Source::Standard {
                    return None;
                }
                let path = std::path::Path::new(&entry.path);
                let preset = std::fs::read(path).ok()?;
                let file = folder.join(crate::thumbnail::shipped_name(path.file_stem()?.to_str()?, &preset));
                file.is_file().then_some(file)
            })
            .collect();
    }

    /// Entry `index`'s shipped thumbnail, `pixels` across, if it has one at
    /// least that large.
    fn shipped_image(&self, index: usize, pixels: usize) -> Option<egui::ColorImage> {
        if pixels > crate::thumbnail::SHIPPED_PIXELS {
            return None;
        }
        let file = self.shipped_files.get(index)?.as_ref()?;
        crate::thumbnail::load_png(file).map(|image| crate::thumbnail::fit(image, pixels))
    }

    /// The picture the library has of entry `index`, small: the one shipped
    /// with it, or one kept from an earlier launch. For the Material Graph
    /// editor's browser, which lists the library beside its nodes.
    pub fn small_picture(&self, index: usize) -> Option<egui::ColorImage> {
        const PIXELS: usize = 40;
        let kept = || {
            let key = *self.keys.get(index)?;
            self.disk.load(crate::thumbnail::sized_key(key, self.tile_pixels)).map(|image| crate::thumbnail::fit(image, PIXELS))
        };
        self.shipped_image(index, PIXELS).or_else(kept)
    }

    /// What the worker needs to make entry `index`'s preview with `settings`.
    fn job(&self, index: usize, settings: PreviewSettings) -> crate::previews::Job {
        let entry = &self.entries[index];
        crate::previews::Job {
            key: self.keys[index],
            disk_key: crate::thumbnail::sized_key(self.keys[index], settings.size),
            graph: entry.graph.clone(),
            pictures: entry.textures.clone(),
            // A strip's braid or rib at its true size, not stretched round
            // the ball.
            settings: PreviewSettings { uv_unit: entry.preview_uv_unit, ..settings },
            shipped: self.shipped_files.get(index).cloned().flatten(),
        }
    }

    /// Read the studio presets again, the next time they are shown.
    pub fn reload_studios(&mut self) {
        self.studios.reload();
    }

    /// The enabled plugins' materials: read again when the set changes.
    pub fn set_plugin_folders(&mut self, folders: Vec<(std::path::PathBuf, String)>) {
        if folders != self.plugin_folders {
            self.plugin_folders = folders;
            self.reload();
        }
    }

    /// Open the New material dialog.
    pub fn new_material(&mut self, selected: Option<&crate::library_dialogs::Selected>) {
        self.new_material.open(selected);
    }

    /// Open the details dialog on the entry saved at `path`.
    pub fn edit(&mut self, path: &str) {
        if let Some(entry) = self.entries.iter().find(|e| e.path == path) {
            self.details.open(entry);
        }
    }

    /// Show the user's own materials.
    pub fn show_mine(&mut self) {
        self.shelf = Shelf::Mine;
        self.category = None;
        self.use_ = None;
        self.query.clear();
    }

    /// Re-read the user's folder if what is in it changed, at most every
    /// couple of seconds - a directory listing, not a re-read, when nothing
    /// did.
    pub fn watch(&mut self) {
        if self.watched.0.elapsed() < std::time::Duration::from_secs(2) {
            return;
        }
        let signature = folder_signature(&self.mine);
        if signature != self.watched.1 {
            self.reload();
        }
        self.watched = (std::time::Instant::now(), signature);
    }

    pub fn entries(&self) -> &[LibraryEntry] {
        &self.entries
    }

    /// Re-read both directories, keeping the thumbnails that are still valid.
    ///
    /// Called after the user's library changes on disk. The thumbnail cache is
    /// keyed by the material's *content*, so a re-read costs nothing for
    /// entries that did not change — which is all of them but one.
    pub fn reload(&mut self) {
        let (mut entries, mut problems) =
            library::read_directory_from(&standard_library_path(), library::Source::Standard);
        let (mine, mut mine_problems) = library::read_directory_from(&self.mine, library::Source::User);
        entries.extend(mine);
        problems.append(&mut mine_problems);
        // A plugin's materials, found by its name as well as their own.
        for (folder, plugin) in &self.plugin_folders {
            let (theirs, mut their_problems) = library::read_directory_from(folder, library::Source::Plugin);
            entries.extend(theirs.into_iter().map(|mut entry| {
                entry.tags.push(plugin.clone());
                entry
            }));
            problems.append(&mut their_problems);
        }
        library::sort(&mut entries);
        self.keys = entries.iter().map(entry_key).collect();
        self.entries = entries;
        self.problems = problems;
        self.queued.clear();
        self.generation += 1;
        self.find_shipped();
        self.watched = (std::time::Instant::now(), folder_signature(&self.mine));
    }

    /// Record that a material was applied, for the Recent shelf.
    pub fn note_used(&mut self, name: &str) {
        self.recent.retain(|n| n != name);
        self.recent.insert(0, name.to_string());
        self.recent.truncate(RECENT);
        if let Some(files) = &self.shelf_files {
            write_names(&files.recent, self.recent.iter());
        }
    }

    fn visible(&self, in_project: &BTreeSet<String>) -> Vec<usize> {
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.matches(&self.query))
            .filter(|(_, e)| self.category.as_ref().is_none_or(|c| &e.category == c))
            .filter(|(_, e)| self.use_.is_none_or(|u| e.is_for(u)))
            .filter(|(_, e)| match self.shelf {
                Shelf::All => true,
                Shelf::Favorites => self.favorites.contains(&e.name),
                Shelf::Recent => self.recent.contains(&e.name),
                Shelf::InProject => in_project.contains(&e.name),
                Shelf::Mine => e.source == library::Source::User,
            })
            .map(|(i, _)| i)
            .collect()
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        in_project: &BTreeSet<String>,
        selected: Option<&crate::library_dialogs::Selected>,
    ) -> Option<LibraryAction> {
        crate::theme::segmented(ui, &mut self.section, &[(Section::Materials, "Materials"), (Section::Studios, "Studios")]);
        ui.add_space(2.0);
        if self.section == Section::Studios {
            return self.studios.show(ui).map(LibraryAction::Studio);
        }
        let mut action = self.dialogs(ui.ctx(), selected);

        if !self.problems.is_empty() {
            // One bad preset must not leave the browser empty, but the person
            // who can fix it needs to know which one it was.
            ui.colored_label(
                crate::theme::p().busy,
                format!("{} preset(s) could not be loaded", self.problems.len()),
            )
            .on_hover_text(self.problems.join("\n"));
        }

        crate::theme::search_field(ui, &mut self.query, "Search materials");
        let shelves: Vec<(Shelf, &str)> = Shelf::ALL.iter().map(|s| (*s, s.label())).collect();
        crate::theme::segmented(ui, &mut self.shelf, &shelves);

        ui.horizontal(|ui| {
            // What it is and what it is for, side by side: a category, and a
            // use the library's tags name ("bags", "electronics"), each with
            // how many it holds, so an empty choice is not a surprise.
            // The row is theirs, half each; a long choice is cut short
            // rather than the row pushed past the panel.
            let half = ((ui.available_width() - ui.spacing().item_spacing.x) / 2.0).max(50.0);
            let count = |f: &dyn Fn(&LibraryEntry) -> bool| self.entries.iter().filter(|e| f(e)).count();
            // In egui a combo box's width is its least, and its label is cut
            // against the room left in the row: each gets a slot of its own.
            let slot = egui::vec2(half, ui.spacing().interact_size.y);
            let left_to_right = egui::Layout::left_to_right(egui::Align::Center);
            ui.allocate_ui_with_layout(slot, left_to_right, |ui| {
                ui.set_max_width(half);
                egui::ComboBox::from_id_salt("material-category")
                    .width(half)
                    .truncate()
                    .selected_text(self.category.as_deref().unwrap_or("All categories"))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.category, None, format!("All categories  {}", self.entries.len()));
                        for category in library::categories(&self.entries) {
                            let n = count(&|e: &LibraryEntry| e.category == category);
                            ui.selectable_value(&mut self.category, Some(category.clone()), format!("{category}  {n}"));
                        }
                    })
                    .response
                    .on_hover_text("What it is made of");
            });
            ui.allocate_ui_with_layout(slot, left_to_right, |ui| {
                ui.set_max_width(half);
                egui::ComboBox::from_id_salt("material-use")
                    .width(half)
                    .truncate()
                    .selected_text(self.use_.map(capitalised).unwrap_or_else(|| "Any use".into()))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.use_, None, "Any use");
                        for u in library::uses(&self.entries) {
                            let n = count(&|e: &LibraryEntry| e.is_for(u));
                            ui.selectable_value(&mut self.use_, Some(u), format!("{}  {n}", capitalised(u)));
                        }
                    })
                    .response
                    .on_hover_text("What it is used for");
            });
        });

        let visible = self.visible(in_project);
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new(format!("{} materials", visible.len()))
                    .size(11.0)
                    .color(crate::theme::p().text_faint),
            );
            // Right to left: the views at the end, then the settings and the
            // add button beside them.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                view_switch(ui, &mut self.view);
                ui.add_space(4.0);
                // The rest of the browser's settings, and the way in for
                // downloaded materials: the place people look for materials is
                // also the place they bring their own in.
                let new = crate::icons::tip(
                    crate::icons::button(ui, crate::icons::Icon::Plus, false, 30.0, egui::Sense::click()),
                    "New material",
                    "Start from a type, the selected part, a texture pack or a file",
                    "",
                );
                if new.clicked() {
                    self.new_material.open(selected);
                }
                let more = crate::icons::button(ui, crate::icons::Icon::More, false, 30.0, egui::Sense::click())
                    .on_hover_text("Preview size, your library's folder, and importing");
                let popup = ui.id().with("library-more");
                if more.clicked() {
                    ui.memory_mut(|m| m.toggle_popup(popup));
                }
                egui::popup::popup_below_widget(ui, popup, &more, egui::PopupCloseBehavior::CloseOnClickOutside, |ui| {
                    ui.set_min_width(200.0);
                    ui.set_max_width(240.0);
                    crate::theme::section(ui, "Previews");
                    ui.add(
                        crate::field::Slider::new(&mut self.thumbnail_size, 40.0..=128.0)
                            .text("Size")
                            .show_value(false),
                    );
                    crate::theme::section(ui, "Your library");
                    if crate::icons::labelled(ui, crate::icons::Icon::Upload, "Import a material file…", false).clicked() {
                        action = Some(LibraryAction::ImportFile);
                        ui.memory_mut(|m| m.close_popup());
                    }
                    if crate::icons::labelled(ui, crate::icons::Icon::FolderOpen, "Open the folder", false)
                        .on_hover_text("Presets dropped in here show up by themselves")
                        .clicked()
                    {
                        action = Some(LibraryAction::OpenFolder);
                        ui.memory_mut(|m| m.close_popup());
                    }
                    if crate::icons::labelled(ui, crate::icons::Icon::Refresh, "Read it again", false).clicked() {
                        self.reload();
                        ui.memory_mut(|m| m.close_popup());
                    }
                    crate::theme::section(ui, "Import texture pack");
                    if let Some(folder) = crate::texture_pack::menu(ui) {
                        action = Some(LibraryAction::ImportTexturePack(folder));
                        ui.memory_mut(|m| m.close_popup());
                    }
                    crate::theme::section(ui, "Substance material");
                    if crate::icons::labelled(ui, crate::icons::Icon::Package, "From an .sbsar or .sbs file…", false)
                        .on_hover_text("An Adobe Substance material with its settings, put on the selected parts. Its maps are rendered by Adobe's sbsrender when it is installed.")
                        .clicked()
                    {
                        action = Some(LibraryAction::ImportSubstance);
                        ui.memory_mut(|m| m.close_popup());
                    }
                });
            });
        });
        if visible.is_empty() {
            use crate::icons::Icon;
            use crate::theme::{hue, Hue};
            let (icon, colour, title, hint) = match self.shelf {
                Shelf::Favorites => (Icon::Star, hue(Hue::Amber), "No favorites yet", "Click the star on a material to keep it here."),
                Shelf::Recent => (Icon::Clock, hue(Hue::Sky), "Nothing applied yet", "Materials you drag onto a part show up here."),
                Shelf::InProject => (Icon::Package, hue(Hue::Blue), "None in this project", "Library materials on the model's parts show up here."),
                Shelf::Mine => (Icon::Plus, hue(Hue::Green), "None of your own yet", "Click + to make one from a type, a part, a texture pack or a file, or drop a .fsmat here."),
                Shelf::All => (Icon::SearchX, hue(Hue::Slate), "Nothing matches", "Try another word, or every category."),
            };
            crate::theme::empty_state(ui, icon, colour, title, hint);
            return action;
        }

        // The grid's width is the panel's, and never more than the widest
        // panel's.
        //
        // A resizable side panel grows to fit whatever its contents ask for,
        // and a grid that sizes itself from the space available asks for more
        // every time it is given more. The two together are a feedback loop:
        // the panel widens, the grid adds a column, the grid asks for more
        // width, the panel widens again — until the library has eaten the
        // window and the viewport has none left. The panel is told its width
        // every frame now (`panel`), and the bound here holds the grid even
        // where it is not.
        let width = ui.available_width().min(MAX_PANEL_WIDTH);
        ui.set_max_width(width);
        // The preview size picks how many fit across; the tiles then share
        // the width out between them, so the grid runs edge to edge rather
        // than leaving a ragged strip down the right. A list and the cards
        // are one across until the panel is dragged wide enough for two.
        let view = self.view;
        let label_height = ui.fonts(|f| f.row_height(&egui::FontId::proportional(12.0)));
        let Layout { columns, size, row: row_height, picture } = view.layout(width, self.thumbnail_size, label_height);
        let gap = GAP;
        self.tile_pixels = tile_pixels(picture, ui.ctx().pixels_per_point());

        let mut favourite_toggle: Option<String> = None;
        // Only the rows in view are laid out: every tile is a handful of
        // widgets, a tooltip and a context menu, and a library of a hundred
        // and fifty laid out in full every frame is time spent on tiles
        // nobody can see.
        let rows = visible.len().div_ceil(columns);
        ui.spacing_mut().item_spacing.y = match view {
            View::Thumbnails => 10.0,
            View::Icons => gap,
            View::List => 0.0,
            View::Cards => 6.0,
        };
        // Which of `visible` are on screen, for the previews below.
        let mut in_view = 0..0;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(ui, row_height, rows, |ui, range| {
            ui.set_max_width(width);
            in_view = (range.start * columns).min(visible.len())..(range.end * columns).min(visible.len());
            for row in range {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for &index in visible.iter().skip(row * columns).take(columns) {
                        let entry = &self.entries[index];
                        let key = self.keys[index];
                        let starred = self.favorites.contains(&entry.name);
                        let used = in_project.contains(&entry.name);
                        // The tile as the view draws it, and where on it the
                        // favourite star is.
                        let (response, star) = match view {
                            View::Thumbnails | View::Icons => {
                                let response = ui
                            .vertical(|ui| {
                                // `set_width` is a request, not a limit: a child
                                // wider than it — a long material name — pushes
                                // straight through, the grid's column grows to
                                // hold it, the panel grows to hold the grid, and
                                // the viewport is squeezed out of the window.
                                // `set_max_width` is the one that actually binds.
                                ui.set_width(size);
                                ui.set_max_width(size);
                                ui.spacing_mut().item_spacing.y = 4.0;

                                let (rect, _) = ui.allocate_exact_size(
                                    egui::vec2(size, size),
                                    egui::Sense::hover(),
                                );
                                let hovered = ui.rect_contains_pointer(rect);
                                match self.thumbnails.get(&key) {
                                    Some(texture) => {
                                        egui::Image::new(texture)
                                            .rounding(egui::Rounding::same(7.0))
                                            .paint_at(ui, rect);
                                    }
                                    None => {
                                        // A placeholder that reads as "not ready
                                        // yet" rather than as a black material:
                                        // the outline of the sphere to come.
                                        ui.painter().rect_filled(rect, 7.0, crate::theme::p().control);
                                        ui.painter().circle_stroke(
                                            rect.center(),
                                            size * 0.3,
                                            egui::Stroke::new(1.0_f32, crate::theme::p().line_strong),
                                        );
                                    }
                                }
                                if hovered {
                                    ui.painter().rect_stroke(
                                        rect,
                                        7.0,
                                        egui::Stroke::new(2.0_f32, crate::theme::p().accent),
                                    );
                                }
                                thumbnail_badges(ui, rect, starred, used);

                                // The name gets the whole tile width. It used to
                                // share the row with the favourite button, which
                                // on a 64 px tile left about forty pixels and
                                // turned every name into "Aluminiu…". The star is
                                // an overlay on the thumbnail now, where it costs
                                // no width at all.
                                //
                                // Truncated rather than wrapped: a wrapped name
                                // makes rows of different heights, and a name is
                                // identifiable from its first words. The full one
                                // is in the tooltip.
                                if view == View::Thumbnails {
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(&entry.name)
                                                .size(12.0)
                                                .color(if hovered { crate::theme::p().text } else { crate::theme::p().text_dim }),
                                        )
                                        .truncate(),
                                    );
                                }
                            })
                            .response
                            .interact(egui::Sense::click_and_drag());
                                let star = star_rect(response.rect, size);
                                (response, star)
                            }
                            View::List => list_row(ui, size, entry, self.thumbnails.get(&key), starred, used),
                            View::Cards => card_row(ui, size, entry, self.thumbnails.get(&key), starred, used),
                        };

                        // The star is claimed from the tile's own response rather
                        // than being a nested button, so it cannot steal the drag
                        // that starts a material assignment — which is the tile's
                        // primary gesture and must never be blocked by a target
                        // sitting on top of it.
                        let on_star = response.hover_pos().is_some_and(|p| star.contains(p));
                        if on_star && response.clicked() {
                            favourite_toggle = Some(entry.name.clone());
                            action = None;
                            continue;
                        }

                        let editable = entry.is_editable();
                        let path = entry.path.clone();
                        let entry_name = entry.name.clone();
                        let has_selection = selected.is_some();
                        let mut ask_details = false;
                        let mut ask_delete = false;
                        response.context_menu(|ui| {
                            if ui.button("Apply to selection").clicked() {
                                action = Some(LibraryAction::ApplyToSelection(Box::new(
                                    self.entries[index].clone(),
                                )));
                                ui.close_menu();
                            }
                            if ui
                                .button(if starred {
                                    "Remove from favourites"
                                } else {
                                    "Add to favourites"
                                })
                                .clicked()
                            {
                                favourite_toggle = Some(entry_name.clone());
                                ui.close_menu();
                            }
                            ui.separator();
                            if crate::icons::labelled(ui, crate::icons::Icon::Copy, "Duplicate to my library", false).clicked() {
                                action = Some(LibraryAction::Duplicate(path.clone()));
                                ui.close_menu();
                            }
                            if editable {
                                if crate::icons::labelled(ui, crate::icons::Icon::Pencil, "Edit details…", false).clicked() {
                                    ask_details = true;
                                    ui.close_menu();
                                }
                                let update = ui
                                    .add_enabled(has_selection, egui::Button::new("Update from the selected part"))
                                    .on_hover_text("Replace this preset's material with the one on the selected part, keeping its name")
                                    .on_disabled_hover_text("Select a part whose material you tuned");
                                if update.clicked() {
                                    action = Some(LibraryAction::UpdateFromSelection(path.clone()));
                                    ui.close_menu();
                                }
                            }
                            if crate::icons::labelled(ui, crate::icons::Icon::Download, "Export…", false)
                                .on_hover_text("Save it as a material package (.fsmat) to share")
                                .clicked()
                            {
                                action = Some(LibraryAction::Export(path.clone()));
                                ui.close_menu();
                            }
                            ui.separator();
                            if ui.button("Show file").on_hover_text(path.clone()).clicked() {
                                reveal(&path);
                                ui.close_menu();
                            }
                            // Delete is offered only for the user's own. The
                            // shipped library is part of the installation: it is
                            // the same for everybody and it is what the
                            // documentation describes, so an application that let
                            // somebody delete from it would be an application that
                            // could not be described.
                            if ui
                                .add_enabled(editable, egui::Button::new("Delete…"))
                                .on_disabled_hover_text(
                                    "Shipped with Tequila or a plugin, and read-only: duplicate it to change it.",
                                )
                                .clicked()
                            {
                                ask_delete = true;
                                ui.close_menu();
                            }
                        });
                        if ask_details {
                            self.details.open(&self.entries[index]);
                        }
                        if ask_delete {
                            self.confirm_delete.ask(&self.entries[index]);
                        }

                        let uses: Vec<&str> = library::USES.iter().copied().filter(|u| entry.is_for(u)).collect();
                        let mut hover = format!("{}\n{} · {}", entry.name, entry.material_type.label(), entry.category);
                        if !entry.description.is_empty() {
                            hover.push_str("\n\n");
                            hover.push_str(&entry.description);
                        }
                        if !uses.is_empty() {
                            hover.push_str("\n\nFor ");
                            hover.push_str(&uses.join(", "));
                        }
                        hover.push_str("\n\nDouble-click to apply to the selection, or drag onto a part.");
                        let response = response.on_hover_text(hover);

                        if response.double_clicked() {
                            action = Some(LibraryAction::ApplyToSelection(Box::new(entry.clone())));
                        } else if response.drag_started() {
                            action = Some(LibraryAction::BeganDrag(Box::new(entry.clone())));
                        }
                    }
                });
            }
        });

        // Applied after the grid, not inside it: the closure holds `&self.entries`
        // while it lays the tiles out, and a favourites edit is a `&mut self`.
        if let Some(name) = favourite_toggle {
            self.toggle_favorite(&name);
        }

        // Previews for the tiles on screen and the next screenful, top first.
        // Only those: the whole library queued is three hundred spheres path
        // traced one after another in the background, the best part of an
        // hour of a core every time the shelf had nothing kept, for tiles
        // nobody had scrolled to.
        self.queued = wanted(&visible, in_view)
            .rev()
            .filter(|&index| !self.sharp(self.keys[index]))
            .collect();
        self.render_queued(ui.ctx());

        action
    }

    /// The library's dialogs, drawn over everything: New material, details,
    /// and the question before a delete.
    fn dialogs(&mut self, ctx: &egui::Context, selected: Option<&crate::library_dialogs::Selected>) -> Option<LibraryAction> {
        let categories = library::categories(&self.entries);
        if let Some(made) = self.new_material.show(ctx, selected, &categories) {
            return Some(LibraryAction::Create(Box::new(made)));
        }
        if let Some(details) = self.details.show(ctx, &categories) {
            return Some(LibraryAction::EditDetails(details));
        }
        self.confirm_delete.show(ctx).map(LibraryAction::Delete)
    }

    /// Whether the tile of `key` has a preview as large as it is drawn. One
    /// smaller is shown until the larger is ready: made before the window
    /// knew it was on a Retina screen, or for a tile drawn smaller, it stayed
    /// for the session, a sphere of 96 pixels spread over 228.
    fn sharp(&self, key: u64) -> bool {
        self.thumbnails.get(&key).is_some_and(|texture| texture.size()[0] >= self.tile_pixels)
    }

    /// Upload finished previews and start at most one background job.
    fn render_queued(&mut self, ctx: &egui::Context) {
        // What the worker has made since the last frame.
        for (key, pixels, image) in self.previews.made() {
            if self.thumbnails.get(&key).is_some_and(|texture| texture.size()[0] >= pixels) {
                continue;
            }
            let handle = ctx.load_texture(format!("preview_{key:x}"), image, egui::TextureOptions::LINEAR);
            self.thumbnails.insert(key, handle);
        }
        let Some(device) = self.device.clone() else {
            return;
        };
        self.previews.start(device, self.environment.clone(), self.disk.clone(), ctx.clone());
        let pixels = self.tile_pixels;
        let settings = tile_settings(pixels);
        let started = std::time::Instant::now();
        // Tiles read from disk are drawn the next frame, so ask for one.
        let mut loaded = false;

        // The tiles on screen, top first: shipped with the library or kept
        // from an earlier launch, read now while the frame has time; the
        // rest for the worker, before anything else.
        let mut first = Vec::new();
        while let Some(index) = self.queued.pop() {
            let Some(&key) = self.keys.get(index) else {
                continue;
            };
            if self.sharp(key) {
                continue;
            }
            if started.elapsed() < DISK_BUDGET {
                let image = self.shipped_image(index, pixels).or_else(|| self.disk.load(crate::thumbnail::sized_key(key, pixels)));
                if let Some(image) = image {
                    let handle = ctx.load_texture(format!("preview_{key:x}"), image, egui::TextureOptions::LINEAR);
                    self.thumbnails.insert(key, handle);
                    loaded = true;
                    continue;
                }
            }
            first.push(index);
        }
        let keys: Vec<u64> = first.iter().map(|&index| self.keys[index]).collect();
        if keys != self.sent.0 {
            self.previews.set_first(first.iter().map(|&index| self.job(index, settings)).collect());
            self.sent.0 = keys;
        }
        // The rest of the shelf behind them, in its order, once for these
        // entries at this size: every tile with nothing to show yet that has
        // no thumbnail shipped for it, so the whole shelf is ready before
        // anyone scrolls to it.
        if self.background && self.sent.1 != Some((self.generation, pixels)) {
            let rest = (0..self.entries.len())
                .filter(|&index| !self.sharp(self.keys[index]))
                .filter(|&index| self.shipped_files.get(index).is_none_or(|f| f.is_none()) || pixels > crate::thumbnail::SHIPPED_PIXELS)
                .map(|index| self.job(index, settings))
                .collect();
            self.previews.set_rest(rest);
            self.sent.1 = Some((self.generation, pixels));
        }
        if loaded {
            ctx.request_repaint();
        }
    }
}

/// Where the thumbnails shipped with the library are for this look, if it
/// has any.
fn shipped_folder() -> Option<std::path::PathBuf> {
    let folder = standard_library_path().join("thumbnails").join(format!("look-{}", crate::thumbnail::THUMBNAIL_LOOK));
    folder.is_dir().then_some(folder)
}

/// The entries to preview: those on screen and as many again below them, so
/// a tile is usually ready by the time it is scrolled to.
fn wanted(visible: &[usize], in_view: std::ops::Range<usize>) -> impl DoubleEndedIterator<Item = usize> + '_ {
    let end = (in_view.end + in_view.len()).min(visible.len());
    visible[in_view.start.min(end)..end].iter().copied()
}

/// The four views to choose from, each a small drawing of itself: a
/// control of four words would not fit beside the count.
fn view_switch(ui: &mut egui::Ui, view: &mut View) {
    let p = crate::theme::p();
    ui.spacing_mut().item_spacing.x = 2.0;
    // Right to left, so the last is drawn first.
    for candidate in View::ALL.into_iter().rev() {
        let (rect, response) = ui.allocate_exact_size(egui::vec2(24.0, 20.0), egui::Sense::click());
        let chosen = *view == candidate;
        if chosen || response.hovered() {
            ui.painter().rect_filled(rect, 5.0, if chosen { p.pressed } else { p.hover });
        }
        let ink = if chosen { p.accent_text } else if response.hovered() { p.text } else { p.text_dim };
        let glyph = egui::Rect::from_center_size(rect.center(), egui::vec2(12.0, 12.0));
        let painter = ui.painter();
        let block = |x: f32, y: f32, w: f32, h: f32| {
            painter.rect_filled(egui::Rect::from_min_size(glyph.min + egui::vec2(x, y), egui::vec2(w, h)), 1.0, ink);
        };
        match candidate {
            // Two by two.
            View::Thumbnails => {
                for (x, y) in [(0.0, 0.0), (7.0, 0.0), (0.0, 7.0), (7.0, 7.0)] {
                    block(x, y, 5.0, 5.0);
                }
            }
            // Three by three.
            View::Icons => {
                for i in 0..9 {
                    block((i % 3) as f32 * 4.5, (i / 3) as f32 * 4.5, 3.0, 3.0);
                }
            }
            // Three lines, each with its swatch.
            View::List => {
                for i in 0..3 {
                    block(0.0, i as f32 * 4.5 + 0.5, 2.0, 2.0);
                    block(4.0, i as f32 * 4.5 + 0.5, 8.0, 2.0);
                }
            }
            // Two rows, a picture and its lines.
            View::Cards => {
                for i in 0..2 {
                    block(0.0, i as f32 * 7.0, 5.0, 5.0);
                    block(7.0, i as f32 * 7.0 + 0.5, 5.0, 1.5);
                    block(7.0, i as f32 * 7.0 + 3.0, 3.5, 1.5);
                }
            }
        }
        if response.on_hover_text(format!("{}\n{}", candidate.label(), candidate.hint())).clicked() {
            *view = candidate;
        }
    }
}

/// A line of text at `at`, cut short with an ellipsis where it is wider
/// than `width`. Painted, not a label: a label takes the pointer for
/// selecting its text, and a row is dragged by any part of it.
fn line(ui: &egui::Ui, at: egui::Pos2, text: &str, font: egui::FontId, colour: egui::Color32, width: f32) {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), font, colour);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(8.0));
    let galley = ui.painter().layout_job(job);
    ui.painter().galley(at, galley, colour);
}

/// A material's picture in `rect`, or the outline of the sphere to come.
fn picture(ui: &egui::Ui, rect: egui::Rect, texture: Option<&egui::TextureHandle>, rounding: f32) {
    match texture {
        Some(texture) => egui::Image::new(texture).rounding(egui::Rounding::same(rounding)).paint_at(ui, rect),
        None => {
            ui.painter().rect_filled(rect, rounding, crate::theme::p().control);
            ui.painter().circle_stroke(rect.center(), rect.width() * 0.3, egui::Stroke::new(1.0_f32, crate::theme::p().line_strong));
        }
    }
}

/// The favourite star at the end of a row: always when set, and under the
/// pointer when not. Where it is, for the click.
fn row_star(ui: &egui::Ui, row: egui::Rect, hovered: bool, starred: bool) -> egui::Rect {
    let star = egui::Rect::from_center_size(egui::pos2(row.right() - 14.0, row.center().y), egui::Vec2::splat(18.0));
    if starred || hovered {
        let colour = if starred { crate::theme::p().accent } else { crate::theme::p().text_faint };
        paint_star(ui.painter(), star.center(), 14.0, starred, colour);
    }
    star
}

/// "outdoor gear" as "Outdoor gear", for a menu.
fn capitalised(word: &str) -> String {
    let mut chars = word.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// Whose a material is, in a word.
fn whose(source: library::Source) -> &'static str {
    match source {
        library::Source::Standard => "Tequila's",
        library::Source::User => "Yours",
        library::Source::Plugin => "A plugin's",
    }
}

/// A material as a line of the list: a swatch, its name, what it is, and
/// the star. The row and where the star is.
fn list_row(ui: &mut egui::Ui, width: f32, entry: &LibraryEntry, texture: Option<&egui::TextureHandle>, starred: bool, used: bool) -> (egui::Response, egui::Rect) {
    let p = crate::theme::p();
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, LIST_ROW), egui::Sense::click_and_drag());
    let hovered = response.hovered();
    if hovered {
        ui.painter().rect_filled(rect, 6.0, p.hover);
    }
    let swatch = egui::Rect::from_min_size(egui::pos2(rect.left() + 3.0, rect.top() + 3.0), egui::Vec2::splat(LIST_ROW - 6.0));
    picture(ui, swatch, texture, 5.0);
    if used {
        ui.painter().circle_filled(egui::pos2(swatch.right() - 3.0, swatch.bottom() - 3.0), 3.5, p.success);
    }
    let left = swatch.right() + 9.0;
    // What it is, at the end, where there is room for it beside the name.
    let kind = entry.material_type.label();
    let kind_width = if width >= 240.0 { 74.0 } else { 0.0 };
    let name_width = rect.right() - 28.0 - kind_width - left;
    let name_font = egui::FontId::proportional(12.5);
    let y = rect.center().y - ui.fonts(|f| f.row_height(&name_font)) * 0.5;
    line(ui, egui::pos2(left, y), &entry.name, name_font, if hovered { p.text } else { p.text_dim }, name_width);
    if kind_width > 0.0 {
        line(ui, egui::pos2(rect.right() - 28.0 - kind_width + 6.0, y + 0.5), kind, egui::FontId::proportional(11.0), p.text_faint, kind_width - 6.0);
    }
    let star = row_star(ui, rect, hovered, starred);
    (response, star)
}

/// A material as a card: its picture large, its name, what it is and its
/// category, and whose it is with the words it is found by. The row and
/// where the star is.
fn card_row(ui: &mut egui::Ui, width: f32, entry: &LibraryEntry, texture: Option<&egui::TextureHandle>, starred: bool, used: bool) -> (egui::Response, egui::Rect) {
    let p = crate::theme::p();
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, CARD_ROW), egui::Sense::click_and_drag());
    let hovered = response.hovered();
    ui.painter().rect(rect, 9.0, if hovered { p.hover } else { p.card }, egui::Stroke::new(1.0_f32, if hovered { p.accent } else { p.line }));
    let thumb = egui::Rect::from_min_size(rect.min + egui::Vec2::splat(6.0), egui::Vec2::splat(CARD_ROW - 12.0));
    picture(ui, thumb, texture, 6.0);
    if used {
        ui.painter().circle_filled(egui::pos2(thumb.left() + 8.0, thumb.bottom() - 8.0), 3.5, p.success);
    }
    let left = thumb.right() + 11.0;
    let room = rect.right() - 30.0 - left;
    line(ui, egui::pos2(left, rect.top() + 9.0), &entry.name, crate::theme::strong(13.0), p.text, room);
    line(ui, egui::pos2(left, rect.top() + 28.0), &format!("{} · {}", entry.material_type.label(), entry.category), egui::FontId::proportional(11.5), p.text_dim, room);
    // What it is, in a sentence, where it has one: more use than its search
    // words, which run to twenty.
    let last = if entry.description.is_empty() {
        let mut words = whose(entry.source).to_string();
        if !entry.tags.is_empty() {
            words.push_str(" · ");
            words.push_str(&entry.tags.join(", "));
        }
        words
    } else {
        entry.description.clone()
    };
    line(ui, egui::pos2(left, rect.top() + 46.0), &last, egui::FontId::proportional(11.0), p.text_faint, room + 20.0);
    let star = row_star(ui, egui::Rect::from_min_max(rect.min, egui::pos2(rect.right(), rect.top() + 32.0)), hovered, starred);
    (response, star)
}

/// Where the favourite star sits on a tile.
fn star_rect(tile: egui::Rect, size: f32) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(tile.right() - 18.0, tile.top() + 2.0),
        egui::Vec2::splat(16.0),
    )
    .intersect(egui::Rect::from_min_size(tile.min, egui::Vec2::splat(size)))
}

/// The two marks a thumbnail can carry: favourite, and already in this project.
///
/// Drawn on the thumbnail rather than beside it. A 64 px tile has no spare
/// width, and a badge that pushes the name out of the way costs more than it
/// conveys — the name is what people are scanning for.
fn thumbnail_badges(ui: &egui::Ui, rect: egui::Rect, starred: bool, used: bool) {
    let painter = ui.painter();
    let hovered = ui
        .input(|i| i.pointer.hover_pos())
        .is_some_and(|p| rect.expand(4.0).contains(p));

    // The star shows always when set, and on hover when not — so the grid is
    // not a field of empty outlines, and the control is still discoverable by
    // moving the pointer over a tile.
    if starred || hovered {
        let centre = egui::pos2(rect.right() - 10.0, rect.top() + 10.0);
        painter.circle_filled(centre, 8.0, egui::Color32::from_black_alpha(110));
        let colour = if starred { crate::theme::p().accent } else { egui::Color32::from_white_alpha(150) };
        paint_star(painter, centre, 12.0, starred, colour);
    }

    // A dot for "this material is already in the project" — §9's shelf shows
    // the same set as a filter, and the dot is what makes the filter's answer
    // legible without switching to it.
    if used {
        painter.circle_filled(
            egui::pos2(rect.left() + 9.0, rect.bottom() - 9.0),
            3.5,
            crate::theme::p().success,
        );
    }
}

/// The favourite star, `size` points across: Lucide's star (ISC licence,
/// `scripts/notices/lucide`), as every other icon in the application is,
/// filled when set. A star is not convex, and filled as one - as it was -
/// its inner corners came out ragged; the fill here is a fan from its
/// middle, which a star is drawn round, laid under Lucide's outline at
/// Lucide's own proportions (outer radius 10.5 of 24, inner half that,
/// its middle half a unit below the box's).
fn paint_star(painter: &egui::Painter, centre: egui::Pos2, size: f32, starred: bool, colour: egui::Color32) {
    let rect = egui::Rect::from_center_size(centre, egui::Vec2::splat(size));
    if starred {
        let unit = size / 24.0;
        let middle = centre + egui::vec2(0.0, 0.5 * unit);
        let outer = 10.2 * unit;
        let mut mesh = egui::epaint::Mesh::default();
        mesh.colored_vertex(middle, colour);
        for i in 0..10 {
            let angle = -std::f32::consts::FRAC_PI_2 + i as f32 * std::f32::consts::PI / 5.0;
            let radius = if i % 2 == 0 { outer } else { outer * 0.5 };
            mesh.colored_vertex(middle + egui::vec2(angle.cos(), angle.sin()) * radius, colour);
        }
        for i in 0..10u32 {
            mesh.add_triangle(0, 1 + i, 1 + (i + 1) % 10);
        }
        painter.add(egui::Shape::mesh(mesh));
    }
    crate::icons::paint(painter, rect, crate::icons::Icon::Star, colour);
}

/// Where the user's own materials live.
///
/// Beside the rest of the application's per-user state rather than in the
/// installation directory: an installation is replaceable and often read-only,
/// and a library that vanished when the application was updated would be the
/// worst possible failure for the one part of it a person built themselves.
pub fn user_library_path() -> std::path::PathBuf {
    // A test's is a folder of its own: what the tests applied went onto the
    // Recent shelf of whoever ran them, and restoring the default settings
    // restored their 3D mouse's.
    #[cfg(test)]
    return std::env::temp_dir().join(format!("tequila-tests-{}", std::process::id())).join("library");
    #[cfg(not(test))]
    library::user_directory()
}

/// How many materials the Recent shelf keeps.
const RECENT: usize = 24;

/// Where the Favorites and Recent shelves are kept: beside the person's
/// library, so they outlive restarts and updates as the library does.
pub struct ShelfFiles {
    pub favorites: std::path::PathBuf,
    pub recent: std::path::PathBuf,
}

impl ShelfFiles {
    fn beside_library() -> ShelfFiles {
        let folder = user_library_path().parent().map(|p| p.to_path_buf()).unwrap_or_else(std::env::temp_dir);
        ShelfFiles { favorites: folder.join("favorites.txt"), recent: folder.join("recent-materials.txt") }
    }
}

/// Material names kept one a line; none when the file is not there yet.
fn read_names(file: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(file)
        .map(|text| text.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect())
        .unwrap_or_default()
}

/// A shelf that cannot be written is a convenience lost, not an error to
/// interrupt anybody with.
fn write_names<'a>(file: &std::path::Path, names: impl Iterator<Item = &'a String>) {
    let text: String = names.map(|n| format!("{n}\n")).collect();
    if let Some(parent) = file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(file, text);
}

/// What is in a folder of presets, as one number: their names and when
/// each last changed. Different whenever one is added, removed or saved.
fn folder_signature(folder: &std::path::Path) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    if let Ok(listing) = std::fs::read_dir(folder) {
        let mut files: Vec<(String, std::time::SystemTime)> = listing
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("json"))
            .map(|e| (e.file_name().to_string_lossy().into_owned(), e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH)))
            .collect();
        files.sort();
        files.hash(&mut hasher);
    }
    hasher.finish()
}

/// Open a folder in the system's file browser, making it first if it is
/// not there yet - an empty library is still a place to put presets.
pub(crate) fn open_folder(folder: &std::path::Path) {
    let _ = std::fs::create_dir_all(folder);
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("explorer").arg(folder).spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(folder).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(folder).spawn();
}

/// How many thumbnails fit across, given the width available.
///
/// Pulled out of the layout because this is where the bug lived, and a
/// three-line calculation buried inside a closure inside a scroll area inside a
/// panel is a bug nothing can test.
///
/// The clamps are the fix. Without them the count follows `available_width`
/// without limit, and in a resizable side panel that is a loop: egui's `Grid`
/// remembers its column layout between frames, so a first frame measured
/// against an unconstrained width lays out a hundred columns, the panel grows
/// to fit them, and the viewport is squeezed out of the window. The bound is
/// the widest the panel can be dragged.
fn columns_for(available: f32, thumbnail: f32) -> usize {
    let usable = available.min(MAX_PANEL_WIDTH) - 8.0;
    let each = (thumbnail + 12.0).max(1.0);
    ((usable / each).floor() as usize).clamp(1, 16)
}

/// How many things at least `least` wide fit across `width`, with the gap
/// between them: one at the least.
fn across(width: f32, least: f32) -> usize {
    (((width.min(MAX_PANEL_WIDTH) + GAP) / (least + GAP)).floor() as usize).max(1)
}

/// A key over the material's values, so a preview is reused for identical
/// materials and regenerated when one changes (§9).
pub fn content_key(material: &Material) -> u64 {
    use tequila_materials::material_type::Param;
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for param in Param::ALL {
        if let Some(value) = param.read(material) {
            format!("{value:?}").hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// The same over a whole graph: its surface values, and its patterns when it
/// has any, so a preset whose wood grain changes is previewed again.
pub fn graph_key(graph: &tequila_materials::graph::MaterialGraph) -> u64 {
    let surface = content_key(graph.material());
    if graph.len() > 1 {
        surface ^ graph.content_hash().rotate_left(17)
    } else {
        surface
    }
}

/// A preset's pictures, read for its tile: one made from a texture pack is
/// shown with its own maps rather than their fallbacks.
pub(crate) fn picture_table(
    pictures: &[(tequila_materials::graph::TextureId, tequila_scene::textures::TextureSource)],
) -> Arc<tequila_render_core::shade::TextureTable> {
    let mut textures = tequila_render_core::shade::TextureTable::new();
    for (id, source) in pictures {
        if let Some(texture) = tequila_scene::snapshot::load_texture(source) {
            textures.insert(*id, Arc::new(texture));
        }
    }
    Arc::new(textures)
}

/// A tile's key: its graph's, and the files of its pictures. Two presets
/// made from two texture packs have the same graph — the same maps into the
/// same parameters — and differ only in which files those are.
///
/// A file is its name and its size, not where it is. Thumbnails are kept
/// from one version to the next, and every version is installed in a folder
/// of its own, so a key with the whole path in it changed with every update
/// and the textured presets were rendered again each time. The size is what
/// tells a picture saved over in place from the one it replaced.
pub fn entry_key(entry: &LibraryEntry) -> u64 {
    use std::hash::{Hash, Hasher};
    // A strip previewed at another size is another picture.
    let key = graph_key(&entry.graph) ^ entry.preview_uv_unit.map_or(0, |unit| u64::from(unit.to_bits()).rotate_left(17) | 1);
    if entry.textures.is_empty() {
        return key;
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for (id, source) in &entry.textures {
        id.0.hash(&mut hasher);
        source.path.file_name().hash(&mut hasher);
        std::fs::metadata(&source.path).map(|file| file.len()).ok().hash(&mut hasher);
    }
    key ^ hasher.finish().rotate_left(29)
}

/// What a library tile is rendered with, at `density` pixels a point
/// (`thumbnail::density`): for the tests that judge the shelf's look.
#[cfg(test)]
pub(crate) fn thumbnail_settings_at(density: usize) -> PreviewSettings {
    tile_settings(96 * density.max(1))
}

/// What a library tile `pixels` across is rendered with.
fn tile_settings(pixels: usize) -> PreviewSettings {
    PreviewSettings { size: pixels, samples: 40, ..PreviewSettings::default() }
}

/// The pixels a tile `points` across is rendered at: what it covers on the
/// screen, so it is never enlarged. The tiles share the panel's width out,
/// 109 points each at the usual three across, 114 on a Mac; rendered at 96
/// and 192 they were spread over 109 and 228 pixels and came out soft. In
/// steps of 48, so a slider dragged across the range renders a few sizes, not
/// one for each pixel; at least 96, the size of the kept thumbnails, and at
/// most 384.
fn tile_pixels(points: f32, pixels_per_point: f32) -> usize {
    let covered = (points * pixels_per_point.max(0.5)).ceil().max(1.0) as usize;
    (covered.div_ceil(48) * 48).clamp(96, 384)
}

/// Where the bundled library lives.
///
/// Searched upwards from the executable rather than at a fixed depth, because
/// the depth differs by how the binary was produced: beside it once installed,
/// two levels up when run from `target/release`, three when run as a test
/// binary from `target/release/deps`. Guessing a depth gets one of those right
/// and leaves the browser silently empty in the others.
pub(crate) fn standard_library_path() -> std::path::PathBuf {
    library::standard_directory()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tequila_render_cpu::render_thumbnail_textured;

    /// The tests keep out of the settings of the person running them: the
    /// shelves, the 3D mouse's settings and the library of their own
    /// materials are all beside this path.
    #[test]
    fn the_tests_keep_out_of_the_persons_settings() {
        let theirs = library::settings_directory();
        let files = ShelfFiles::beside_library();
        for path in [user_library_path(), files.favorites, files.recent, crate::spacemouse::settings_path()] {
            assert!(!path.starts_with(&theirs), "a test would write into {}", path.display());
        }
    }

    /// Frames, with entry `index` on screen as the shelf would have it each
    /// frame, until the worker has nothing left and `key` has a preview, or
    /// the deadline passes: a guard against a worker that never finishes,
    /// not a measure of speed, since beside the rest of the suite it shares
    /// the processor with hundreds of tests.
    fn settle(tab: &mut LibraryTab, context: &egui::Context, index: usize, key: u64) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
        loop {
            tab.queued.push(index);
            tab.render_queued(context);
            if tab.previews.idle() && tab.thumbnails.contains_key(&key) {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "preview worker timed out");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// Every preset in the standard library on one sheet, rendered as the
    /// thumbnails are but larger and cleaner, for judging the library as a
    /// whole: `TEQUILA_SHEET=out.png cargo test -p tequila-app --release
    /// library_contact_sheet -- --ignored --nocapture`. Prints which preset is
    /// which, row by row. `TEQUILA_SHEET_FILTER` keeps the names containing
    /// it; `TEQUILA_SHEET_DIR` reads another folder of presets.
    #[test]
    #[ignore]
    fn library_contact_sheet() {
        use rayon::prelude::*;
        let out = std::env::var("TEQUILA_SHEET").unwrap_or_else(|_| "library_sheet.png".into());
        let px: usize = std::env::var("TEQUILA_SHEET_PX").ok().and_then(|s| s.parse().ok()).unwrap_or(160);
        let samples: u32 = std::env::var("TEQUILA_SHEET_SPP").ok().and_then(|s| s.parse().ok()).unwrap_or(96);
        let filter = std::env::var("TEQUILA_SHEET_FILTER").ok();
        let folder = std::env::var("TEQUILA_SHEET_DIR").map(std::path::PathBuf::from).unwrap_or_else(|_| standard_library_path());
        let (mut entries, errors) = library::read_directory(&folder);
        assert!(errors.is_empty(), "{errors:?}");
        // Several filters apart by `|` keep what matches any of them.
        entries.retain(|e| filter.as_deref().is_none_or(|f| f.split('|').any(|f| e.name.to_lowercase().contains(&f.to_lowercase()))));
        entries.sort_by(|a, b| a.category.cmp(&b.category).then(a.name.cmp(&b.name)));
        let device = Device::shared().expect("embree");
        let environment = Arc::new(tequila_scene::demo::preview_environment());
        let tiles: Vec<Vec<u8>> = entries
            .par_iter()
            .map(|entry| {
                let settings = PreviewSettings { size: px, samples, uv_unit: entry.preview_uv_unit, ..PreviewSettings::default() };
                let thumbnail = render_thumbnail_textured(&device, &entry.graph, picture_table(&entry.textures), environment.clone(), settings).expect("renders");
                // TEQUILA_SHEET_RAW: as rendered, without the denoiser.
                let rgba: Vec<u8> = if std::env::var_os("TEQUILA_SHEET_RAW").is_some() {
                    (0..thumbnail.width * thumbnail.height)
                        .flat_map(|i| {
                            let [r, g, b] = tequila_color::DisplayTransform::Srgb.apply_u8(thumbnail.pixel(i % thumbnail.width, i / thumbnail.width));
                            [r, g, b, 255]
                        })
                        .collect()
                } else {
                    crate::thumbnail::develop_rgba(&thumbnail)
                };
                // Transmissive materials render at twice the size: take every other pixel.
                let step = thumbnail.width / px;
                let mut tile = Vec::with_capacity(px * px * 3);
                for y in 0..px {
                    for x in 0..px {
                        let i = ((y * step) * thumbnail.width + x * step) * 4;
                        tile.extend_from_slice(&rgba[i..i + 3]);
                    }
                }
                tile
            })
            .collect();
        let columns = 10.min(tiles.len().max(1));
        let rows = tiles.len().div_ceil(columns);
        let gap = 4;
        let (w, h) = (columns * (px + gap) + gap, rows * (px + gap) + gap);
        let mut sheet = vec![30u8; w * h * 3];
        for (i, tile) in tiles.iter().enumerate() {
            let (cx, cy) = (gap + (i % columns) * (px + gap), gap + (i / columns) * (px + gap));
            for y in 0..px {
                let row = ((cy + y) * w + cx) * 3;
                sheet[row..row + px * 3].copy_from_slice(&tile[y * px * 3..(y + 1) * px * 3]);
            }
        }
        for (r, chunk) in entries.chunks(columns).enumerate() {
            println!("row {r}: {}", chunk.iter().map(|e| e.name.as_str()).collect::<Vec<_>>().join(" | "));
        }
        let file = std::fs::File::create(&out).expect("writable");
        let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), w as u32, h as u32);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header().unwrap().write_image_data(&sheet).unwrap();
        println!("wrote {out}");
    }

    #[test]
    fn background_preview_keeps_its_material_key_when_entries_change() {
        let mut tab = tab();
        let context = egui::Context::default();
        let expected = graph_key(&tab.entries[0].graph);
        tab.queued.push(0);
        tab.render_queued(&context);
        assert!(!tab.previews.idle(), "preview should run on a worker");
        tab.entries.reverse();
        tab.keys.reverse();
        tab.queued.clear();
        // Entry 0 is now the last: the one asked for is still on screen.
        let last = tab.entries.len() - 1;
        settle(&mut tab, &context, last, expected);
        assert_eq!(tab.thumbnails.get(&expected).unwrap().size(), [96, 96]);
    }

    /// The browser with its three dialogs open - New material, details,
    /// the question before a delete - lays out frame after frame, each
    /// dialog on screen and inside it, and nothing is acted on without a
    /// click.
    #[test]
    fn the_library_and_its_dialogs_lay_out() {
        let mut tab = tab();
        // No thumbnails: their one shared worker belongs to the tests that
        // time it, and a layout test starting renders on it starved them.
        tab.device = None;
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        let selected = crate::library_dialogs::Selected {
            name: "Paint".into(),
            material_type: tequila_materials::material_type::MaterialType::Paint,
            parts: 2,
        };
        let entry = tab.entries.iter().find(|e| e.name == "ABS White").expect("ships").clone();
        tab.new_material(Some(&selected));
        tab.details.open(&entry);
        tab.confirm_delete.ask(&entry);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1400.0, 900.0));
        for _ in 0..4 {
            let _ = ctx.run(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ctx| {
                egui::SidePanel::left("library").exact_width(PANEL_WIDTH).show(ctx, |ui| {
                    let action = tab.show(ui, &BTreeSet::new(), Some(&selected));
                    assert!(action.is_none(), "{action:?} without a click");
                });
            });
        }
        for title in ["New material", "Material details", "Delete material?"] {
            let rect = ctx.memory(|m| m.area_rect(egui::Id::new(title))).unwrap_or_else(|| panic!("`{title}` is not on screen"));
            assert!(screen.contains_rect(rect), "`{title}` runs off the screen: {rect:?}");
            assert!(rect.width() > 200.0, "`{title}` is squeezed: {rect:?}");
        }
    }

    /// The four views: thumbnails and icons are grids that share the shelf's
    /// width out, a list and cards are one across; a list holds several
    /// times the materials of thumbnails in the same height, and each view
    /// draws the whole shelf and asks previews only for what it shows.
    #[test]
    fn the_shelf_is_shown_four_ways() {
        let width = 262.0;
        let label = 15.0;
        let thumbnails = View::Thumbnails.layout(width, 96.0, label);
        let icons = View::Icons.layout(width, 96.0, label);
        let list = View::List.layout(width, 96.0, label);
        let cards = View::Cards.layout(width, 96.0, label);
        assert_eq!(thumbnails.columns, 2);
        assert!(icons.columns >= 4 && icons.size < thumbnails.size, "{icons:?}");
        assert_eq!((list.columns, cards.columns), (1, 1));
        assert_eq!((list.size, cards.size), (width, width), "a row is the shelf's width");
        // Edge to edge: the tiles and the gaps between them fill the width.
        for grid in [thumbnails, icons] {
            let used = grid.size * grid.columns as f32 + GAP * (grid.columns as f32 - 1.0);
            assert!(used <= width && used > width - grid.columns as f32, "{grid:?} leaves a strip: {used} of {width}");
        }
        // Materials in 600 points of shelf.
        let held = |layout: Layout, spacing: f32| (600.0 / (layout.row + spacing)).floor() as usize * layout.columns;
        assert!(held(list, 0.0) >= held(thumbnails, 10.0) * 3, "a list holds {} and thumbnails {}", held(list, 0.0), held(thumbnails, 10.0));
        assert!(held(icons, GAP) > held(list, 0.0), "icons hold the most");
        assert!(cards.picture > list.picture * 2.0, "a card's picture is the larger");
        for view in View::ALL {
            assert_eq!(View::from_key(view.key()), Some(view));
        }
        assert_eq!(View::from_key("LIST"), Some(View::List));
        assert_eq!(View::from_key("mosaic"), None);

        // Drawn, each of them, without a click doing anything.
        let mut tab = tab();
        tab.device = None;
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1400.0, 900.0));
        let in_project: BTreeSet<String> = ["ABS White".to_string()].into_iter().collect();
        for view in View::ALL {
            tab.view = view;
            for _ in 0..3 {
                let _ = ctx.run(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ctx| {
                    egui::SidePanel::left("library").exact_width(PANEL_WIDTH).show(ctx, |ui| {
                        let action = tab.show(ui, &in_project, None);
                        assert!(action.is_none(), "{view:?}: {action:?} without a click");
                    });
                });
            }
            // Previews are asked for what is on screen and the next
            // screenful, not the three hundred there are.
            let asked = tab.queued.len();
            assert!(asked > 0 && asked < tab.entries.len() / 2, "{view:?} asked for {asked} previews of {}", tab.entries.len());
        }
    }

    /// Only the tiles on screen, and the next screenful, wait for a preview
    /// — top first — and scrolling down moves the wait with it. The whole
    /// library queued was three hundred spheres path traced in the
    /// background whenever the shelf had nothing kept.
    #[test]
    fn only_tiles_on_screen_are_rendered() {
        let mut tab = tab();
        // Nothing renders, so what is waiting stays to be looked at.
        tab.device = None;
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1400.0, 700.0));
        let frame = |tab: &mut LibraryTab, scroll: f32| {
            let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            if scroll != 0.0 {
                input.events.push(egui::Event::PointerMoved(egui::pos2(100.0, 300.0)));
                input.events.push(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, scroll),
                    modifiers: Default::default(),
                });
            }
            let _ = ctx.run(input, |ctx| {
                egui::SidePanel::left("library").exact_width(PANEL_WIDTH).show(ctx, |ui| {
                    tab.show(ui, &BTreeSet::new(), None);
                });
            });
        };
        for _ in 0..3 {
            frame(&mut tab, 0.0);
        }
        let everything = tab.visible(&BTreeSet::new());
        assert!(everything.len() > 200, "the library did not load");
        let waiting: Vec<usize> = tab.queued.iter().rev().copied().collect();
        assert!(!waiting.is_empty(), "nothing on screen was queued");
        assert!(
            waiting.len() < everything.len() / 4,
            "{} of {} tiles queued with a screenful in view",
            waiting.len(),
            everything.len()
        );
        assert_eq!(waiting, everything[..waiting.len()], "not the top of the list, in order");

        // Scrolled well down, the wait is for the tiles there.
        for _ in 0..6 {
            frame(&mut tab, -2000.0);
        }
        frame(&mut tab, 0.0);
        let first = *tab.queued.last().expect("tiles in view are queued");
        let at = everything.iter().position(|&i| i == first).unwrap();
        assert!(at > waiting.len(), "after scrolling, the queue still starts at tile {at}");
    }

    #[test]
    fn the_next_screenful_is_wanted_too() {
        let visible: Vec<usize> = (100..200).collect();
        assert_eq!(wanted(&visible, 10..20).collect::<Vec<_>>(), (110..130).collect::<Vec<_>>());
        assert_eq!(wanted(&visible, 90..100).collect::<Vec<_>>(), (190..200).collect::<Vec<_>>());
        assert_eq!(wanted(&visible, 0..0).count(), 0);
        assert_eq!(wanted(&[], 0..0).count(), 0);
    }

    fn tab() -> LibraryTab {
        tab_keeping_in(&scratch_cache("tab"))
    }

    /// The shelf, its previews kept in `folder`, rendering what is on screen
    /// and nothing else: no thumbnails shipped, and nothing made behind the
    /// screen, or every test would path trace the whole library. The user's
    /// own materials are none, as on a computer Tequila has not run on: read
    /// from a folder that is not there ([`no_materials_of_their_own`]), not
    /// the person's, whose saved presets changed what the tests found on
    /// the shelf.
    fn tab_keeping_in(folder: &std::path::Path) -> LibraryTab {
        tab_reading(folder, no_materials_of_their_own())
    }

    /// The same, the user's own materials read from `mine`.
    fn tab_reading(folder: &std::path::Path, mine: std::path::PathBuf) -> LibraryTab {
        let mut tab = LibraryTab::reading(
            Arc::new(tequila_scene::demo::preview_environment()),
            Arc::new(crate::thumbnail::DiskCache::in_folder(folder, "this-build")),
            mine,
        );
        tab.shipped = None;
        tab.find_shipped();
        tab.background = false;
        tab
    }

    /// A preset's shipped thumbnail is shown at once, scaled to its tile,
    /// with nothing rendered; one shipped for the preset as it was before a
    /// change is not, and the preset renders its own.
    #[test]
    fn a_shipped_thumbnail_is_shown_without_rendering() {
        let context = egui::Context::default();
        let mut tab = tab();
        let folder = scratch_cache("shipped");
        std::fs::create_dir_all(&folder).unwrap();
        let entry = tab.entries[0].clone();
        let path = std::path::Path::new(&entry.path);
        let preset = std::fs::read(path).unwrap();
        let file = folder.join(crate::thumbnail::shipped_name(path.file_stem().unwrap().to_str().unwrap(), &preset));
        let side = crate::thumbnail::SHIPPED_PIXELS;
        let rgba: Vec<u8> = (0..side * side).flat_map(|_| [200, 100, 50, 255]).collect();
        crate::thumbnail::DiskCache::write_png(&file, side, side, &rgba).expect("writable");
        tab.shipped = Some(folder.clone());
        tab.find_shipped();
        assert!(tab.shipped_files[0].is_some(), "the shipped thumbnail was not found");
        tab.tile_pixels = 144;
        tab.queued.push(0);
        tab.render_queued(&context);
        let key = tab.keys[0];
        assert_eq!(tab.thumbnails.get(&key).expect("shown at once").size(), [144, 144]);
        assert_eq!(tab.previews.waiting(), (0, 0), "a shipped thumbnail was rendered");
        // Made from another preset: not this one's.
        let other = crate::thumbnail::shipped_name(path.file_stem().unwrap().to_str().unwrap(), b"{ something else }");
        assert_ne!(file.file_name().unwrap().to_str().unwrap(), other);
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// With nothing on screen waiting, the rest of the shelf is queued for
    /// the worker, in the shelf's order - all of it but what is shipped -
    /// so it is made whether or not anyone scrolls to it, or the window is
    /// in front.
    #[test]
    fn the_rest_of_the_shelf_is_made_in_the_background() {
        let context = egui::Context::default();
        let mut tab = tab();
        tab.background = true;
        // Entry 1 has a thumbnail shipped; the rest none.
        tab.shipped_files = vec![None; tab.entries.len()];
        tab.shipped_files[1] = Some(std::path::PathBuf::from("shipped.png"));
        tab.render_queued(&context);
        let (first, rest) = tab.previews.waiting();
        assert_eq!(first, 0, "nothing on screen was asked for");
        // The worker may have taken one already.
        let expected = tab.entries.len() - 1;
        assert!(rest + 1 >= expected && rest <= expected, "{rest} of the shelf's {} queued behind the screen", tab.entries.len());
        // Queued once: another frame leaves the queue as it is.
        let before = tab.previews.waiting().1;
        tab.render_queued(&context);
        assert!(tab.previews.waiting().1 <= before, "the rest was queued again");
    }

    /// The shipped thumbnails written again with what `write_png` now does,
    /// without rendering them again: `cargo test -p tequila-app --release
    /// recompress_the_shipped_thumbnails -- --ignored`.
    #[test]
    #[ignore]
    fn recompress_the_shipped_thumbnails() {
        let folder = shipped_folder().expect("thumbnails shipped");
        let (mut before, mut after) = (0u64, 0u64);
        for file in std::fs::read_dir(&folder).unwrap().flatten() {
            let path = file.path();
            before += file.metadata().unwrap().len();
            // Fitted too: a clear material renders at twice the size, for
            // its edges, and is shown at the tile's.
            let image = crate::thumbnail::fit(crate::thumbnail::load_png(&path).expect("readable"), crate::thumbnail::SHIPPED_PIXELS);
            let rgba: Vec<u8> = image.pixels.iter().flat_map(|p| p.to_array()).collect();
            crate::thumbnail::DiskCache::write_png(&path, image.size[0], image.size[1], &rgba).expect("writable");
            after += std::fs::metadata(&path).unwrap().len();
        }
        println!("{before} bytes before, {after} after");
    }

    /// Shrunk to its tile, a picture keeps its colour and its shape.
    #[test]
    fn a_picture_fits_its_tile() {
        let big = egui::ColorImage::new([240, 240], egui::Color32::from_rgb(200, 100, 50));
        let small = crate::thumbnail::fit(big, 144);
        assert_eq!(small.size, [144, 144]);
        assert!(small.pixels.iter().all(|p| p.to_array() == [200, 100, 50, 255]), "the colour changed");
        let already = egui::ColorImage::new([96, 96], egui::Color32::WHITE);
        assert_eq!(crate::thumbnail::fit(already, 144).size, [96, 96], "a smaller picture was enlarged");
        // A file's name is the same on Windows, whose checkout writes two
        // characters for a line's end, as anywhere else.
        assert_eq!(crate::thumbnail::shipped_name("abs", b"{\r\n  \"a\": 1\r\n}"), crate::thumbnail::shipped_name("abs", b"{\n  \"a\": 1\n}"));
    }

    /// A shipped thumbnail is kept by how its preset looks: a new name,
    /// description, category, tags or uses keep it, and so does the file's
    /// layout; a change to the material does not.
    #[test]
    fn a_shipped_thumbnail_outlives_a_new_description() {
        let name = |text: &str| crate::thumbnail::shipped_name("abs", text.as_bytes());
        let plain = name(r#"{"name": "ABS", "type": "plastic", "base_color": [0.1, 0.2, 0.3], "specular_roughness": 0.4, "tags": ["abs"]}"#);
        let described = name(
            r#"{
              "name": "ABS Black", "type": "plastic", "category": "Plastic", "description": "A matte black ABS.",
              "tags": ["abs", "black", "matte"], "uses": ["electronics"],
              "base_color": [0.1, 0.2, 0.3], "specular_roughness": 0.4
            }"#,
        );
        assert_eq!(plain, described, "a preset's details took its thumbnail with them");
        assert_ne!(plain, name(r#"{"name": "ABS", "type": "plastic", "base_color": [0.1, 0.2, 0.3], "specular_roughness": 0.5}"#));
        assert_ne!(plain, name(r#"{"name": "ABS", "type": "metal", "base_color": [0.1, 0.2, 0.3], "specular_roughness": 0.4}"#));
        assert_ne!(plain, name(r#"{"name": "ABS", "type": "plastic", "base_color": [0.1, 0.2, 0.3], "specular_roughness": 0.4, "graph": {"nodes": []}}"#));
        // A number is the number, however it is written.
        assert_eq!(name(r#"{"specular_roughness": 0.40}"#), name(r#"{"specular_roughness":4e-1}"#));
    }

    /// The thumbnails the library ships with, rendered as the shelf renders
    /// a tile, at [`crate::thumbnail::SHIPPED_PIXELS`]: `cargo test -p
    /// tequila-app --release ship_the_library_thumbnails -- --ignored`
    /// before a release whose presets changed. Writes `thumbnails/look-N`
    /// beside the standard library: only the presets whose look has no
    /// thumbnail there, and takes away those no preset looks like now, so a
    /// handful of new or changed presets take minutes, not the whole
    /// library's three quarters of an hour. With `TEQUILA_SHIP_ALL=1`, every
    /// one again from an empty folder: after a change to the renderer or the
    /// preview that alters presets whose files did not change.
    #[test]
    #[ignore]
    fn ship_the_library_thumbnails() {
        use rayon::prelude::*;
        let all = std::env::var_os("TEQUILA_SHIP_ALL").is_some();
        let folder = standard_library_path().join("thumbnails").join(format!("look-{}", crate::thumbnail::THUMBNAIL_LOOK));
        if all {
            let _ = std::fs::remove_dir_all(standard_library_path().join("thumbnails"));
        }
        std::fs::create_dir_all(&folder).expect("writable");
        let (entries, errors) = library::read_directory(&standard_library_path());
        assert!(errors.is_empty(), "{errors:?}");
        // The file each preset's look is kept in.
        let named: Vec<(&LibraryEntry, String)> = entries
            .iter()
            .map(|entry| {
                let path = std::path::Path::new(&entry.path);
                let preset = std::fs::read(path).expect("readable");
                (entry, crate::thumbnail::shipped_name(path.file_stem().unwrap().to_str().unwrap(), &preset))
            })
            .collect();
        // A thumbnail no preset looks like any more is taken away.
        let wanted: BTreeSet<&str> = named.iter().map(|(_, name)| name.as_str()).collect();
        let mut stale = 0;
        for file in std::fs::read_dir(&folder).expect("readable").flatten() {
            if file.file_name().to_str().is_some_and(|name| !wanted.contains(name)) {
                std::fs::remove_file(file.path()).expect("removable");
                stale += 1;
            }
        }
        let to_make: Vec<&(&LibraryEntry, String)> = named.iter().filter(|(_, name)| all || !folder.join(name).is_file()).collect();
        println!("{} presets: {} to render, {stale} out of date taken away", named.len(), to_make.len());
        let device = Device::shared().expect("embree");
        let environment = Arc::new(tequila_scene::demo::preview_environment());
        let settings = tile_settings(crate::thumbnail::SHIPPED_PIXELS);
        let done = std::sync::atomic::AtomicUsize::new(0);
        to_make.par_iter().for_each(|(entry, name)| {
            let name = name.clone();
            let settings = PreviewSettings { uv_unit: entry.preview_uv_unit, ..settings };
            let thumbnail = render_thumbnail_textured(&device, &entry.graph, picture_table(&entry.textures), environment.clone(), settings).expect("renders");
            // A clear material renders at twice the size, for its edges, and
            // is kept at the tile's.
            let developed = egui::ColorImage::from_rgba_unmultiplied([thumbnail.width, thumbnail.height], &crate::thumbnail::develop_rgba(&thumbnail));
            let image = crate::thumbnail::fit(developed, crate::thumbnail::SHIPPED_PIXELS);
            let rgba: Vec<u8> = image.pixels.iter().flat_map(|p| p.to_array()).collect();
            crate::thumbnail::DiskCache::write_png(&folder.join(name), image.size[0], image.size[1], &rgba).expect("writable");
            let n = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            if n % 25 == 0 {
                println!("{n} of {}", to_make.len());
            }
        });
        println!("wrote {} thumbnails to {}", to_make.len(), folder.display());
    }

    /// Every preset the library ships finds the thumbnail shipped for it, as
    /// it looks now: `cargo test -p tequila-app every_preset_finds_its_shipped_thumbnail
    /// -- --ignored` after `ship_the_library_thumbnails`, or before a release,
    /// to see none renders on the person's machine. Not run on every build:
    /// a preset's look changed without its thumbnail made again is slower
    /// to show, not wrong.
    #[test]
    #[ignore]
    fn every_preset_finds_its_shipped_thumbnail() {
        // The test shelf ships none; this one looks where the library does.
        let mut tab = tab();
        tab.shipped = shipped_folder();
        tab.find_shipped();
        let missing: Vec<&str> = tab.entries.iter().zip(&tab.shipped_files).filter(|(e, f)| e.source == library::Source::Standard && f.is_none()).map(|(e, _)| e.name.as_str()).collect();
        assert!(tab.shipped.is_some(), "no shipped thumbnails for this look");
        assert!(missing.is_empty(), "{} presets have no shipped thumbnail, such as {:?}", missing.len(), &missing[..missing.len().min(8)]);
    }

    /// A user's folder for the tests' shelves: one that does not exist, as a
    /// first run's does not, and that nothing makes.
    fn no_materials_of_their_own() -> std::path::PathBuf {
        let folder = std::env::temp_dir().join(format!("tequila-library-none-{}", std::process::id())).join("library");
        assert!(!folder.exists(), "{} was made", folder.display());
        folder
    }

    /// A folder of its own for each test, emptied first.
    fn scratch_cache(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("tequila-library-cache-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// A thumbnail rendered in one launch is shown by the next without
    /// rendering it again. The whole library is path traced and denoised to
    /// make its tiles, and doing that on every start kept the shelf grey for
    /// the first minute of every session.
    #[test]
    fn a_thumbnail_is_rendered_once_not_every_launch() {
        let folder = scratch_cache("relaunch");
        let context = egui::Context::default();
        let mut first = tab_keeping_in(&folder);
        let key = graph_key(&first.entries[0].graph);
        first.queued.push(0);
        first.render_queued(&context);
        settle(&mut first, &context, 0, key);
        assert!(first.thumbnails.contains_key(&key));
        drop(first);

        let mut next = tab_keeping_in(&folder);
        next.queued.push(0);
        next.render_queued(&context);
        assert_eq!(next.previews.waiting(), (0, 0), "the next launch rendered the thumbnail again");
        assert_eq!(
            next.thumbnails.get(&key).expect("the next launch shows it at once").size(),
            [96, 96]
        );
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// A tile is rendered at the pixels it covers, on any screen.
    #[test]
    fn a_tile_is_rendered_at_the_size_it_is_drawn() {
        assert_eq!(tile_pixels(96.0, 1.0), 96);
        assert_eq!(tile_pixels(109.0, 1.0), 144);
        assert_eq!(tile_pixels(96.0, 2.0), 192);
        assert_eq!(tile_pixels(114.0, 2.0), 240);
        assert_eq!(tile_pixels(40.0, 1.0), 96, "a small tile keeps the kept thumbnails");
        assert_eq!(tile_pixels(320.0, 2.0), 384, "one tile across the panel is bounded");
        // The thumbnails kept at 96 and 192 keep their keys.
        assert_eq!(crate::thumbnail::sized_key(7, 96), 7);
        assert_eq!(crate::thumbnail::sized_key(7, 192), crate::thumbnail::dense_key(7, 2));
        let others = [144, 240, 288, 336, 384].map(|pixels| crate::thumbnail::sized_key(7, pixels));
        assert!(others.iter().all(|&key| key != 7 && key != crate::thumbnail::dense_key(7, 2)));
    }

    /// A preview smaller than its tile is rendered again at the tile's size,
    /// and shown until then: on a Mac the shelf kept spheres of 96 pixels
    /// drawn over 228 for a whole session.
    #[test]
    fn a_preview_smaller_than_its_tile_is_rendered_again() {
        let folder = scratch_cache("larger");
        let context = egui::Context::default();
        let mut tab = tab_keeping_in(&folder);
        let key = graph_key(&tab.entries[0].graph);
        let small = context.load_texture("small", egui::ColorImage::new([96, 96], egui::Color32::GRAY), egui::TextureOptions::LINEAR);
        tab.thumbnails.insert(key, small);
        tab.queued.push(0);
        tab.render_queued(&context);
        assert_eq!(tab.previews.waiting(), (0, 0), "a tile of 96 pixels was rendered again");

        tab.tile_pixels = 144;
        tab.queued.push(0);
        tab.render_queued(&context);
        assert_eq!(tab.thumbnails.get(&key).unwrap().size(), [96, 96], "the smaller one is shown meanwhile");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
        while tab.thumbnails.get(&key).unwrap().size()[0] < 144 {
            assert!(std::time::Instant::now() < deadline, "a larger tile did not render its preview again");
            tab.queued.push(0);
            tab.render_queued(&context);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(tab.thumbnails.get(&key).unwrap().size(), [144, 144]);
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// The bundled library has to be found from a development checkout, or the
    /// browser is empty every time anyone runs the app from source.
    #[test]
    fn the_standard_library_is_found() {
        let tab = tab();
        assert!(
            tab.entries().len() >= 50,
            "found {} presets at {:?}",
            tab.entries().len(),
            standard_library_path()
        );
        assert!(tab.problems.is_empty(), "{:?}", tab.problems);
    }

    /// The column count must not follow the width it is given without limit.
    ///
    /// This is a regression test for a layout feedback loop that made the app
    /// unusable. egui's `Grid` remembers its column layout between frames, and
    /// a resizable side panel grows to fit its contents. A first frame measured
    /// against an unconstrained width laid out over a hundred columns; the
    /// panel grew to hold them; the viewport was squeezed to nothing and the
    /// scene could not be seen at all.
    ///
    /// Tested against the calculation rather than against a rendered layout,
    /// because the rendered version cannot distinguish it: separators and
    /// wrapped rows legitimately fill whatever container they are in, so
    /// measuring the panel measures them rather than the grid.
    #[test]
    fn the_column_count_does_not_follow_an_unbounded_width() {
        // What an unconstrained first frame offers: no more than the widest
        // panel holds.
        assert_eq!(
            columns_for(9984.0, 64.0),
            columns_for(MAX_PANEL_WIDTH, 64.0),
            "an unbounded width gave {} columns",
            columns_for(9984.0, 64.0)
        );
        assert!(columns_for(f32::INFINITY, 64.0) <= 16);
        assert!(columns_for(f32::INFINITY, 40.0) <= 16);
        assert_eq!(across(f32::INFINITY, LIST_LEAST), across(MAX_PANEL_WIDTH, LIST_LEAST));

        // Realistic panel widths still fit a sensible number.
        assert_eq!(columns_for(240.0, 64.0), 3);
        assert_eq!(columns_for(180.0, 64.0), 2);

        // A narrow panel, or an enormous thumbnail, still shows one.
        assert_eq!(columns_for(20.0, 64.0), 1);
        assert_eq!(columns_for(240.0, 1000.0), 1);
        assert_eq!(columns_for(0.0, 0.0), 1);
    }

    /// Filtering composes: a shelf and a search narrow together rather than one
    /// overriding the other.
    #[test]
    fn shelves_and_search_narrow_together() {
        let mut tab = tab();
        let everything = tab.visible(&BTreeSet::new()).len();

        tab.query = "metal".into();
        let searched = tab.visible(&BTreeSet::new()).len();
        assert!(searched > 0 && searched < everything);

        tab.shelf = Shelf::Favorites;
        assert!(
            tab.visible(&BTreeSet::new()).is_empty(),
            "an empty favorites shelf should show nothing regardless of search"
        );

        let name = tab.entries()[0].name.clone();
        tab.favorites.insert(name.clone());
        tab.query.clear();
        let favorites = tab.visible(&BTreeSet::new());
        assert_eq!(favorites.len(), 1);
        assert_eq!(tab.entries()[favorites[0]].name, name);
    }

    /// Favorites and Recent are what they were after a restart. They were
    /// in memory only, and a community member lost every favorite updating
    /// the Mac application.
    #[test]
    fn favorites_and_recent_outlive_a_restart() {
        let folder = std::env::temp_dir().join(format!("tequila-shelves-{}", std::process::id()));
        let files = || ShelfFiles { favorites: folder.join("favorites.txt"), recent: folder.join("recent-materials.txt") };
        let mut before = tab();
        before.keep_shelves(files());
        let (a, b) = (before.entries()[0].name.clone(), before.entries()[1].name.clone());
        before.toggle_favorite(&a);
        before.toggle_favorite(&b);
        before.toggle_favorite(&a);
        before.note_used(&a);
        before.note_used(&b);

        let mut after = tab();
        after.keep_shelves(files());
        assert_eq!(after.favorites, BTreeSet::from([b.clone()]));
        assert_eq!(after.recent, vec![b, a]);
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// Recently-used keeps the most recent first, without duplicates.
    #[test]
    fn recent_is_ordered_and_deduplicated() {
        let mut tab = tab();
        tab.note_used("A");
        tab.note_used("B");
        tab.note_used("A");
        assert_eq!(tab.recent, vec!["A".to_string(), "B".to_string()]);

        for i in 0..40 {
            tab.note_used(&format!("m{i}"));
        }
        assert!(tab.recent.len() <= 24, "recent grew without bound");
    }

    /// Two materials with identical parameters share a preview; changing one
    /// gives it a new key, which is what makes the cache correct rather than
    /// merely fast.
    #[test]
    fn the_preview_key_follows_the_material() {
        use tequila_materials::material_type::MaterialType;
        let a = MaterialType::Plastic.defaults();
        let b = MaterialType::Plastic.defaults();
        assert_eq!(content_key(&a), content_key(&b));

        let changed = Material {
            specular_roughness: a.specular_roughness + 0.1,
            ..a.clone()
        };
        assert_ne!(
            content_key(&a),
            content_key(&changed),
            "a changed material reused its old preview"
        );
    }

    /// The user's own materials are read from the shelf's folder for them,
    /// and again from there when it changes; a test's shelf has none of the
    /// person's, whatever the computer running it has saved. The person's
    /// came first on the shelf and under the same names as the standard
    /// library's, and failed the tests below on one computer and not on
    /// another.
    #[test]
    fn the_users_materials_are_read_from_the_shelfs_folder() {
        let tab = tab();
        assert!(tab.entries().iter().all(|e| e.source == library::Source::Standard), "a test's shelf has the person's materials");
        let folder = scratch_cache("mine");
        let mut mine = tab_reading(&scratch_cache("mine-previews"), folder.clone());
        assert_eq!(mine.entries().len(), tab.entries().len(), "the folder is not there yet: nothing of their own");
        let preset = tab.entries().iter().find(|e| e.textures.is_empty()).expect("a preset without pictures");
        std::fs::create_dir_all(&folder).unwrap();
        let saved = folder.join("Saved.json");
        std::fs::copy(&preset.path, &saved).unwrap();
        mine.reload();
        let own: Vec<&LibraryEntry> = mine.entries().iter().filter(|e| e.source == library::Source::User).collect();
        assert_eq!(own.len(), 1, "{:?}", own.iter().map(|e| &e.name).collect::<Vec<_>>());
        assert_eq!(std::path::Path::new(&own[0].path), saved);
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// The "in project" shelf reflects the document, not the library.
    #[test]
    fn the_in_project_shelf_follows_the_document() {
        let mut tab = tab();
        tab.shelf = Shelf::InProject;
        assert!(tab.visible(&BTreeSet::new()).is_empty());

        let name = tab.entries()[3].name.clone();
        let in_project: BTreeSet<String> = [name.clone()].into_iter().collect();
        let visible = tab.visible(&in_project);
        assert_eq!(visible.len(), 1);
        assert_eq!(tab.entries()[visible[0]].name, name);
    }

    /// Dragged wider, the shelf reflows: three thumbnails across where the
    /// browser as it opens has two, more icons, and a list and the cards
    /// two across once there is room for two; every view still runs edge
    /// to edge.
    #[test]
    fn the_shelf_reflows_as_the_browser_widens() {
        // The shelf in a panel that wide: its margins taken off.
        let at = |panel: f32, view: View| view.layout(panel - 24.0, 96.0, 15.0);
        assert_eq!(at(PANEL_WIDTH, View::Thumbnails).columns, 2);
        assert_eq!(at(380.0, View::Thumbnails).columns, 3);
        assert_eq!(at(MAX_PANEL_WIDTH, View::Thumbnails).columns, 6);
        assert!(at(380.0, View::Icons).columns > at(PANEL_WIDTH, View::Icons).columns);
        assert_eq!((at(PANEL_WIDTH, View::List).columns, at(PANEL_WIDTH, View::Cards).columns), (1, 1));
        assert_eq!((at(520.0, View::List).columns, at(520.0, View::Cards).columns), (2, 1));
        assert_eq!((at(600.0, View::List).columns, at(600.0, View::Cards).columns), (2, 2));
        for panel in [PANEL_WIDTH, 380.0, 520.0, 600.0, MAX_PANEL_WIDTH] {
            let width = panel - 24.0;
            for view in View::ALL {
                let layout = at(panel, view);
                let used = layout.size * layout.columns as f32 + GAP * (layout.columns as f32 - 1.0);
                assert!(used <= width && used > width - layout.columns as f32 - 1.0, "{view:?} in {panel}: {used} of {width}, {layout:?}");
            }
        }
    }

    /// Frames of a window with the browser's panel in it, its contents far
    /// wider than it, and the viewport beside it.
    struct Window {
        ctx: egui::Context,
        time: f64,
    }

    impl Window {
        /// A frame of the window `wide` points across, the panel left at
        /// `width`: the width it was shown at.
        fn frame(&mut self, width: &mut f32, wide: f32, events: Vec<egui::Event>) -> f32 {
            self.time += 0.05;
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(wide, 800.0));
            let input = egui::RawInput { screen_rect: Some(screen), time: Some(self.time), events, ..Default::default() };
            let mut drawn = 0.0;
            let _ = self.ctx.run(input, |ctx| {
                let (panel, shown) = panel(ctx, *width);
                let rect = panel.show(ctx, |ui| ui.allocate_space(egui::vec2(3000.0, 40.0))).response.rect;
                keep_dragged_width(ctx, width, rect, shown);
                egui::CentralPanel::default().show(ctx, |_| {});
                drawn = shown.width;
            });
            drawn
        }

        /// The panel's edge dragged from `from` to `to` across the window.
        fn drag(&mut self, width: &mut f32, wide: f32, from: f32, to: f32) {
            let at = |x: f32| egui::pos2(x, 400.0);
            let press = |x: f32, pressed: bool| egui::Event::PointerButton { pos: at(x), button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
            self.frame(width, wide, vec![egui::Event::PointerMoved(at(from))]);
            self.frame(width, wide, vec![press(from, true)]);
            for step in 1..=8 {
                self.frame(width, wide, vec![egui::Event::PointerMoved(at(from + (to - from) * step as f32 / 8.0))]);
            }
            self.frame(width, wide, vec![press(to, false)]);
        }
    }

    /// The browser's edge drags it wider and the width is kept, whatever
    /// its contents ask for; never past the widest, nor narrower than it
    /// opens; and a window too narrow for it shows it narrower, keeping
    /// the width for when the window is wide again.
    #[test]
    fn the_browsers_edge_drags_and_its_width_is_kept() {
        let mut window = Window { ctx: egui::Context::default(), time: 0.0 };
        let mut width = PANEL_WIDTH;
        for _ in 0..3 {
            assert_eq!(window.frame(&mut width, 1600.0, Vec::new()), PANEL_WIDTH, "contents three thousand points wide widened the browser");
        }

        window.drag(&mut width, 1600.0, PANEL_WIDTH - 2.0, 420.0);
        assert!((width - 420.0).abs() <= 2.5, "the edge dragged to 420 left the browser {width} wide");
        let dragged = width;
        for _ in 0..3 {
            assert_eq!(window.frame(&mut width, 1600.0, Vec::new()), dragged, "the width did not stay");
        }

        // Past the widest it stops there.
        let edge = width - 2.0;
        window.drag(&mut width, 1600.0, edge, 1500.0);
        assert_eq!(width, MAX_PANEL_WIDTH);
        // A window too narrow for it: as wide as leaves the viewport its
        // share, and the width kept for later.
        assert_eq!(window.frame(&mut width, 1000.0, Vec::new()), 1000.0 - VIEWPORT_KEEPS);
        assert_eq!(width, MAX_PANEL_WIDTH);
        assert_eq!(window.frame(&mut width, 1600.0, Vec::new()), MAX_PANEL_WIDTH);
        // Never narrower than it opens.
        window.drag(&mut width, 1600.0, MAX_PANEL_WIDTH - 2.0, 40.0);
        assert_eq!(width, PANEL_WIDTH);
    }
}

/// Show a file in the platform's file manager.
///
/// Best effort and deliberately silent on failure: this is a convenience, and
/// an error dialog because a file manager is missing would be worse than the
/// button quietly doing nothing on a machine that has none.
pub(crate) fn reveal(path: &str) {
    if path.is_empty() {
        return;
    }
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("explorer")
        .arg(format!("/select,{path}"))
        .spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open")
        .arg("-R")
        .arg(path)
        .spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let folder = std::path::Path::new(path)
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        let _ = std::process::Command::new("xdg-open").arg(folder).spawn();
    }
}
