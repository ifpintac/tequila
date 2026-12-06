//! Where a whole material sits on its part: one move, one turn and one size
//! that every pattern and every projected picture in its graph reads
//! through (`docs/04` §3.3's material placement).
//!
//! A material's patterns are functions of where the shading point is in the
//! part's own space - a wood's rings and a carbon weave's tows read Object
//! coordinates, a box-mapped picture projects the same point, a brushed
//! metal's lines run along one of its axes. So the material is placed by
//! placing that point: the renderer hands every coordinate the graph reads
//! through [`Placement::place`] first, and the whole material moves, turns
//! and grows as one, whatever its graph is made of. Nothing in the graph
//! changes, so a preset placed on one part is still the preset.
//!
//! What follows the placement: the part's own space (Texture Coordinate's
//! Object, and its Normal), every projection (flat, box, cylinder, sphere,
//! from three sides), Tequila's own patterns and the wear patterns. What
//! does not: the UV layout, which has no place in space to move (a UV-laid
//! picture is placed with its own Mapping or in the UV editor); Generated
//! coordinates, which are the part's box by definition; the world's
//! position and normals, which belong to the room; and labels, which are
//! placed on their own.
//!
//! The four engines apply it where each reads the point: Tequila's renderer
//! in `shade`, the card at the top of `prog_shade`, the Solid view in the
//! shader's preamble, and Cycles with the same arithmetic in nodes in front
//! of every Object and Normal read. Each takes [`Placement::inverse_rows`]
//! and the offset, so all four do the same sum.

use tequila_core::math::{vec3, Vec3};
use tequila_texture::projection::SurfacePoint;

/// The smallest and largest a material may be made, as a factor of its
/// own size: past these a pattern is a flat colour or one feature.
pub const MIN_SCALE: f32 = 1e-3;
pub const MAX_SCALE: f32 = 1e3;

/// Where a material sits on its part.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    /// Where the material's own origin has moved to, in the part's own
    /// space, in scene units (metres in a scene in metres).
    pub offset: Vec3,
    /// How it is turned, in degrees about the part's X, then Y, then Z
    /// axis: the order Blender's and Cycles' Mapping node have.
    pub turn: Vec3,
    /// How big it is: 2 makes every grain, weave and picture twice the size.
    pub scale: f32,
}

impl Default for Placement {
    fn default() -> Self {
        Placement::IDENTITY
    }
}

/// Rows of the rotation Cycles builds from Euler angles in radians, Z after
/// Y after X (`tequila_texture::cycles::ops`' mapping).
fn euler_rows(x: f32, y: f32, z: f32) -> [Vec3; 3] {
    let (sx, cx) = x.sin_cos();
    let (sy, cy) = y.sin_cos();
    let (sz, cz) = z.sin_cos();
    [
        vec3(cy * cz, sy * sx * cz - cx * sz, sy * cx * cz + sx * sz),
        vec3(cy * sz, sy * sx * sz + cx * cz, sy * cx * sz - sx * cz),
        vec3(-sy, cy * sx, cy * cx),
    ]
}

/// The Euler angles, in radians, that [`euler_rows`] turns back into
/// `rows`.
fn euler_of(rows: [Vec3; 3]) -> Vec3 {
    let sy = (-rows[2].x).clamp(-1.0, 1.0);
    let y = sy.asin();
    if (1.0 - sy.abs()) > 1e-6 {
        vec3(rows[2].y.atan2(rows[2].z), y, rows[1].x.atan2(rows[0].x))
    } else {
        // Turned a quarter about Y: X and Z turn about the same line, and
        // all of it is put in X.
        vec3((sy * rows[0].y).atan2(rows[1].y), y, 0.0)
    }
}

fn times(rows: &[Vec3; 3], v: Vec3) -> Vec3 {
    vec3(rows[0].dot(v), rows[1].dot(v), rows[2].dot(v))
}

fn transposed(rows: &[Vec3; 3]) -> [Vec3; 3] {
    [
        vec3(rows[0].x, rows[1].x, rows[2].x),
        vec3(rows[0].y, rows[1].y, rows[2].y),
        vec3(rows[0].z, rows[1].z, rows[2].z),
    ]
}

fn product(a: &[Vec3; 3], b: &[Vec3; 3]) -> [Vec3; 3] {
    let columns = transposed(b);
    [
        vec3(a[0].dot(columns[0]), a[0].dot(columns[1]), a[0].dot(columns[2])),
        vec3(a[1].dot(columns[0]), a[1].dot(columns[1]), a[1].dot(columns[2])),
        vec3(a[2].dot(columns[0]), a[2].dot(columns[1]), a[2].dot(columns[2])),
    ]
}

/// Rows of a turn of `radians` about the unit `axis` (Rodrigues).
fn axis_rows(axis: Vec3, radians: f32) -> [Vec3; 3] {
    let (s, c) = radians.sin_cos();
    let t = 1.0 - c;
    let Vec3 { x, y, z } = axis;
    [
        vec3(t * x * x + c, t * x * y - s * z, t * x * z + s * y),
        vec3(t * x * y + s * z, t * y * y + c, t * y * z - s * x),
        vec3(t * x * z - s * y, t * y * z + s * x, t * z * z + c),
    ]
}

impl Placement {
    /// Where the material was made to sit: nothing moved, turned or sized.
    pub const IDENTITY: Placement = Placement { offset: Vec3::ZERO, turn: Vec3::ZERO, scale: 1.0 };

    pub fn is_identity(&self) -> bool {
        *self == Placement::IDENTITY
    }

    /// The same, with anything that is not a number put back and the size
    /// kept within [`MIN_SCALE`] and [`MAX_SCALE`]. A turn is kept between
    /// -180 and 180 degrees, so the fields read as a person would set them.
    pub fn sanitized(self) -> Placement {
        let finite = |v: Vec3| vec3(
            if v.x.is_finite() { v.x } else { 0.0 },
            if v.y.is_finite() { v.y } else { 0.0 },
            if v.z.is_finite() { v.z } else { 0.0 },
        );
        let wrap = |degrees: f32| {
            let d = (degrees + 180.0).rem_euclid(360.0) - 180.0;
            // A whisker under -180 reads as 180.
            if d <= -179.9995 { 180.0 } else { d }
        };
        let turn = finite(self.turn);
        Placement {
            offset: finite(self.offset),
            turn: vec3(wrap(turn.x), wrap(turn.y), wrap(turn.z)),
            scale: if self.scale.is_finite() { self.scale.clamp(MIN_SCALE, MAX_SCALE) } else { 1.0 },
        }
    }

    /// The turn's rows, taking the material's axes onto the part's.
    pub fn rotation(&self) -> [Vec3; 3] {
        let r = self.turn * (std::f32::consts::PI / 180.0);
        euler_rows(r.x, r.y, r.z)
    }

    /// What the engines multiply by: the rows taking a point of the part,
    /// less the offset, to where it is in the material - the turn undone
    /// and the size divided out.
    pub fn inverse_rows(&self) -> [Vec3; 3] {
        let k = 1.0 / self.scale.max(MIN_SCALE);
        let t = transposed(&self.rotation());
        [t[0] * k, t[1] * k, t[2] * k]
    }

    /// The rows taking a direction of the part to the material's, without
    /// the size: what a normal is turned by.
    pub fn inverse_turn(&self) -> [Vec3; 3] {
        transposed(&self.rotation())
    }

    /// A point of the part, in its own space in scene units, as the
    /// material sees it.
    pub fn to_material(&self, point: Vec3) -> Vec3 {
        times(&self.inverse_rows(), point - self.offset)
    }

    /// A point of the material, where it lies on the part: the way back
    /// from [`Placement::to_material`].
    pub fn to_part(&self, point: Vec3) -> Vec3 {
        self.offset + times(&self.rotation(), point) * self.scale
    }

    /// A direction of the part, as the material sees it.
    pub fn direction_to_material(&self, direction: Vec3) -> Vec3 {
        times(&self.inverse_turn(), direction)
    }

    /// A direction of the material, as the part has it: what a normal a
    /// projected normal map decodes in the material's frame is turned back
    /// by.
    pub fn direction_to_part(&self, direction: Vec3) -> Vec3 {
        times(&self.rotation(), direction)
    }

    /// The shading point as the material reads it. Its place and normal
    /// are in the part's own space, the place in the mesh's units, which
    /// `scale` turns into scene units; the offset is in scene units. The
    /// footprint shrinks as the material grows, so a pattern made larger is
    /// filtered as the larger pattern it is. The UVs and the world stay.
    pub fn place(&self, point: &SurfacePoint) -> SurfacePoint {
        let units = if point.scale > 0.0 && point.scale.is_finite() { point.scale } else { 1.0 };
        // Through the same rows as the place, the size divided out by the
        // normalizing: one set of numbers for the card to repeat.
        let normal = times(&self.inverse_rows(), point.normal);
        SurfacePoint {
            position: self.to_material(point.position * units) / units,
            normal: normal.try_normalize().unwrap_or(point.normal),
            footprint: point.footprint / self.scale.max(MIN_SCALE),
            ..*point
        }
    }

    /// Moved along the part by `by`, in scene units in its own space.
    pub fn moved(&self, by: Vec3) -> Placement {
        Placement { offset: self.offset + by, ..*self }
    }

    /// `factor` times the size, about `about`: the point of the part there
    /// keeps the part of the material it shows.
    pub fn sized(&self, factor: f32, about: Vec3) -> Placement {
        let scale = (self.scale * factor).clamp(MIN_SCALE, MAX_SCALE);
        let factor = scale / self.scale.max(MIN_SCALE);
        Placement { offset: about + (self.offset - about) * factor, scale, ..*self }
    }

    /// Turned `radians` about the line through `about` along the unit
    /// `axis`, both in the part's own space, the right-hand way round.
    pub fn turned(&self, axis: Vec3, radians: f32, about: Vec3) -> Placement {
        let Some(axis) = axis.try_normalize() else { return *self };
        let q = axis_rows(axis, radians);
        let rows = product(&q, &self.rotation());
        let turn = euler_of(rows) * (180.0 / std::f32::consts::PI);
        Placement { offset: about + times(&q, self.offset - about), turn, scale: self.scale }.sanitized()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Vec3, b: Vec3, within: f32) -> bool {
        (a - b).length() <= within
    }

    fn placed() -> Placement {
        Placement { offset: vec3(0.02, -0.01, 0.005), turn: vec3(20.0, -35.0, 110.0), scale: 1.7 }
    }

    /// A point taken into the material and back is where it was, and the
    /// rows the engines use are the same sum.
    #[test]
    fn the_way_into_the_material_and_back_meet() {
        let p = placed();
        for q in [vec3(0.1, 0.2, -0.3), Vec3::ZERO, vec3(-0.04, 0.0, 0.07)] {
            let m = p.to_material(q);
            assert!(close(p.to_part(m), q, 1e-6), "{q:?} came back as {:?}", p.to_part(m));
            let rows = p.inverse_rows();
            let by_rows = vec3(rows[0].dot(q - p.offset), rows[1].dot(q - p.offset), rows[2].dot(q - p.offset));
            assert!(close(by_rows, m, 1e-7));
        }
        assert_eq!(Placement::IDENTITY.to_material(vec3(1.0, 2.0, 3.0)), vec3(1.0, 2.0, 3.0));
    }

    /// The turn is the Mapping node's: the same rows as Cycles builds.
    #[test]
    fn the_turn_is_the_mapping_nodes() {
        let p = placed();
        let r = p.turn * (std::f32::consts::PI / 180.0);
        let v = [0.3, -0.2, 0.9];
        let cycles = tequila_texture::cycles::ops::mapping(
            tequila_texture::cycles::ops::MappingKind::Point,
            v,
            [p.offset.x, p.offset.y, p.offset.z],
            [r.x, r.y, r.z],
            [p.scale; 3],
        );
        let ours = p.to_part(vec3(v[0], v[1], v[2]));
        assert!(close(ours, vec3(cycles[0], cycles[1], cycles[2]), 1e-6), "{ours:?} vs {cycles:?}");
    }

    /// Sizing and turning keep the point they are about where it was;
    /// moving moves every point by the same amount.
    #[test]
    fn sizing_and_turning_keep_their_anchor() {
        let p = placed();
        let anchor = vec3(0.05, 0.01, -0.02);
        let seen = p.to_material(anchor);
        for next in [p.sized(2.5, anchor), p.turned(vec3(0.3, 0.9, -0.2), 0.7, anchor), p.turned(Vec3::Y, -2.9, anchor)] {
            assert!(close(next.to_material(anchor), seen, 1e-5), "{next:?} moved its anchor: {:?} vs {seen:?}", next.to_material(anchor));
        }
        assert!((p.sized(2.0, anchor).scale - p.scale * 2.0).abs() < 1e-6);
        let elsewhere = vec3(-0.3, 0.2, 0.1);
        let moved = p.moved(vec3(0.01, 0.02, 0.03));
        assert!(close(moved.to_material(elsewhere + vec3(0.01, 0.02, 0.03)), p.to_material(elsewhere), 1e-6));
    }

    /// A turn about an axis turns the material about it, the right-hand
    /// way: a quarter about Z takes the material's X to the part's Y.
    #[test]
    fn a_turn_goes_the_right_hand_way_and_composes() {
        let p = Placement::IDENTITY.turned(Vec3::Z, std::f32::consts::FRAC_PI_2, Vec3::ZERO);
        assert!(close(p.to_part(Vec3::X), Vec3::Y, 1e-6), "{:?}", p.to_part(Vec3::X));
        assert!((p.turn.z - 90.0).abs() < 1e-3, "{:?}", p.turn);
        // Two turns about different axes are the product of the two, which
        // the Euler angles written back reproduce, gimbal or not.
        for (a, b) in [(Vec3::X, Vec3::Y), (Vec3::Y, Vec3::Z), (vec3(1.0, 1.0, 0.0), Vec3::X)] {
            for angle in [0.4, std::f32::consts::FRAC_PI_2, -1.2] {
                let twice = Placement::IDENTITY.turned(a, angle, Vec3::ZERO).turned(b, 0.9, Vec3::ZERO);
                let by_hand = |v: Vec3| times(&axis_rows(b.normalize(), 0.9), times(&axis_rows(a.normalize(), angle), v));
                for v in [Vec3::X, Vec3::Y, Vec3::Z] {
                    assert!(close(twice.to_part(v), by_hand(v), 1e-4), "{a:?} {b:?} {angle}: {:?} vs {:?}", twice.to_part(v), by_hand(v));
                }
            }
        }
    }

    /// The shading point is taken into the material in scene units, its
    /// normal turned, its footprint shrunk with the size; the UVs stay.
    #[test]
    fn the_shading_point_is_placed_in_scene_units() {
        let p = placed();
        let point = SurfacePoint {
            position: vec3(2.0, 1.0, -3.0),
            normal: Vec3::Y,
            uv: tequila_core::math::Vec2 { x: 0.25, y: 0.75 },
            footprint: 0.5,
            scale: 0.01,
            uv_footprint: None,
            curvature: 0.0,
            occlusion: 0.0,
            vertex_color: tequila_core::spectrum::Spectrum::ONE,
            world: Default::default(),
        };
        let placed = p.place(&point);
        assert!(close(placed.position * point.scale, p.to_material(point.position * point.scale), 1e-6));
        assert!(close(placed.normal, p.direction_to_material(Vec3::Y), 1e-6));
        assert!((placed.footprint - 0.5 / 1.7).abs() < 1e-6);
        assert_eq!((placed.uv.x, placed.uv.y), (0.25, 0.75));
        assert_eq!(Placement::IDENTITY.place(&point).position, point.position);
    }

    #[test]
    fn nonsense_is_put_back() {
        let wild = Placement { offset: vec3(f32::NAN, 1.0, 0.0), turn: vec3(370.0, -190.0, f32::INFINITY), scale: 0.0 }.sanitized();
        assert_eq!(wild.offset, vec3(0.0, 1.0, 0.0));
        assert!((wild.turn.x - 10.0).abs() < 1e-4 && (wild.turn.y - 170.0).abs() < 1e-4 && wild.turn.z == 0.0, "{:?}", wild.turn);
        assert_eq!(wild.scale, MIN_SCALE);
    }
}
