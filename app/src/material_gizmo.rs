//! Placing a whole material on a part in the viewport: every pattern and
//! projected picture in it moved, sized and turned together, as one
//! (`docs/04` §3.3, `tequila_materials::placement`).
//!
//! Armed from a part's right-click menu (Move material), the tool strip's
//! button or its key, or the Material tab's Placement section. While armed
//! the primary button is the material's: a drag on the part slides it under
//! the cursor, the square sizes it about the anchor, the circle turns it
//! about the line from the anchor to the eye - so it turns on screen the way
//! the cursor goes round - and Ctrl and Shift with the wheel size and turn
//! it too. A click on another part moves the tool to that part's material.
//! Escape, or the button again, ends it. The other buttons still look
//! around. Every change is `material.set_placement`, and a drag is one step
//! to undo.
//!
//! **The anchor** is the middle of the part as the material sat there
//! before it was placed, carried with the material wherever it is placed
//! since: sizing and turning keep it where it is, so the handles stay with
//! the part, and moving the material moves them with it.
//!
//! A material is shared by every part that wears it, and its placement is
//! read in each part's own space, so moving it on one moves it on all of
//! them, each along its own axes. The banner says so, with how many.

use crate::gizmo_ui;
use crate::orchestrator::Orchestrator;
use crate::project::Project;
use eframe::egui;
use tequila_core::math::{Aabb, Transform, Vec3};
use tequila_materials::placement::Placement;
use tequila_render_core::camera::Camera;
use tequila_scene::tree::{MaterialKey, NodeId};
use tequila_scene::{Command, SceneDocument};

#[derive(Default)]
pub struct MaterialGizmo {
    /// The part it is placing on. Its material is read again each frame,
    /// so unlinking the part while the tool is armed carries on with the
    /// part's own copy.
    node: Option<NodeId>,
    drag: Option<Drag>,
}

#[derive(Clone, Copy, Debug)]
enum Grab {
    /// The point of the part under the cursor when the drag began, in the
    /// part's own space and scene units, and the world point and facing of
    /// the surface there, for when the cursor leaves the part.
    Move { at: Vec3, world: Vec3, facing: Vec3 },
    /// The cursor's distance from the anchor when it began.
    Size { from: f32 },
    /// Its angle about the anchor when it began, and the line it turns
    /// about.
    Turn { from: f32, axis: Vec3 },
}

#[derive(Clone, Copy, Debug)]
struct Drag {
    grab: Grab,
    start: Placement,
    /// The anchor on screen and in the part when the drag began: what a
    /// size and a turn are measured about.
    centre: egui::Pos2,
    anchor: Vec3,
}

/// How near a handle, in points, a press takes it.
const REACH: f32 = 10.0;
/// The size square and the turning circle, from the anchor.
const SQUARE: egui::Vec2 = egui::vec2(62.0, 62.0);
const CIRCLE: egui::Vec2 = egui::vec2(0.0, -96.0);

/// The part, its material, and where the camera is in its space.
struct Placed {
    material: MaterialKey,
    name: String,
    /// How many parts wear it.
    users: usize,
    placement: Placement,
    bounds: Aabb,
    world: Transform,
    /// Scene units to one of the part's own: what a placement is measured
    /// in, as the renderers measure it (`Transform::inv_length_scale`).
    units: f32,
    /// The eye in the part's own space, in scene units.
    viewer: Vec3,
    /// Whether the part is mirrored, which turns its sense of a turn round.
    mirrored: bool,
}

impl Placed {
    fn of(document: &SceneDocument, node: NodeId, camera: &Camera) -> Option<Placed> {
        let part = document.tree.get(node)?;
        let material = part.material?;
        let definition = document.materials.get(material)?;
        let bounds = document.geometry.get(part.mesh()?)?.bounds();
        let world = document.tree.world_transform(node);
        let units = 1.0 / world.inv_length_scale();
        let (x, y, z) = (world.vector(Vec3::X), world.vector(Vec3::Y), world.vector(Vec3::Z));
        Some(Placed {
            material,
            name: definition.name.clone(),
            users: document.tree.users_of_material(material).len(),
            placement: definition.graph.placement,
            bounds,
            world,
            units,
            viewer: world.inv_point(camera.position()) * units,
            mirrored: x.cross(y).dot(z) < 0.0,
        })
    }

    /// The part's middle, in its own space and scene units.
    fn middle(&self) -> Vec3 {
        (self.bounds.min + self.bounds.max) * 0.5 * self.units
    }

    /// A point of the part's own space, in scene units, in the world.
    fn world_point(&self, q: Vec3) -> Vec3 {
        self.world.point(q / self.units)
    }

    /// A world point in the part's own space, in scene units.
    fn part_point(&self, world: Vec3) -> Vec3 {
        self.world.inv_point(world) * self.units
    }
}

/// The anchor: the part's middle as the material sat before `placement`
/// placed it, where `placement` puts it now.
fn anchor(placement: &Placement, middle: Vec3) -> Vec3 {
    placement.to_part(middle)
}

/// `next` - `start` with its turn or size typed in - moved so the anchor
/// stays where `start` had it: a turn or a size typed into the Material
/// tab's fields goes about the part's middle, as the handles do, rather
/// than about the part's origin, which may be far off the part.
pub fn kept_in_place(start: &Placement, next: Placement, middle: Vec3) -> Placement {
    let held = anchor(start, middle);
    Placement { offset: next.offset + held - anchor(&next, middle), ..next }
}

/// `node`'s middle, in its own space and scene units, for
/// [`kept_in_place`].
pub fn middle_of(document: &SceneDocument, node: NodeId) -> Option<Vec3> {
    let part = document.tree.get(node)?;
    let bounds = document.geometry.get(part.mesh()?)?.bounds();
    let units = 1.0 / document.tree.world_transform(node).inv_length_scale();
    Some((bounds.min + bounds.max) * 0.5 * units)
}

impl MaterialGizmo {
    /// The part being placed on, when armed.
    pub fn armed(&self) -> Option<NodeId> {
        self.node
    }

    pub fn disarm(&mut self) {
        self.node = None;
        self.drag = None;
    }

    /// Arm for `node`'s material - a group's first part that wears one - or
    /// disarm if it was armed for it already. Answers what it did, for the
    /// status line, or why it could not.
    pub fn toggle(&mut self, document: &SceneDocument, node: NodeId) -> Result<bool, String> {
        let part = part_for(document, node).ok_or("This part has no material to move. Put one on it first.")?;
        if self.node == Some(part) {
            self.disarm();
            return Ok(false);
        }
        self.node = Some(part);
        self.drag = None;
        Ok(true)
    }

    /// Whether a scroll with these modifiers is the material's rather than
    /// the camera's.
    pub fn takes_scroll(&self, modifiers: egui::Modifiers) -> bool {
        self.node.is_some() && (modifiers.command || modifiers.shift)
    }

    /// The anchor on screen.
    fn centre(placed: &Placed, placement: &Placement, camera: &Camera, rect: egui::Rect) -> Option<egui::Pos2> {
        gizmo_ui::project_point(camera, rect, placed.world_point(anchor(placement, placed.middle())))
    }

    /// Where the cursor is on the part, or failing that on the plane facing
    /// the eye through the point the drag began on, in the world.
    fn under(&self, node: NodeId, project: &Project, orchestrator: &Orchestrator, camera: &Camera, rect: egui::Rect, at: egui::Pos2, plane: Option<(Vec3, Vec3)>) -> Option<(Vec3, Vec3)> {
        let ray = gizmo_ui::ray_through(camera, rect, at)?;
        if let Some(hit) = orchestrator.pick(&ray) {
            if project.mapping().node_of(hit.instance) == Some(node) {
                return Some((hit.position, hit.shading_normal));
            }
        }
        let (point, facing) = plane?;
        let direction = ray.direction.normalize();
        let along = direction.dot(facing);
        if along.abs() < 1e-4 {
            return None;
        }
        let t = (point - ray.origin).dot(facing) / along;
        (t > 0.0).then(|| (ray.origin + direction * t, facing))
    }

    /// Take the primary button while armed. Returns whether it did, so the
    /// viewport neither selects nor orbits with it.
    pub fn interact(&mut self, ui: &egui::Ui, rect: egui::Rect, camera: &Camera, project: &mut Project, orchestrator: &Orchestrator, response: &egui::Response) -> bool {
        let Some(node) = self.node else { return false };
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.disarm();
            project.status = "Material placement finished".into();
            return true;
        }
        // The part may have been deleted, or its material taken off, while
        // the tool was armed.
        let Some(placed) = Placed::of(project.document(), node, camera) else {
            self.disarm();
            return false;
        };
        if response.drag_stopped() {
            self.drag = None;
            project.end_interaction();
        }
        let middle = placed.middle();
        let here = anchor(&placed.placement, middle);
        if response.hovered() {
            let (scroll, modifiers) = ui.input(|i| (i.raw_scroll_delta.y, i.modifiers));
            if scroll != 0.0 && (modifiers.command || modifiers.shift) {
                let steps = scroll / 120.0;
                let next = if modifiers.shift {
                    let axis = toward_eye(&placed, here);
                    placed.placement.turned(axis, turn_sense(&placed) * -steps * 5.0f32.to_radians(), here)
                } else {
                    placed.placement.sized((steps * 0.08).exp(), here)
                };
                apply(project, placed.material, next);
                return true;
            }
        }
        // A click on another part moves the tool to its material.
        if response.clicked_by(egui::PointerButton::Primary) {
            if let Some(at) = response.interact_pointer_pos() {
                let other = gizmo_ui::ray_through(camera, rect, at)
                    .and_then(|ray| orchestrator.pick(&ray))
                    .and_then(|hit| project.mapping().node_of(hit.instance))
                    .filter(|&other| other != node);
                if let Some(other) = other.and_then(|other| part_for(project.document(), other)) {
                    self.node = Some(other);
                    project.selection.select_many([other], tequila_scene::selection::SelectionMode::Replace);
                }
            }
        }
        if response.drag_started_by(egui::PointerButton::Primary) {
            let press = ui.input(|i| i.pointer.press_origin());
            self.drag = press.and_then(|press| {
                let centre = Self::centre(&placed, &placed.placement, camera, rect)?;
                let grab = if press.distance(centre + SQUARE) <= REACH {
                    Grab::Size { from: press.distance(centre).max(1.0) }
                } else if press.distance(centre + CIRCLE) <= REACH {
                    Grab::Turn { from: (press - centre).angle(), axis: toward_eye(&placed, here) }
                } else {
                    let (world, normal) = self.under(node, project, orchestrator, camera, rect, press, None)?;
                    let facing = (camera.position() - world).try_normalize().unwrap_or(normal);
                    Grab::Move { at: placed.part_point(world), world, facing }
                };
                Some(Drag { grab, start: placed.placement, centre, anchor: here })
            });
        }
        if let (Some(drag), true) = (self.drag, response.dragged_by(egui::PointerButton::Primary)) {
            if let Some(at) = response.interact_pointer_pos() {
                let next = match drag.grab {
                    Grab::Move { at: grabbed, world, facing } => self
                        .under(node, project, orchestrator, camera, rect, at, Some((world, facing)))
                        .map(|(now, _)| drag.start.moved(placed.part_point(now) - grabbed)),
                    Grab::Size { from } => Some(drag.start.sized(at.distance(drag.centre).max(1.0) / from, drag.anchor)),
                    Grab::Turn { from, axis } => {
                        let swept = (at - drag.centre).angle() - from;
                        Some(drag.start.turned(axis, turn_sense(&placed) * -swept, drag.anchor))
                    }
                };
                if let Some(next) = next.filter(|n| *n != placed.placement) {
                    apply(project, placed.material, next);
                }
            }
        }
        true
    }

    /// The material's own axes at the anchor, the handles, what the
    /// placement is while it is dragged, and a line of instruction. Painted
    /// after the viewport's image.
    pub fn draw(&self, ui: &egui::Ui, rect: egui::Rect, camera: &Camera, project: &Project) {
        let Some(node) = self.node else { return };
        let Some(placed) = Placed::of(project.document(), node, camera) else { return };
        let painter = ui.painter_at(rect);
        let amber = egui::Color32::from_rgb(255, 196, 88);
        let dark = egui::Stroke::new(1.0_f32, egui::Color32::from_black_alpha(140));
        let placement = placed.placement;
        let here = anchor(&placement, placed.middle());
        let Some(centre) = gizmo_ui::project_point(camera, rect, placed.world_point(here)) else { return };

        // The material's axes, as long as a fifth of the part times the
        // material's size: they turn as it turns and grow as it grows.
        let reach = (placed.bounds.max - placed.bounds.min).length() * placed.units * 0.2;
        let columns = [Vec3::X, Vec3::Y, Vec3::Z].map(|axis| placement.direction_to_part(axis));
        let colours = [egui::Color32::from_rgb(230, 80, 80), egui::Color32::from_rgb(110, 210, 110), egui::Color32::from_rgb(90, 150, 250)];
        for (axis, colour) in columns.iter().zip(colours) {
            let end = placed.world_point(here + *axis * reach * placement.scale);
            if let Some(end) = gizmo_ui::project_point(camera, rect, end) {
                // Never far past the turning circle, however big the
                // material is made.
                let out = end - centre;
                let end = centre + out * (out.length().min(CIRCLE.length() * 1.6) / out.length().max(1e-3));
                painter.line_segment([centre, end], egui::Stroke::new(2.0_f32, colour));
                painter.circle_filled(end, 2.5, colour);
            }
        }

        // The handles: where they are, or under the cursor while one is
        // dragged.
        let pointer = ui.input(|i| i.pointer.interact_pos());
        let (mut square, mut circle) = (centre + SQUARE, centre + CIRCLE);
        if let (Some(drag), Some(at)) = (self.drag, pointer) {
            match drag.grab {
                Grab::Size { .. } => square = centre + SQUARE.normalized() * at.distance(drag.centre),
                Grab::Turn { .. } => circle = centre + (at - drag.centre).normalized() * CIRCLE.length(),
                Grab::Move { .. } => {}
            }
        }
        painter.circle_stroke(centre, CIRCLE.length(), egui::Stroke::new(1.0_f32, egui::Color32::from_rgba_unmultiplied(255, 196, 88, 90)));
        painter.line_segment([centre - egui::vec2(7.0, 0.0), centre + egui::vec2(7.0, 0.0)], egui::Stroke::new(2.0_f32, amber));
        painter.line_segment([centre - egui::vec2(0.0, 7.0), centre + egui::vec2(0.0, 7.0)], egui::Stroke::new(2.0_f32, amber));
        painter.line_segment([centre, square], egui::Stroke::new(1.0_f32, amber));
        painter.rect(egui::Rect::from_center_size(square, egui::vec2(11.0, 11.0)), 2.0, amber, dark);
        painter.circle(circle, 6.5, amber, dark);

        if self.drag.is_some() {
            let text = readout(&placement);
            let galley = painter.layout_no_wrap(text, egui::FontId::monospace(12.0), egui::Color32::WHITE);
            let at = egui::pos2(centre.x - galley.size().x * 0.5, centre.y + 22.0);
            painter.rect_filled(egui::Rect::from_min_size(at - egui::vec2(8.0, 4.0), galley.size() + egui::vec2(16.0, 8.0)), 5.0, egui::Color32::from_black_alpha(190));
            painter.galley(at, galley, egui::Color32::PLACEHOLDER);
        }
        let on = match placed.users {
            0 | 1 => format!("`{}`", placed.name),
            2 => format!("`{}`, on both parts that share it", placed.name),
            n => format!("`{}`, on all {n} parts that share it", placed.name),
        };
        crate::label_gizmo::banner(&painter, rect, &format!("Moving {on} · drag to move · square sizes · circle turns · Esc to finish"));
    }
}

/// The part to place on for `node`: itself when it wears a material and
/// has a shape, else the first part under it that does.
fn part_for(document: &SceneDocument, node: NodeId) -> Option<NodeId> {
    let fits = |id: NodeId| document.tree.get(id).is_some_and(|n| n.material.is_some() && n.mesh().is_some());
    if fits(node) {
        return Some(node);
    }
    tequila_scene::apply::parts_of(document, [node]).into_iter().find(|&part| fits(part))
}

/// The line from `point` to the eye, in the part's own space: what a turn
/// on screen turns about.
fn toward_eye(placed: &Placed, point: Vec3) -> Vec3 {
    (placed.viewer - point).try_normalize().unwrap_or(Vec3::Z)
}

/// A turn about the line to the eye goes anticlockwise on screen, and
/// screen angles go clockwise (y is down): so a turn is the angle swept
/// taken the other way, unless the part is mirrored.
fn turn_sense(placed: &Placed) -> f32 {
    if placed.mirrored {
        -1.0
    } else {
        1.0
    }
}

/// What the placement is, in a line: centimetres, a factor and degrees.
pub fn readout(placement: &Placement) -> String {
    let o = placement.offset * 100.0;
    let t = placement.turn;
    // No minus sign on a zero.
    let n = |v: f32, decimals: usize| {
        let text = format!("{v:.decimals$}");
        if text.trim_start_matches('-').chars().all(|c| c == '0' || c == '.') {
            text.trim_start_matches('-').to_string()
        } else {
            text
        }
    };
    format!(
        "Offset {}, {}, {} cm   Size {}×   Turn {}°, {}°, {}°",
        n(o.x, 1),
        n(o.y, 1),
        n(o.z, 1),
        n(placement.scale, 2),
        n(t.x, 0),
        n(t.y, 0),
        n(t.z, 0)
    )
}

fn apply(project: &mut Project, material: MaterialKey, placement: Placement) {
    if let Err(error) = project.apply(Command::SetMaterialPlacement { material, placement }) {
        project.status = error.to_string();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tequila_core::math::vec3;

    /// The anchor stays where it is through a size and a turn about it, and
    /// moves with the material.
    #[test]
    fn the_anchor_goes_with_the_material() {
        let middle = vec3(0.02, 0.05, -0.01);
        let start = Placement { offset: vec3(0.01, 0.0, 0.0), turn: vec3(0.0, 20.0, 0.0), scale: 1.3 };
        let a = anchor(&start, middle);
        for next in [start.sized(2.0, a), start.turned(vec3(0.3, 0.2, 1.0), 0.7, a)] {
            assert!((anchor(&next, middle) - a).length() < 1e-5, "the anchor moved: {:?} vs {a:?}", anchor(&next, middle));
        }
        let by = vec3(0.0, 0.01, 0.02);
        assert!((anchor(&start.moved(by), middle) - (a + by)).length() < 1e-6);
        assert_eq!(anchor(&Placement::IDENTITY, middle), middle, "unplaced, the anchor is the part's middle");
    }

    /// A drag round the circle turns the material the way the cursor went:
    /// its axes, seen from the eye, sweep the same angle the same way.
    #[test]
    fn a_turn_goes_round_with_the_cursor() {
        let document = tequila_scene::demo::demo_document(tequila_scene::demo::DemoMaterial::Plastic, 0.25);
        let part = document.tree.iter().find(|n| n.mesh().is_some() && n.material.is_some()).unwrap().id;
        let world = document.tree.world_transform(part);
        let bounds = document.geometry.get(document.tree.get(part).unwrap().mesh().unwrap()).unwrap().bounds();
        let centre = world.point((bounds.min + bounds.max) * 0.5);
        let size = (world.point(bounds.max) - world.point(bounds.min)).length();
        let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1200.0, 700.0));
        for from in [vec3(0.0, 0.3, 1.0), vec3(1.0, 0.8, -0.4), vec3(-0.6, -0.5, 0.3)] {
            let camera = Camera::look_at(centre + from.normalize() * size * 1.6, centre, Vec3::Y);
            let placed = Placed::of(&document, part, &camera).unwrap();
            let start = Placement { turn: vec3(10.0, 0.0, 0.0), ..placed.placement };
            let here = anchor(&start, placed.middle());
            let screen = |q: Vec3| gizmo_ui::project_point(&camera, rect, placed.world_point(q)).unwrap();
            let c = screen(here);
            // The swept angle on screen, clockwise as egui measures it.
            let swept = 0.4f32;
            let next = start.turned(toward_eye(&placed, here), turn_sense(&placed) * -swept, here);
            // A direction of the material across the line of sight, before
            // and after: it turns on screen by what was swept.
            let across = (placed.viewer - here).normalize().cross(Vec3::Y).try_normalize().unwrap_or(Vec3::X) * 0.01;
            let m = start.to_material(here + across);
            let (before, after) = (screen(start.to_part(m)) - c, screen(next.to_part(m)) - c);
            let turned = (after.angle() - before.angle() + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
            assert!((turned - swept).abs() < 0.05, "from {from:?}: the material turned {turned} on screen for {swept} swept");
        }
    }

    /// A turn or a size typed in keeps the anchor where it was.
    #[test]
    fn a_typed_turn_or_size_goes_about_the_middle() {
        let middle = vec3(-0.07, 0.05, 0.0);
        let start = Placement { offset: vec3(0.01, 0.0, 0.0), turn: vec3(0.0, 20.0, 0.0), scale: 1.3 };
        for next in [Placement { turn: vec3(45.0, 20.0, 0.0), ..start }, Placement { scale: 3.0, ..start }] {
            let kept = kept_in_place(&start, next, middle);
            assert!((anchor(&kept, middle) - anchor(&start, middle)).length() < 1e-6);
            assert_eq!((kept.turn, kept.scale), (next.turn, next.scale));
        }
    }

    /// The readout says what the placement is, in the units of the fields.
    #[test]
    fn the_readout_reads_in_centimetres_and_degrees() {
        let placement = Placement { offset: vec3(0.012, -0.0001, 0.0), turn: vec3(0.0, 0.0, 30.0), scale: 1.5 };
        assert_eq!(readout(&placement), "Offset 1.2, 0.0, 0.0 cm   Size 1.50×   Turn 0°, 0°, 30°");
    }
}
