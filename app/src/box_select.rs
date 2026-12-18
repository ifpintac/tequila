//! Box selection in the viewport (`docs/04` §4.1), as CAD programs have it.
//!
//! Shift and a left drag draws a box, and what it covers joins the
//! selection, as a Shift-click adds; with Ctrl (Cmd on a Mac) held as well
//! it is taken away, as a Ctrl+Shift-click takes away. Those are
//! KeyShot's keys for its marquee too. A plain left drag turns the view,
//! so the box needs a key, and Shift is the one that already means
//! "selection, more of it" everywhere a click selects.
//!
//! Which way it is drawn says what it takes:
//! - left to right, a **window**: only the parts wholly inside it;
//! - right to left, a **crossing**: every part it touches or crosses.
//!
//! The box is a pyramid out of the camera (a slab, for a parallel
//! camera): four planes through its edges and one just in front of the
//! lens. A part is inside when its points are on the inner side of all
//! five, and touched when some of it is. Each part is first judged by the
//! eight corners of its box, which settles most of a large assembly at
//! once - wholly in, or wholly beyond one edge - and only the parts that
//! straddle an edge have their own points and triangles looked at, on
//! every core. Hidden from the camera or not, behind another part or not:
//! the box takes what lies within it, as a CAD program's does.

use eframe::egui;
use rayon::prelude::*;
use tequila_core::math::{vec3, Aabb, Mat4, Vec3};
use tequila_render_core::camera::{Camera, Projection};

/// What a box takes, by the way it was drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Drawn left to right: what is wholly inside.
    Window,
    /// Drawn right to left: whatever it touches.
    Crossing,
}

impl Kind {
    /// From where the drag began to where it is now. A box not yet wider
    /// than a point is a window, as a drag straight down is.
    pub fn of(from: egui::Pos2, to: egui::Pos2) -> Kind {
        if to.x < from.x {
            Kind::Crossing
        } else {
            Kind::Window
        }
    }
}

/// A box being drawn: where it began and where the pointer is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Drawing {
    pub from: egui::Pos2,
    pub to: egui::Pos2,
}

impl Drawing {
    pub fn kind(&self) -> Kind {
        Kind::of(self.from, self.to)
    }

    pub fn rect(&self) -> egui::Rect {
        egui::Rect::from_two_pos(self.from, self.to)
    }

    /// Drawn over the view: a window's outline solid and blue, a
    /// crossing's dashed and green - the colours and lines CAD programs
    /// have taught - each over a faint tint of its colour, and under
    /// the pointer what it will do in a few words.
    pub fn draw(&self, painter: &egui::Painter, remove: bool, groups: bool) {
        let rect = self.rect();
        let kind = self.kind();
        let colour = match kind {
            Kind::Window => egui::Color32::from_rgb(76, 157, 255),
            Kind::Crossing => egui::Color32::from_rgb(76, 195, 111),
        };
        painter.rect_filled(rect, 0.0, colour.gamma_multiply(0.14));
        let stroke = egui::Stroke::new(1.5_f32, colour);
        match kind {
            Kind::Window => {
                painter.rect_stroke(rect, 0.0, stroke);
            }
            Kind::Crossing => {
                let corners = [rect.left_top(), rect.right_top(), rect.right_bottom(), rect.left_bottom(), rect.left_top()];
                painter.extend(egui::Shape::dashed_line(&corners, stroke, 6.0, 4.0));
            }
        }
        let what = if groups { "Groups" } else { "Parts" };
        let caption = match (kind, remove) {
            (Kind::Window, false) => format!("{what} wholly inside"),
            (Kind::Crossing, false) => format!("{what} it touches"),
            (Kind::Window, true) => format!("Take away: {} wholly inside", what.to_lowercase()),
            (Kind::Crossing, true) => format!("Take away: {} it touches", what.to_lowercase()),
        };
        let font = egui::FontId::proportional(12.0);
        let at = self.to + egui::vec2(14.0, 18.0);
        // On a dark chip, so it reads over a white product and a black one.
        let galley = painter.layout_no_wrap(caption, font, egui::Color32::WHITE);
        let chip = egui::Rect::from_min_size(at, galley.size()).expand2(egui::vec2(6.0, 3.0));
        painter.rect_filled(chip, 4.0, egui::Color32::from_black_alpha(170));
        painter.galley(at, galley, egui::Color32::WHITE);
    }
}

/// A plane, `a x + b y + c z + d`: a point is on its inner side when that
/// is not below nought.
type Plane = [f32; 4];

fn side(plane: &Plane, p: Vec3) -> f32 {
    plane[0] * p.x + plane[1] * p.y + plane[2] * p.z + plane[3]
}

/// The box as five planes in the camera's own space (`-Z` ahead, `+Y`
/// up): what is on the inner side of all five is inside it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reach {
    /// The world into the camera's space.
    world_to_camera: Mat4,
    planes: [Plane; 5],
}

/// How far ahead of the lens a point must be to be seen, in the scene's
/// units: a part reaching behind the camera is cut there, as the picture
/// cuts it.
const NEAR: f32 = 1e-6;

impl Reach {
    /// The box `on_screen`, over the picture `rect` a camera fills. `None`
    /// for a 360° camera, whose picture has no edges to draw a box
    /// between, and for a camera that cannot be undone into its space.
    pub fn new(camera: &Camera, rect: egui::Rect, on_screen: egui::Rect) -> Option<Reach> {
        let world_to_camera = camera.camera_to_world.inverse()?;
        let width = rect.width().max(1.0);
        let height = rect.height().max(1.0);
        let aspect = width / height;
        // The film's own coordinates: 0 to 1 across and down the picture.
        let left = (on_screen.left() - rect.left()) / width;
        let right = (on_screen.right() - rect.left()) / width;
        let top = (on_screen.top() - rect.top()) / height;
        let bottom = (on_screen.bottom() - rect.top()) / height;
        // And on into the camera's: across and up, as `Camera::project`
        // and the rays a click sends have them.
        let across = |film: f32| 2.0 * film - 1.0;
        let up = |film: f32| 1.0 - 2.0 * film;
        let planes = match camera.projection {
            Projection::Perspective { .. } | Projection::Shift { .. } => {
                let (shift_x, shift_y) = match camera.projection {
                    Projection::Shift { shift_x, shift_y, .. } => (shift_x, shift_y),
                    _ => (0.0, 0.0),
                };
                let half_height = (camera.vertical_fov(aspect) * 0.5).tan();
                let half_width = half_height * aspect;
                // Slopes: a point is at `x / -z` across and `y / -z` up.
                let u0 = (across(left) + 2.0 * shift_x) * half_width;
                let u1 = (across(right) + 2.0 * shift_x) * half_width;
                let v0 = (up(bottom) + 2.0 * shift_y) * half_height;
                let v1 = (up(top) + 2.0 * shift_y) * half_height;
                // x / -z >= u0, with z below nought, is x + u0 z >= 0.
                [[1.0, 0.0, u0, 0.0], [-1.0, 0.0, -u1, 0.0], [0.0, 1.0, v0, 0.0], [0.0, -1.0, -v1, 0.0], [0.0, 0.0, -1.0, -NEAR]]
            }
            Projection::Orthographic { scale } => {
                let half_height = scale * 0.5;
                let half_width = half_height * aspect;
                let u0 = across(left) * half_width;
                let u1 = across(right) * half_width;
                let v0 = up(bottom) * half_height;
                let v1 = up(top) * half_height;
                [[1.0, 0.0, 0.0, -u0], [-1.0, 0.0, 0.0, u1], [0.0, 1.0, 0.0, -v0], [0.0, -1.0, 0.0, v1], [0.0, 0.0, -1.0, 0.0]]
            }
            Projection::Equirectangular => return None,
        };
        Some(Reach { world_to_camera, planes })
    }

    /// The five planes in a part's own space, so its points are judged as
    /// they are stored, without moving each into the world first.
    fn in_part(&self, part_to_world: &Mat4) -> [Plane; 5] {
        let m = (self.world_to_camera * *part_to_world).m;
        self.planes.map(|p| {
            let mut out = [0.0; 4];
            for (j, o) in out.iter_mut().enumerate() {
                *o = p[0] * m[0][j] + p[1] * m[1][j] + p[2] * m[2][j] + p[3] * m[3][j];
            }
            out
        })
    }

    /// Whether the box takes a part: its points and triangles in its own
    /// space, its bounds there, and where it stands.
    pub fn takes(&self, kind: Kind, part: Part<'_>) -> bool {
        takes(kind, &self.in_part(part.to_world), part)
    }

    /// Which of `parts` the box takes, judged on every core: a big
    /// assembly's thousands, or a few parts of millions of triangles.
    pub fn taken(&self, kind: Kind, parts: &[Part<'_>]) -> Vec<bool> {
        parts.par_iter().map(|part| self.takes(kind, *part)).collect()
    }
}

/// A part as the box sees it.
#[derive(Clone, Copy, Debug)]
pub struct Part<'a> {
    pub positions: &'a [Vec3],
    /// Three a triangle.
    pub indices: &'a [u32],
    /// Its bounds in its own space.
    pub bounds: Aabb,
    pub to_world: &'a Mat4,
}

/// How a part's bounds lie against the box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lies {
    Inside,
    Outside,
    Across,
}

fn corners(bounds: &Aabb) -> [Vec3; 8] {
    let (a, b) = (bounds.min, bounds.max);
    [
        vec3(a.x, a.y, a.z),
        vec3(b.x, a.y, a.z),
        vec3(a.x, b.y, a.z),
        vec3(b.x, b.y, a.z),
        vec3(a.x, a.y, b.z),
        vec3(b.x, a.y, b.z),
        vec3(a.x, b.y, b.z),
        vec3(b.x, b.y, b.z),
    ]
}

/// The cheap look: wholly inside when every corner is, wholly outside
/// when every corner is beyond the same one plane, and otherwise it
/// straddles an edge and has to be looked at closely.
fn lies(planes: &[Plane; 5], bounds: &Aabb) -> Lies {
    let corners = corners(bounds);
    let mut inside = true;
    for plane in planes {
        let within = corners.iter().filter(|c| side(plane, **c) >= 0.0).count();
        if within == 0 {
            return Lies::Outside;
        }
        inside &= within == corners.len();
    }
    if inside {
        Lies::Inside
    } else {
        Lies::Across
    }
}

fn within(planes: &[Plane; 5], p: Vec3) -> bool {
    planes.iter().all(|plane| side(plane, p) >= 0.0)
}

fn takes(kind: Kind, planes: &[Plane; 5], part: Part<'_>) -> bool {
    if part.positions.is_empty() || part.bounds.min.x > part.bounds.max.x {
        return false;
    }
    match lies(planes, &part.bounds) {
        Lies::Inside => return true,
        Lies::Outside => return false,
        Lies::Across => {}
    }
    match kind {
        // A triangle lies within the hull of its corners, and the box is
        // convex, so a part is wholly inside when every point of it is.
        Kind::Window => part.positions.iter().all(|p| within(planes, *p)),
        Kind::Crossing => {
            part.positions.iter().any(|p| within(planes, *p))
                || part.indices.chunks_exact(3).any(|t| {
                    let (Some(a), Some(b), Some(c)) =
                        (part.positions.get(t[0] as usize), part.positions.get(t[1] as usize), part.positions.get(t[2] as usize))
                    else {
                        return false;
                    };
                    meets(planes, [*a, *b, *c])
                })
        }
    }
}

/// Whether a triangle reaches into the box. Beyond one plane with all
/// three corners it cannot; otherwise it is cut down by each plane in
/// turn, and whatever is left of it is inside.
fn meets(planes: &[Plane; 5], triangle: [Vec3; 3]) -> bool {
    if planes.iter().any(|plane| triangle.iter().all(|p| side(plane, *p) < 0.0)) {
        return false;
    }
    // A triangle cut by five planes has at most eight corners.
    let mut polygon: Vec<Vec3> = triangle.to_vec();
    let mut next: Vec<Vec3> = Vec::with_capacity(8);
    for plane in planes {
        next.clear();
        for (i, &p) in polygon.iter().enumerate() {
            let q = polygon[(i + 1) % polygon.len()];
            let (sp, sq) = (side(plane, p), side(plane, q));
            if sp >= 0.0 {
                next.push(p);
            }
            if (sp >= 0.0) != (sq >= 0.0) {
                let t = sp / (sp - sq);
                next.push(p + (q - p) * t);
            }
        }
        std::mem::swap(&mut polygon, &mut next);
        if polygon.is_empty() {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use tequila_core::math::Transform;

    /// A camera at `z = 5` looking down `-Z` at the origin, 50 mm on a full
    /// frame, over a square picture 100 points a side.
    fn camera() -> (Camera, egui::Rect) {
        let camera = Camera { camera_to_world: Mat4::translation(vec3(0.0, 0.0, 5.0)), ..Camera::default() };
        (camera, egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(100.0, 100.0)))
    }

    /// Where a world point lands on the picture.
    fn on_screen(camera: &Camera, rect: egui::Rect, p: Vec3) -> egui::Pos2 {
        crate::gizmo_ui::project_point(camera, rect, p).expect("in front")
    }

    /// A unit cube about the origin, two triangles a face.
    fn cube() -> (Vec<Vec3>, Vec<u32>) {
        let positions = corners(&Aabb { min: Vec3::splat(-0.5), max: Vec3::splat(0.5) }).to_vec();
        let indices = vec![
            0, 1, 3, 0, 3, 2, 4, 6, 7, 4, 7, 5, 0, 4, 5, 0, 5, 1, 2, 3, 7, 2, 7, 6, 0, 2, 6, 0, 6, 4, 1, 5, 7, 1, 7, 3,
        ];
        (positions, indices)
    }

    fn judge(kind: Kind, camera: &Camera, rect: egui::Rect, from: egui::Pos2, to: egui::Pos2, at: Mat4) -> bool {
        let (positions, indices) = cube();
        let reach = Reach::new(camera, rect, egui::Rect::from_two_pos(from, to)).unwrap();
        let part = Part { positions: &positions, indices: &indices, bounds: Aabb { min: Vec3::splat(-0.5), max: Vec3::splat(0.5) }, to_world: &at };
        reach.takes(kind, part)
    }

    #[test]
    fn the_way_a_box_is_drawn_says_what_it_takes() {
        assert_eq!(Kind::of(egui::pos2(10.0, 10.0), egui::pos2(60.0, 40.0)), Kind::Window);
        assert_eq!(Kind::of(egui::pos2(10.0, 40.0), egui::pos2(60.0, 10.0)), Kind::Window);
        assert_eq!(Kind::of(egui::pos2(60.0, 10.0), egui::pos2(10.0, 40.0)), Kind::Crossing);
        assert_eq!(Kind::of(egui::pos2(60.0, 40.0), egui::pos2(10.0, 10.0)), Kind::Crossing);
    }

    /// A box round the whole cube takes it either way; a box half over it
    /// takes it only as a crossing; a box beside it takes it neither way.
    #[test]
    fn a_window_takes_what_is_inside_and_a_crossing_what_it_touches() {
        let (camera, rect) = camera();
        let at = Mat4::IDENTITY;
        let low = on_screen(&camera, rect, vec3(-0.6, -0.6, 0.5));
        let high = on_screen(&camera, rect, vec3(0.6, 0.6, 0.5));
        // Round it.
        assert!(judge(Kind::Window, &camera, rect, low, high, at));
        assert!(judge(Kind::Crossing, &camera, rect, low, high, at));
        // Over its right half.
        let middle = on_screen(&camera, rect, vec3(0.0, 0.0, 0.5));
        let over = (egui::pos2(middle.x, high.y), egui::pos2(high.x + 10.0, low.y));
        assert!(!judge(Kind::Window, &camera, rect, over.0, over.1, at));
        assert!(judge(Kind::Crossing, &camera, rect, over.0, over.1, at));
        // Wholly beside it.
        let beside = (egui::pos2(high.x + 2.0, high.y), egui::pos2(high.x + 20.0, low.y));
        assert!(!judge(Kind::Window, &camera, rect, beside.0, beside.1, at));
        assert!(!judge(Kind::Crossing, &camera, rect, beside.0, beside.1, at));
    }

    /// A small box in the middle of a face, with no corner of the part
    /// in it, still touches the part: the triangles are looked at, not
    /// only the points.
    #[test]
    fn a_crossing_inside_one_face_touches_it() {
        let (camera, rect) = camera();
        let middle = on_screen(&camera, rect, Vec3::ZERO);
        let (from, to) = (middle - egui::vec2(2.0, 2.0), middle + egui::vec2(2.0, 2.0));
        assert!(judge(Kind::Crossing, &camera, rect, from, to, Mat4::IDENTITY));
        assert!(!judge(Kind::Window, &camera, rect, from, to, Mat4::IDENTITY));
    }

    /// A box can reach past a part's corner without touching it: its
    /// bounds straddle the box, so the close look decides, and says no.
    #[test]
    fn a_box_past_a_turned_parts_corner_misses_it() {
        let (camera, rect) = camera();
        // Turned 45° about the view: a diamond. The box is off one edge
        // for some of its corners and off the other for the rest, so the
        // cheap look cannot settle it.
        let turned = Transform::from_matrix(Mat4::rotation(Vec3::Z, std::f32::consts::FRAC_PI_4)).unwrap();
        let corner = on_screen(&camera, rect, vec3(0.6, 0.6, 0.0));
        let past = on_screen(&camera, rect, vec3(1.2, 1.2, 0.0));
        assert!(!judge(Kind::Crossing, &camera, rect, past, corner, turned.matrix));
        // While one over its right-hand point touches it.
        let point = on_screen(&camera, rect, vec3(std::f32::consts::FRAC_1_SQRT_2, 0.0, 0.5));
        let over = (point - egui::vec2(3.0, 3.0), point + egui::vec2(3.0, 3.0));
        assert!(judge(Kind::Crossing, &camera, rect, over.1, over.0, turned.matrix));
    }

    /// Where a part stands is the box's business, not only its shape:
    /// moved out of the box, it is not taken; moved into it, it is.
    #[test]
    fn a_part_is_judged_where_it_stands() {
        let (camera, rect) = camera();
        // Round where it goes, with room for its far face: further away,
        // that is drawn nearer the middle of the picture.
        let low = on_screen(&camera, rect, vec3(1.2, -0.7, 0.5));
        let high = on_screen(&camera, rect, vec3(2.8, 0.7, 0.5));
        assert!(!judge(Kind::Window, &camera, rect, low, high, Mat4::IDENTITY));
        assert!(!judge(Kind::Crossing, &camera, rect, low, high, Mat4::IDENTITY));
        let moved = Mat4::translation(vec3(2.0, 0.0, 0.0));
        assert!(judge(Kind::Window, &camera, rect, low, high, moved));
    }

    /// A part reaching behind the camera is never wholly inside a box -
    /// some of it is out of sight - but a crossing over the part of it in
    /// view takes it.
    #[test]
    fn a_part_reaching_behind_the_camera_is_touched_not_enclosed() {
        let (camera, rect) = camera();
        // A long bar from well in front of the camera to behind it.
        let bar = Mat4::translation(vec3(0.0, 0.0, 3.0)) * Mat4::scale(vec3(0.2, 0.2, 8.0));
        let whole = (egui::pos2(1.0, 1.0), egui::pos2(99.0, 99.0));
        assert!(!judge(Kind::Window, &camera, rect, whole.0, whole.1, bar));
        assert!(judge(Kind::Crossing, &camera, rect, whole.1, whole.0, bar));
        // And a part wholly behind the camera is taken by nothing.
        let behind = Mat4::translation(vec3(0.0, 0.0, 8.0));
        assert!(!judge(Kind::Crossing, &camera, rect, whole.1, whole.0, behind));
    }

    /// A parallel camera has its box as a slab, not a pyramid: the same
    /// answers, from straight lines of sight.
    #[test]
    fn a_parallel_camera_boxes_alike() {
        let (mut camera, rect) = camera();
        camera.projection = Projection::Orthographic { scale: 4.0 };
        let low = on_screen(&camera, rect, vec3(-0.6, -0.6, 0.0));
        let high = on_screen(&camera, rect, vec3(0.6, 0.6, 0.0));
        assert!(judge(Kind::Window, &camera, rect, low, high, Mat4::IDENTITY));
        let middle = on_screen(&camera, rect, Vec3::ZERO);
        let half = (egui::pos2(middle.x, high.y), egui::pos2(high.x + 5.0, low.y));
        assert!(!judge(Kind::Window, &camera, rect, half.0, half.1, Mat4::IDENTITY));
        assert!(judge(Kind::Crossing, &camera, rect, half.1, half.0, Mat4::IDENTITY));
    }

    /// The cheap look settles whole parts without their points: wholly
    /// inside, or beyond one edge.
    #[test]
    fn bounds_settle_most_parts() {
        let (camera, rect) = camera();
        let low = on_screen(&camera, rect, vec3(-0.6, -0.6, 0.5));
        let high = on_screen(&camera, rect, vec3(0.6, 0.6, 0.5));
        let reach = Reach::new(&camera, rect, egui::Rect::from_two_pos(low, high)).unwrap();
        let unit = Aabb { min: Vec3::splat(-0.5), max: Vec3::splat(0.5) };
        assert_eq!(lies(&reach.in_part(&Mat4::IDENTITY), &unit), Lies::Inside);
        assert_eq!(lies(&reach.in_part(&Mat4::translation(vec3(5.0, 0.0, 0.0))), &unit), Lies::Outside);
        assert_eq!(lies(&reach.in_part(&Mat4::translation(vec3(0.5, 0.0, 0.0))), &unit), Lies::Across);
        // Judged with no points at all, since the bounds were enough.
        let empty_indices: [u32; 0] = [];
        let only_bounds = Part { positions: &[Vec3::ZERO], indices: &empty_indices, bounds: unit, to_world: &Mat4::IDENTITY };
        assert!(reach.takes(Kind::Window, only_bounds));
    }

    /// Thousands of parts, judged at once and quickly: the box in a
    /// corner of a grid of cubes takes the ones it covers.
    #[test]
    fn a_grid_of_thousands_is_judged_quickly() {
        let (camera, rect) = camera();
        let (positions, indices) = cube();
        let bounds = Aabb { min: Vec3::splat(-0.5), max: Vec3::splat(0.5) };
        // 64 by 64 cubes a twentieth the size, filling the view.
        let places: Vec<Mat4> = (0..64 * 64)
            .map(|i| {
                let (x, y) = ((i % 64) as f32, (i / 64) as f32);
                Mat4::translation(vec3(-1.6 + x * 0.05, -1.6 + y * 0.05, 0.0)) * Mat4::scale(Vec3::splat(0.03))
            })
            .collect();
        let parts: Vec<Part<'_>> = places.iter().map(|at| Part { positions: &positions, indices: &indices, bounds, to_world: at }).collect();
        let reach = Reach::new(&camera, rect, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(100.0, 100.0))).unwrap();
        let started = std::time::Instant::now();
        let taken = reach.taken(Kind::Window, &parts);
        assert!(started.elapsed() < std::time::Duration::from_secs(1), "{:?}", started.elapsed());
        // The whole picture holds the whole grid.
        assert_eq!(taken.iter().filter(|t| **t).count(), parts.len());
        // Its left half holds the 32 columns left of the middle: the
        // column on the middle line is only partly in, so a window leaves
        // it and a crossing takes it.
        let half = Reach::new(&camera, rect, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(50.0, 100.0))).unwrap();
        assert_eq!(half.taken(Kind::Window, &parts).iter().filter(|t| **t).count(), 32 * 64);
        assert_eq!(half.taken(Kind::Crossing, &parts).iter().filter(|t| **t).count(), 33 * 64);
    }
}
