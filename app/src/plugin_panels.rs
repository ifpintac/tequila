//! What a plugin's panel is made of: the elements a `plugin.json` - or the
//! plugin's code, while it runs - lays a panel out with, read and checked.
//!
//! A panel was once a column of fields. It is now a tree: rows, columns,
//! groups, sections that fold, tabs, grids and scrolling areas hold the
//! fields, and beside the fields there are headings, styled text, sliders,
//! segmented choices, pictures, progress bars, tables and a canvas the
//! plugin draws on. Every one of them is data. Tequila draws it, in its own
//! look, and the plugin's code never runs inside Tequila: what a plugin can
//! put on screen is what this module accepts, within the limits below, so
//! a plugin with a panel is no more trusted than one without.
//!
//! A panel of the old kind - a flat list of the first nine field types -
//! reads and draws exactly as it did.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use tequila_format::json::Value;

/// How deep containers may nest.
pub const MAX_DEPTH: usize = 12;
/// How many elements one panel may hold, containers included.
pub const MAX_ELEMENTS: usize = 4000;
/// How many rows a table may hold.
pub const MAX_ROWS: usize = 5000;
/// How many shapes a canvas may hold.
pub const MAX_SHAPES: usize = 20_000;
/// How many options a choice may offer.
pub const MAX_OPTIONS: usize = 1000;

/// Every element type this build draws, for the guide and for errors.
pub const TYPES: &[&str] = &[
    "number", "slider", "text", "toggle", "choice", "colour", "file", "folder", "label", "heading", "button", "separator", "space", "progress",
    "image", "table", "canvas", "row", "column", "columns", "group", "section", "tabs", "grid", "scroll",
];

/// Where a panel is drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Dock {
    /// A small window of its own over the view: the old kind.
    #[default]
    Float,
    /// A panel along the window's left edge.
    Left,
    /// A panel along the window's right edge, beside the inspector.
    Right,
    /// A panel along the bottom, under the view.
    Bottom,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PanelSpec {
    pub id: String,
    pub title: String,
    /// The elements, top to bottom: the old flat list, or the top of a tree.
    pub fields: Vec<Field>,
    pub dock: Dock,
    /// Its width (a floating or side panel) or height (a bottom one) when
    /// it first opens, in points.
    pub width: Option<f32>,
    pub height: Option<f32>,
    /// Whether the person can resize it. Old panels sized to what they hold.
    pub resizable: bool,
}

/// One element of a panel.
#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    /// Its name in the panel's values and in `update`; made up (starting
    /// with `_`) for an element that was given none and needs none.
    pub id: String,
    pub label: String,
    pub kind: FieldKind,
    /// Shown when the pointer rests on it.
    pub tooltip: String,
    /// Greyed out and not clickable when false.
    pub enabled: bool,
    /// Not drawn at all when false.
    pub visible: bool,
    /// Its width in points, where the element would otherwise take what
    /// is left of its row.
    pub width: Option<f32>,
    /// The command its change, click or selection runs, with the panel's
    /// values: `on_change` for an input, `on_click` for a picture or a
    /// canvas, `on_select` for a table.
    pub on_change: Option<String>,
    /// Run `on_change` while a slider is being dragged or text typed, not
    /// only when it is let go of.
    pub live: bool,
    /// The JSON it was read from, so a change sent by the plugin's code is
    /// laid over it and read again with the same checks.
    pub source: Value,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChoiceStyle {
    #[default]
    Dropdown,
    /// A column of round buttons.
    Radio,
    /// One segmented control, every option visible: for a few short ones.
    Buttons,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ButtonStyle {
    #[default]
    Normal,
    /// Filled in the accent: the one thing the panel is for.
    Primary,
    /// In the danger colour: something that removes or resets.
    Danger,
    Small,
    /// Text that looks like a link.
    Link,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextStyle {
    #[default]
    Hint,
    Body,
    Strong,
    Heading,
    Mono,
    Success,
    Warning,
    Error,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Select {
    #[default]
    None,
    Single,
    Multi,
}

/// A colour: sRGB 0-1 with alpha, or one of the interface's own, which
/// follow light and dark.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ink {
    Rgba([f32; 4]),
    Accent,
    Text,
    Dim,
    Faint,
    Line,
    Field,
    Card,
    Danger,
    Success,
    Warning,
}

/// One shape on a canvas, in the canvas's own coordinates (`view`).
#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    /// A line through the points; `closed` joins the last to the first.
    Line { points: Vec<[f32; 2]>, width: f32, ink: Ink, closed: bool },
    Rect { rect: [f32; 4], fill: Option<Ink>, stroke: Option<Ink>, width: f32, radius: f32 },
    Circle { centre: [f32; 2], radius: f32, fill: Option<Ink>, stroke: Option<Ink>, width: f32 },
    /// A filled outline; egui fills convex ones correctly.
    Polygon { points: Vec<[f32; 2]>, fill: Option<Ink>, stroke: Option<Ink>, width: f32 },
    /// `align` is -1 (left), 0 (centred) or 1 (right) on `at`.
    Text { text: String, at: [f32; 2], size: f32, ink: Ink, align: i8 },
    /// A picture filling `rect`.
    Image { path: String, rect: [f32; 4] },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tab {
    pub title: String,
    pub children: Vec<Field>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FieldKind {
    /// A number: a small box dragged sideways (the old kind), or with
    /// `slider` Tequila's own field, the name on the left, the value on the
    /// right and the proportion of the range filled behind them.
    Number { min: f64, max: f64, step: f64, default: f64, slider: bool, suffix: String, decimals: Option<usize>, logarithmic: bool },
    /// Text, on one line or - with `lines` over 1 - in a box that tall.
    Text { default: String, lines: usize, hint: String },
    Toggle { default: bool },
    Choice { options: Vec<String>, default: String, style: ChoiceStyle },
    /// sRGB, 0 to 1, as a swatch shows it.
    Colour { default: [f32; 3] },
    /// Runs `command` with the panel's values.
    Button { command: String, style: ButtonStyle, icon: Option<String> },
    /// Text the plugin can change as it works: a hint, by default, as the
    /// old label was, or styled.
    Label { text: String, style: TextStyle, ink: Option<Ink>, size: Option<f32> },
    /// A file or folder on this computer, typed or chosen with a Browse
    /// button: a file to open (`save` false) or write (`save` true), of
    /// `extensions` when given, or a `folder`.
    Path { folder: bool, save: bool, extensions: Vec<String>, default: String },
    Separator,
    Space { size: f32 },
    /// A bar from 0 to 1, or - with no value - one that says "working".
    Progress { value: Option<f64>, text: String },
    /// A picture: a file in the plugin's folder, or - named by its code -
    /// anywhere, such as a render it just made.
    Image { path: String, width: Option<f32>, height: Option<f32>, rounding: f32 },
    /// Rows of text under column names; rows can be chosen when `select`.
    Table { columns: Vec<String>, rows: Vec<Vec<String>>, select: Select, height: f32, default: Value },
    /// A surface the plugin draws on with shapes, telling it of clicks and
    /// drags in its own coordinates.
    Canvas { height: f32, view: [f32; 4], background: Option<Ink>, shapes: Vec<Shape>, on_drag: Option<String> },
    /// Side by side, in the order given.
    Row { children: Vec<Field>, wrap: bool },
    /// One under another: inside a row or columns, to stack.
    Column { children: Vec<Field> },
    /// Each child a column of equal width.
    Columns { children: Vec<Field> },
    /// A card around its children, with a title if it has one.
    Group { title: String, children: Vec<Field> },
    /// A card that folds open and shut.
    Section { title: String, open: bool, children: Vec<Field> },
    /// Pages, one shown at a time; its value is the page showing.
    Tabs { tabs: Vec<Tab>, default: usize },
    /// Children laid into `columns` columns, row by row.
    Grid { columns: usize, striped: bool, children: Vec<Field> },
    /// A fixed height that scrolls.
    Scroll { height: f32, children: Vec<Field> },
}

impl FieldKind {
    /// The elements inside it, if it holds any.
    pub fn children(&self) -> Vec<&Field> {
        match self {
            FieldKind::Row { children, .. }
            | FieldKind::Column { children }
            | FieldKind::Columns { children }
            | FieldKind::Group { children, .. }
            | FieldKind::Section { children, .. }
            | FieldKind::Grid { children, .. }
            | FieldKind::Scroll { children, .. } => children.iter().collect(),
            FieldKind::Tabs { tabs, .. } => tabs.iter().flat_map(|t| t.children.iter()).collect(),
            _ => Vec::new(),
        }
    }

    fn children_mut(&mut self) -> Vec<&mut Field> {
        match self {
            FieldKind::Row { children, .. }
            | FieldKind::Column { children }
            | FieldKind::Columns { children }
            | FieldKind::Group { children, .. }
            | FieldKind::Section { children, .. }
            | FieldKind::Grid { children, .. }
            | FieldKind::Scroll { children, .. } => children.iter_mut().collect(),
            FieldKind::Tabs { tabs, .. } => tabs.iter_mut().flat_map(|t| t.children.iter_mut()).collect(),
            _ => Vec::new(),
        }
    }
}

impl Field {
    /// The value it starts with in the panel's values, if it has one.
    pub fn default_value(&self) -> Option<Value> {
        Some(match &self.kind {
            FieldKind::Number { default, .. } => Value::Number(*default),
            FieldKind::Text { default, .. } => Value::String(default.clone()),
            FieldKind::Toggle { default } => Value::Bool(*default),
            FieldKind::Choice { default, .. } => Value::String(default.clone()),
            FieldKind::Colour { default } => Value::Array(default.iter().map(|c| Value::Number(*c as f64)).collect()),
            FieldKind::Label { text, .. } => Value::String(text.clone()),
            FieldKind::Path { default, .. } => Value::String(default.clone()),
            FieldKind::Table { default, .. } => default.clone(),
            FieldKind::Tabs { default, .. } => Value::Number(*default as f64),
            _ => return None,
        })
    }

    /// The commands it can run: a button's, its `on_change`, a canvas's drag.
    pub fn commands(&self) -> Vec<&str> {
        let mut out = Vec::new();
        if let FieldKind::Button { command, .. } = &self.kind {
            out.push(command.as_str());
        }
        if let FieldKind::Canvas { on_drag: Some(command), .. } = &self.kind {
            out.push(command.as_str());
        }
        if let Some(command) = &self.on_change {
            out.push(command.as_str());
        }
        out
    }
}

impl PanelSpec {
    /// Every element, depth first.
    pub fn walk(&self) -> Vec<&Field> {
        fn visit<'a>(fields: &'a [Field], out: &mut Vec<&'a Field>) {
            for field in fields {
                out.push(field);
                for child in field.kind.children() {
                    visit(std::slice::from_ref(child), out);
                }
            }
        }
        let mut out = Vec::new();
        for field in &self.fields {
            out.push(field);
            for child in field.kind.children() {
                visit(std::slice::from_ref(child), &mut out);
            }
        }
        out
    }

    /// Every command an element of it runs.
    pub fn commands(&self) -> Vec<&str> {
        self.walk().into_iter().flat_map(|f| f.commands()).collect()
    }

    pub fn find(&self, id: &str) -> Option<&Field> {
        self.walk().into_iter().find(|f| f.id == id)
    }

    pub fn find_mut(&mut self, id: &str) -> Option<&mut Field> {
        fn search<'a>(fields: &'a mut [Field], id: &str) -> Option<&'a mut Field> {
            for field in fields {
                if field.id == id {
                    return Some(field);
                }
                for child in field.kind.children_mut() {
                    if let Some(found) = search(std::slice::from_mut(child), id) {
                        return Some(found);
                    }
                }
            }
            None
        }
        search(&mut self.fields, id)
    }

    /// The starting values of every element that has one.
    pub fn default_values(&self) -> BTreeMap<String, Value> {
        self.walk().into_iter().filter_map(|f| f.default_value().map(|v| (f.id.clone(), v))).collect()
    }

    /// Lay `props` over the element `id` and read it again: how a plugin's
    /// code changes a choice's options, a table's rows, a canvas's shapes,
    /// a container's children, or greys a button out. The element is left
    /// as it was if the result does not read.
    pub fn update(&mut self, id: &str, props: &BTreeMap<String, Value>) -> Result<(), String> {
        let panel = self.id.clone();
        let total = self.walk().len();
        let field = self.find_mut(id).ok_or_else(|| format!("panel `{panel}` has no element `{id}`"))?;
        let mut source = match &field.source {
            Value::Object(map) => map.clone(),
            _ => BTreeMap::new(),
        };
        // `value` is kept too: it is what a progress bar shows, and read by
        // nothing else.
        for (key, value) in props {
            if key != "id" {
                source.insert(key.clone(), value.clone());
            }
        }
        source.insert("id".into(), Value::String(field.id.clone()));
        let before = count(field);
        let mut reader = Reader { from_code: true, count: total - before };
        let fresh = reader.field(&Value::Object(source), 0, &panel)?;
        *field = fresh;
        Ok(())
    }
}

/// How many elements it is, itself and all it holds.
fn count(field: &Field) -> usize {
    1 + field.kind.children().into_iter().map(count).sum::<usize>()
}

/// Read a panel from its JSON: one of a manifest's `panels`, or one a
/// plugin's code shows (`from_code`), which may name pictures anywhere on
/// this computer rather than only inside its folder.
pub fn parse_panel(panel: &Value, from_code: bool) -> Result<PanelSpec, String> {
    let id = text(panel, "id").ok_or("a panel has no `id`")?;
    let title = text(panel, "title").unwrap_or_else(|| id.clone());
    let dock = match text(panel, "dock").as_deref() {
        None | Some("float") | Some("window") => Dock::Float,
        Some("left") => Dock::Left,
        Some("right") => Dock::Right,
        Some("bottom") => Dock::Bottom,
        Some(other) => return Err(format!("panel `{id}`: `dock` is float, left, right or bottom, not {other}")),
    };
    let width = number(panel, "width").map(|w| w.clamp(120.0, 1600.0) as f32);
    let height = number(panel, "height").map(|h| h.clamp(80.0, 1200.0) as f32);
    let resizable = panel.get("resizable").and_then(Value::as_bool).unwrap_or(dock != Dock::Float || width.is_some() || height.is_some());
    let mut reader = Reader { from_code, count: 0 };
    let fields = reader.children(panel.get("fields"), 0, &id)?;
    Ok(PanelSpec { id, title, fields, dock, width, height, resizable })
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(|v| v.as_str()).map(str::to_string)
}

fn number(value: &Value, key: &str) -> Option<f64> {
    value.get(key).and_then(Value::as_f64).filter(|n| n.is_finite())
}

/// A number or a string as a cell shows it.
fn cell(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Number(n) if n.fract() == 0.0 && n.abs() < 1e15 => format!("{}", *n as i64),
        Value::Number(n) => format!("{n:.3}").trim_end_matches('0').trim_end_matches('.').to_string(),
        Value::Bool(b) => if *b { "yes" } else { "no" }.into(),
        Value::Null => String::new(),
        _ => "…".into(),
    }
}

/// A colour from JSON: `[r, g, b]` or `[r, g, b, a]` in sRGB 0-1, `"#rrggbb"`
/// or `"#rrggbbaa"`, or the name of one of the interface's own.
pub fn ink(value: &Value) -> Option<Ink> {
    match value {
        Value::Array(_) => {
            let c = value.as_f32_array()?;
            match c.len() {
                3 => Some(Ink::Rgba([c[0], c[1], c[2], 1.0])),
                4 => Some(Ink::Rgba([c[0], c[1], c[2], c[3]])),
                _ => None,
            }
        }
        Value::String(s) => {
            let s = s.trim();
            if let Some(hex) = s.strip_prefix('#') {
                let byte = |i: usize| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok().map(|b| b as f32 / 255.0);
                return match hex.len() {
                    6 => Some(Ink::Rgba([byte(0)?, byte(2)?, byte(4)?, 1.0])),
                    8 => Some(Ink::Rgba([byte(0)?, byte(2)?, byte(4)?, byte(6)?])),
                    _ => None,
                };
            }
            Some(match s {
                "accent" => Ink::Accent,
                "text" => Ink::Text,
                "dim" => Ink::Dim,
                "faint" => Ink::Faint,
                "line" => Ink::Line,
                "field" => Ink::Field,
                "card" => Ink::Card,
                "danger" | "error" => Ink::Danger,
                "success" => Ink::Success,
                "warning" => Ink::Warning,
                _ => return None,
            })
        }
        _ => None,
    }
}

/// A path a manifest names must stay inside the plugin's folder; one its
/// code names may be anywhere, as its code can read anywhere already.
fn picture_path(path: &str, from_code: bool, what: &str) -> Result<String, String> {
    let normal = path.replace('\\', "/");
    if from_code {
        return Ok(path.to_string());
    }
    if std::path::Path::new(path).is_absolute() || normal.starts_with('/') || normal.split('/').any(|p| p == ".." || p.contains(':')) {
        return Err(format!("{what}: a picture in plugin.json must be a path inside the plugin's folder, not {path}"));
    }
    Ok(normal)
}

fn point(value: &Value) -> Option<[f32; 2]> {
    let p = value.as_f32_array()?;
    (p.len() == 2 && p.iter().all(|c| c.is_finite())).then(|| [p[0], p[1]])
}

fn points(value: Option<&Value>) -> Vec<[f32; 2]> {
    value.map(|v| v.as_array().iter().filter_map(point).collect()).unwrap_or_default()
}

fn four(value: Option<&Value>) -> Option<[f32; 4]> {
    let r = value?.as_f32_array()?;
    (r.len() == 4 && r.iter().all(|c| c.is_finite())).then(|| [r[0], r[1], r[2], r[3]])
}

/// Read a canvas's shapes; one that does not read is an error naming it.
pub fn parse_shapes(value: Option<&Value>, from_code: bool, canvas: &str) -> Result<Vec<Shape>, String> {
    let list = value.map(|v| v.as_array()).unwrap_or(&[]);
    if list.len() > MAX_SHAPES {
        return Err(format!("canvas `{canvas}` has {} shapes; the most is {MAX_SHAPES}", list.len()));
    }
    let mut shapes = Vec::with_capacity(list.len());
    for (index, shape) in list.iter().enumerate() {
        let width = number(shape, "width").unwrap_or(1.5).clamp(0.0, 50.0) as f32;
        let fill = shape.get("fill").and_then(ink);
        let stroke = shape.get("stroke").and_then(ink);
        let colour = shape.get("color").or_else(|| shape.get("colour")).and_then(ink);
        let kind = text(shape, "shape").unwrap_or_default();
        let bad = |what: &str| format!("canvas `{canvas}`, shape {index} ({kind}): {what}");
        shapes.push(match kind.as_str() {
            "line" => Shape::Line {
                points: points(shape.get("points")),
                width,
                ink: colour.or(stroke).unwrap_or(Ink::Text),
                closed: shape.get("closed").and_then(Value::as_bool).unwrap_or(false),
            },
            "rect" => Shape::Rect {
                rect: four(shape.get("rect")).ok_or_else(|| bad("`rect` is [x0, y0, x1, y1]"))?,
                fill: fill.or(colour),
                stroke,
                width,
                radius: number(shape, "radius").unwrap_or(0.0).clamp(0.0, 1000.0) as f32,
            },
            "circle" => Shape::Circle {
                centre: shape.get("centre").or_else(|| shape.get("center")).and_then(point).ok_or_else(|| bad("`centre` is [x, y]"))?,
                radius: number(shape, "radius").ok_or_else(|| bad("it has no `radius`"))?.abs() as f32,
                fill: fill.or(colour),
                stroke,
                width,
            },
            "polygon" => Shape::Polygon { points: points(shape.get("points")), fill: fill.or(colour), stroke, width },
            "text" => Shape::Text {
                text: text(shape, "text").unwrap_or_default(),
                at: shape.get("at").and_then(point).ok_or_else(|| bad("`at` is [x, y]"))?,
                size: number(shape, "size").unwrap_or(12.0).clamp(4.0, 200.0) as f32,
                ink: colour.unwrap_or(Ink::Text),
                align: match text(shape, "align").as_deref() {
                    Some("left") | None => -1,
                    Some("center") | Some("centre") => 0,
                    Some("right") => 1,
                    Some(other) => return Err(bad(&format!("`align` is left, centre or right, not {other}"))),
                },
            },
            "image" => Shape::Image {
                path: picture_path(&text(shape, "path").ok_or_else(|| bad("it has no `path`"))?, from_code, &format!("canvas `{canvas}`"))?,
                rect: four(shape.get("rect")).ok_or_else(|| bad("`rect` is [x0, y0, x1, y1]"))?,
            },
            _ => return Err(bad("`shape` is line, rect, circle, polygon, text or image")),
        });
    }
    Ok(shapes)
}

static MADE_UP: AtomicU64 = AtomicU64::new(1);

struct Reader {
    from_code: bool,
    /// Elements read so far in this panel, against [`MAX_ELEMENTS`].
    count: usize,
}

impl Reader {
    fn children(&mut self, list: Option<&Value>, depth: usize, panel: &str) -> Result<Vec<Field>, String> {
        let mut out = Vec::new();
        for child in list.map(|v| v.as_array()).unwrap_or(&[]) {
            out.push(self.field(child, depth, panel)?);
        }
        Ok(out)
    }

    fn field(&mut self, field: &Value, depth: usize, panel: &str) -> Result<Field, String> {
        if depth > MAX_DEPTH {
            return Err(format!("panel `{panel}` nests deeper than {MAX_DEPTH} containers"));
        }
        self.count += 1;
        if self.count > MAX_ELEMENTS {
            return Err(format!("panel `{panel}` has more than {MAX_ELEMENTS} elements"));
        }
        let kind_name = text(field, "type");
        let given_id = text(field, "id");
        // Inputs, buttons and a few others are named by what they hold or
        // run; the rest may go without and are given a name of their own.
        let needs_id = matches!(kind_name.as_deref(), Some("number" | "slider" | "text" | "toggle" | "choice" | "colour" | "color" | "file" | "folder" | "table"));
        let fid = match given_id {
            Some(id) => id,
            None if needs_id => return Err(format!("a field of panel `{panel}` has no `id`")),
            None => format!("_{}", MADE_UP.fetch_add(1, Ordering::Relaxed)),
        };
        let label = text(field, "label").unwrap_or_else(|| if fid.starts_with('_') { String::new() } else { fid.clone() });
        let num = |key: &str, or: f64| number(field, key).unwrap_or(or);
        let children = |reader: &mut Reader| reader.children(field.get("children"), depth + 1, panel);
        let kind = match kind_name.as_deref() {
            Some(kind @ ("number" | "slider")) => {
                let (min, max) = (num("min", 0.0), num("max", 1.0));
                FieldKind::Number {
                    min,
                    max,
                    step: num("step", 0.0),
                    default: num("default", min).clamp(min.min(max), max.max(min)),
                    slider: kind == "slider" || text(field, "style").as_deref() == Some("slider"),
                    suffix: text(field, "suffix").or_else(|| text(field, "unit")).unwrap_or_default(),
                    decimals: number(field, "decimals").map(|d| d.clamp(0.0, 8.0) as usize),
                    logarithmic: field.get("logarithmic").and_then(Value::as_bool).unwrap_or(false),
                }
            }
            Some("text") => FieldKind::Text {
                default: text(field, "default").unwrap_or_default(),
                lines: field.get("lines").and_then(|v| v.as_f64()).map_or(1, |n| n.clamp(1.0, 20.0) as usize),
                hint: text(field, "hint").or_else(|| text(field, "placeholder")).unwrap_or_default(),
            },
            Some("toggle") => FieldKind::Toggle { default: field.get("default").and_then(|v| v.as_bool()).unwrap_or(false) },
            Some("choice") => {
                let options: Vec<String> = field.get("options").map(|v| v.as_array().iter().filter_map(|o| o.as_str().map(str::to_string)).collect()).unwrap_or_default();
                if options.is_empty() {
                    return Err(format!("choice `{fid}` has no options"));
                }
                if options.len() > MAX_OPTIONS {
                    return Err(format!("choice `{fid}` has more than {MAX_OPTIONS} options"));
                }
                let default = text(field, "default").filter(|d| options.contains(d)).unwrap_or_else(|| options[0].clone());
                let style = match text(field, "style").as_deref() {
                    None | Some("dropdown") => ChoiceStyle::Dropdown,
                    Some("radio") => ChoiceStyle::Radio,
                    Some("buttons") | Some("segmented") => ChoiceStyle::Buttons,
                    Some(other) => return Err(format!("choice `{fid}`: `style` is dropdown, radio or buttons, not {other}")),
                };
                FieldKind::Choice { options, default, style }
            }
            Some("colour") | Some("color") => {
                let rgb: Vec<f32> = field.get("default").map(|v| v.as_array().iter().filter_map(|c| c.as_f32()).collect()).unwrap_or_default();
                FieldKind::Colour { default: if rgb.len() == 3 { [rgb[0], rgb[1], rgb[2]] } else { [0.8, 0.8, 0.8] } }
            }
            Some("button") => FieldKind::Button {
                command: text(field, "command").ok_or_else(|| format!("button `{fid}` runs no `command`"))?,
                style: match text(field, "style").as_deref() {
                    None | Some("normal") => ButtonStyle::Normal,
                    Some("primary") => ButtonStyle::Primary,
                    Some("danger") => ButtonStyle::Danger,
                    Some("small") => ButtonStyle::Small,
                    Some("link") => ButtonStyle::Link,
                    Some(other) => return Err(format!("button `{fid}`: `style` is normal, primary, danger, small or link, not {other}")),
                },
                icon: text(field, "icon"),
            },
            Some(kind @ ("label" | "heading")) => FieldKind::Label {
                text: text(field, "text").unwrap_or_default(),
                style: match (kind, text(field, "style").as_deref()) {
                    ("heading", _) | (_, Some("heading")) => TextStyle::Heading,
                    (_, None) | (_, Some("hint")) => TextStyle::Hint,
                    (_, Some("body")) => TextStyle::Body,
                    (_, Some("strong")) => TextStyle::Strong,
                    (_, Some("mono")) | (_, Some("code")) => TextStyle::Mono,
                    (_, Some("success")) => TextStyle::Success,
                    (_, Some("warning")) => TextStyle::Warning,
                    (_, Some("error")) => TextStyle::Error,
                    (_, Some(other)) => return Err(format!("label `{fid}`: `style` is hint, body, strong, heading, mono, success, warning or error, not {other}")),
                },
                ink: field.get("color").or_else(|| field.get("colour")).and_then(ink),
                size: number(field, "size").map(|s| s.clamp(6.0, 64.0) as f32),
            },
            Some(kind @ ("file" | "folder")) => FieldKind::Path {
                folder: kind == "folder",
                save: field.get("save").and_then(|v| v.as_bool()).unwrap_or(false),
                extensions: field
                    .get("extensions")
                    .map(|v| v.as_array().iter().filter_map(|e| e.as_str().map(|e| e.trim_start_matches('.').to_string())).collect())
                    .unwrap_or_default(),
                default: text(field, "default").unwrap_or_default(),
            },
            Some("separator") => FieldKind::Separator,
            Some("space") => FieldKind::Space { size: num("size", 8.0).clamp(0.0, 200.0) as f32 },
            Some("progress") => FieldKind::Progress {
                value: number(field, "value").map(|v| v.clamp(0.0, 1.0)),
                text: text(field, "text").unwrap_or_default(),
            },
            Some("image") => FieldKind::Image {
                path: picture_path(&text(field, "path").unwrap_or_default(), self.from_code, &format!("image `{fid}`"))?,
                width: number(field, "width").map(|w| w.clamp(8.0, 2000.0) as f32),
                height: number(field, "height").map(|h| h.clamp(8.0, 2000.0) as f32),
                rounding: num("rounding", 6.0).clamp(0.0, 100.0) as f32,
            },
            Some("table") => {
                let columns: Vec<String> = field.get("columns").map(|v| v.as_array().iter().map(cell).collect()).unwrap_or_default();
                let rows: Vec<Vec<String>> = field.get("rows").map(|v| v.as_array().iter().map(|r| match r {
                    Value::Array(cells) => cells.iter().map(cell).collect(),
                    other => vec![cell(other)],
                }).collect()).unwrap_or_default();
                if rows.len() > MAX_ROWS {
                    return Err(format!("table `{fid}` has {} rows; the most is {MAX_ROWS}", rows.len()));
                }
                let select = match text(field, "select").as_deref() {
                    None | Some("none") => Select::None,
                    Some("single") | Some("one") => Select::Single,
                    Some("multi") | Some("many") => Select::Multi,
                    Some(other) => return Err(format!("table `{fid}`: `select` is none, single or multi, not {other}")),
                };
                let default = match (select, field.get("default")) {
                    (Select::Single, Some(Value::Number(n))) => Value::Number(*n),
                    (Select::Multi, Some(Value::Array(list))) => Value::Array(list.iter().filter(|v| v.as_f64().is_some()).cloned().collect()),
                    (Select::Multi, _) => Value::Array(Vec::new()),
                    _ => Value::Null,
                };
                FieldKind::Table { columns, rows, select, height: num("height", 180.0).clamp(40.0, 2000.0) as f32, default }
            }
            Some("canvas") => {
                let height = num("height", 200.0).clamp(16.0, 2000.0) as f32;
                let width = number(field, "width").unwrap_or(280.0) as f32;
                FieldKind::Canvas {
                    height,
                    view: four(field.get("view")).filter(|v| v[2] != v[0] && v[3] != v[1]).unwrap_or([0.0, 0.0, width, height]),
                    background: field.get("background").and_then(ink),
                    shapes: parse_shapes(field.get("shapes"), self.from_code, &fid)?,
                    on_drag: text(field, "on_drag"),
                }
            }
            Some("row") => FieldKind::Row { children: children(self)?, wrap: field.get("wrap").and_then(Value::as_bool).unwrap_or(false) },
            Some("column") => FieldKind::Column { children: children(self)? },
            Some("columns") => FieldKind::Columns { children: children(self)? },
            Some("group") => FieldKind::Group { title: text(field, "title").unwrap_or_default(), children: children(self)? },
            Some("section") => FieldKind::Section {
                title: text(field, "title").unwrap_or_else(|| label.clone()),
                open: field.get("open").and_then(Value::as_bool).unwrap_or(true),
                children: children(self)?,
            },
            Some("tabs") => {
                let mut tabs = Vec::new();
                for tab in field.get("tabs").map(|v| v.as_array()).unwrap_or(&[]) {
                    tabs.push(Tab { title: text(tab, "title").unwrap_or_default(), children: self.children(tab.get("children"), depth + 1, panel)? });
                }
                if tabs.is_empty() {
                    return Err(format!("tabs `{fid}` has no `tabs`"));
                }
                let default = number(field, "default").map_or(0, |d| (d.max(0.0) as usize).min(tabs.len() - 1));
                FieldKind::Tabs { tabs, default }
            }
            Some("grid") => FieldKind::Grid {
                columns: number(field, "columns").map_or(2, |c| c.clamp(1.0, 24.0) as usize),
                striped: field.get("striped").and_then(Value::as_bool).unwrap_or(false),
                children: children(self)?,
            },
            Some("scroll") => FieldKind::Scroll { height: num("height", 240.0).clamp(40.0, 4000.0) as f32, children: children(self)? },
            other => {
                return Err(format!("field `{fid}` has a type this does not know: {other:?}; the types are {}", TYPES.join(", ")));
            }
        };
        let on_change = text(field, "on_change").or_else(|| text(field, "on_click")).or_else(|| text(field, "on_select"));
        Ok(Field {
            id: fid,
            label,
            kind,
            tooltip: text(field, "tooltip").unwrap_or_default(),
            enabled: field.get("enabled").and_then(Value::as_bool).unwrap_or(true),
            visible: field.get("visible").and_then(Value::as_bool).unwrap_or(true),
            width: number(field, "width").filter(|_| !matches!(kind_name.as_deref(), Some("image" | "canvas"))).map(|w| w.clamp(20.0, 2000.0) as f32),
            on_change,
            live: field.get("live").and_then(Value::as_bool).unwrap_or(false),
            source: field.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tequila_format::json;

    fn panel(source: &str) -> Result<PanelSpec, String> {
        parse_panel(&json::parse(source.as_bytes()).unwrap(), false)
    }

    /// A tree of containers reads, every element is found by its id, and
    /// the values start where the elements say.
    #[test]
    fn a_tree_of_elements_reads() {
        let spec = panel(
            r#"{"id":"p","dock":"right","width":360,"fields":[
                {"type":"heading","text":"Shot board"},
                {"type":"tabs","id":"page","default":1,"tabs":[
                  {"title":"Parts","children":[{"type":"table","id":"parts","columns":["Name","Size"],"rows":[["Lid",12.5],["Base",3]],"select":"single","on_select":"pick"}]},
                  {"title":"Look","children":[
                    {"type":"columns","children":[
                      {"type":"column","children":[{"type":"slider","id":"size","min":0,"max":10,"default":4,"suffix":" mm","on_change":"resize","live":true}]},
                      {"type":"column","children":[{"type":"choice","id":"mood","options":["Calm","Loud"],"style":"buttons"}]}]},
                    {"type":"section","title":"More","open":false,"children":[{"type":"progress","id":"done","value":0.25}]},
                    {"type":"canvas","id":"dial","height":120,"on_click":"aim","shapes":[{"shape":"circle","centre":[60,60],"radius":40,"stroke":"accent"}]}]}]},
                {"type":"row","children":[{"type":"button","id":"go","label":"Go","command":"go","style":"primary","icon":"camera"}]}]}"#,
        )
        .expect("reads");
        assert_eq!(spec.dock, Dock::Right);
        assert!(spec.resizable);
        assert!(matches!(spec.find("size").unwrap().kind, FieldKind::Number { slider: true, ref suffix, .. } if suffix == " mm"));
        assert!(spec.find("size").unwrap().live);
        assert!(matches!(&spec.find("parts").unwrap().kind, FieldKind::Table { rows, .. } if rows[0] == vec!["Lid".to_string(), "12.5".to_string()] && rows[1][1] == "3"));
        let mut commands = spec.commands();
        commands.sort();
        assert_eq!(commands, ["aim", "go", "pick", "resize"]);
        let values = spec.default_values();
        assert_eq!(values.get("size"), Some(&Value::Number(4.0)));
        assert_eq!(values.get("page"), Some(&Value::Number(1.0)));
        assert_eq!(values.get("mood"), Some(&Value::String("Calm".into())));
        assert_eq!(values.get("parts"), Some(&Value::Null));
        assert!(!values.contains_key("go"));
    }

    /// An old flat panel reads as it always did: the same kinds, the same
    /// defaults, a floating window that sizes to what it holds.
    #[test]
    fn an_old_panel_reads_as_it_did() {
        let spec = panel(
            r#"{"id":"main","title":"Old","fields":[
                {"id":"n","type":"number","label":"Count","min":1,"max":10,"step":1,"default":3},
                {"id":"l","type":"label","text":"Hello"},
                {"id":"go","type":"button","label":"Go","command":"go"}]}"#,
        )
        .unwrap();
        assert_eq!(spec.dock, Dock::Float);
        assert!(!spec.resizable);
        assert!(matches!(spec.fields[0].kind, FieldKind::Number { slider: false, default, .. } if default == 3.0));
        assert!(matches!(spec.fields[1].kind, FieldKind::Label { style: TextStyle::Hint, .. }));
        assert_eq!(spec.default_values().len(), 2);
    }

    /// What would not draw, or would be too much to, is refused with the
    /// reason: a picture outside the plugin's folder from a manifest, too
    /// deep, too many rows, a shape that is not one, a style that is not.
    #[test]
    fn what_would_not_draw_says_why() {
        for (source, reason) in [
            (r#"{"id":"p","fields":[{"type":"image","path":"/etc/secret.png"}]}"#, "inside the plugin's folder"),
            (r#"{"id":"p","fields":[{"type":"image","path":"../other/x.png"}]}"#, "inside the plugin's folder"),
            (r#"{"id":"p","fields":[{"type":"canvas","shapes":[{"shape":"blob"}]}]}"#, "`shape` is line"),
            (r#"{"id":"p","fields":[{"type":"canvas","shapes":[{"shape":"rect","rect":[0,0,1]}]}]}"#, "`rect` is"),
            (r#"{"id":"p","fields":[{"type":"choice","id":"c","options":["a"],"style":"wheel"}]}"#, "dropdown, radio or buttons"),
            (r#"{"id":"p","fields":[{"type":"button","id":"b","command":"x","style":"huge"}]}"#, "primary"),
            (r#"{"id":"p","fields":[{"type":"tabs"}]}"#, "no `tabs`"),
            (r#"{"id":"p","dock":"top","fields":[]}"#, "float, left, right or bottom"),
            (r#"{"id":"p","fields":[{"type":"slider"}]}"#, "no `id`"),
        ] {
            let error = panel(source).expect_err(source);
            assert!(error.contains(reason), "{source}: {error}");
        }
        let mut deep = String::from(r#"{"type":"label","text":"x"}"#);
        for _ in 0..=MAX_DEPTH + 1 {
            deep = format!(r#"{{"type":"column","children":[{deep}]}}"#);
        }
        assert!(panel(&format!(r#"{{"id":"p","fields":[{deep}]}}"#)).unwrap_err().contains("nests deeper"));
        let rows = vec!["[1]"; MAX_ROWS + 1].join(",");
        assert!(panel(&format!(r#"{{"id":"p","fields":[{{"type":"table","id":"t","rows":[{rows}]}}]}}"#)).unwrap_err().contains("rows"));
        // A plugin's code may show a picture from anywhere: it can read
        // anywhere already.
        let shown = parse_panel(&json::parse(br#"{"id":"p","fields":[{"type":"image","path":"/tmp/render.png"}]}"#).unwrap(), true).unwrap();
        assert!(matches!(&shown.fields[0].kind, FieldKind::Image { path, .. } if path == "/tmp/render.png"));
    }

    /// An update lays new properties over an element and reads it again:
    /// new options, new rows, new children, greyed out - and one that does
    /// not read leaves the element as it was.
    #[test]
    fn an_update_changes_an_element_in_place() {
        let mut spec = panel(
            r#"{"id":"p","fields":[{"type":"choice","id":"c","label":"Kind","options":["a","b"]},
                {"type":"column","id":"list","children":[]},
                {"type":"button","id":"go","command":"go"}]}"#,
        )
        .unwrap();
        let props = |source: &str| -> BTreeMap<String, Value> {
            match json::parse(source.as_bytes()).unwrap() {
                Value::Object(map) => map,
                _ => unreachable!(),
            }
        };
        spec.update("c", &props(r#"{"options":["x","y","z"],"default":"z"}"#)).unwrap();
        assert!(matches!(&spec.find("c").unwrap().kind, FieldKind::Choice { options, default, .. } if options.len() == 3 && default == "z"));
        assert_eq!(spec.find("c").unwrap().label, "Kind", "the update lost what it did not change");
        spec.update("list", &props(r#"{"children":[{"type":"label","id":"one","text":"1"},{"type":"toggle","id":"two"}]}"#)).unwrap();
        assert!(spec.find("two").is_some());
        assert_eq!(spec.default_values().get("two"), Some(&Value::Bool(false)));
        spec.update("go", &props(r#"{"enabled":false}"#)).unwrap();
        assert!(!spec.find("go").unwrap().enabled);
        assert!(spec.update("c", &props(r#"{"options":[]}"#)).is_err());
        assert!(matches!(&spec.find("c").unwrap().kind, FieldKind::Choice { options, .. } if options.len() == 3), "a failed update changed it");
        assert!(spec.update("nothing", &props("{}")).unwrap_err().contains("no element"));
    }

    /// Colours read as lists, hex or the interface's own names.
    #[test]
    fn colours_read_every_way() {
        assert_eq!(ink(&json::parse(b"[1, 0.5, 0]").unwrap()), Some(Ink::Rgba([1.0, 0.5, 0.0, 1.0])));
        assert_eq!(ink(&Value::String("#ff000080".into())), Some(Ink::Rgba([1.0, 0.0, 0.0, 128.0 / 255.0])));
        assert_eq!(ink(&Value::String("accent".into())), Some(Ink::Accent));
        assert_eq!(ink(&Value::String("#12".into())), None);
        assert_eq!(ink(&Value::String("chartreuse".into())), None);
    }
}
