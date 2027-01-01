//! Meshes as solids: whether a point is inside one, whether a triangle
//! crosses its surface, and whether another's wall lies on one of its own.
//! What tells a liquid in its glass from one beside it, and parts that touch
//! from parts that do not, for the scene as it is made and for Cycles.

use rayon::prelude::*;
use tequila_core::math::Vec3;

/// Whether `triangles` close a solid: every edge shared by two of them,
/// their corners welded by position, since a UV seam or a hard edge stores
/// one corner several times; a gap or two, a CAD export's sliver, allowed.
pub fn closed(triangles: &[[Vec3; 3]]) -> bool {
    let bounds = Bounds::of(triangles.iter().flatten().copied());
    let reach = (bounds.hi - bounds.lo).length();
    if triangles.is_empty() || !(reach > 0.0) {
        return false;
    }
    // Sorted rather than looked up, which a mesh of a million triangles took
    // half a second of. A corner's place is a number of 21 bits each way.
    let step = f64::from(reach) * 1e-6;
    let place = |p: Vec3| {
        let along = |p: f32, lo: f32| ((f64::from(p) - f64::from(lo)) / step).round() as u64;
        along(p.x, bounds.lo.x) << 42 | along(p.y, bounds.lo.y) << 21 | along(p.z, bounds.lo.z)
    };
    let mut corners: Vec<(u64, u32)> = triangles.par_iter().enumerate().flat_map_iter(|(i, t)| (0..3).map(move |k| (place(t[k]), (3 * i + k) as u32))).collect();
    corners.par_sort_unstable();
    let mut welded = vec![0u32; corners.len()];
    let (mut number, mut last) = (0u32, corners[0].0);
    for (place, corner) in corners {
        if place != last {
            (number, last) = (number + 1, place);
        }
        welded[corner as usize] = number;
    }
    let mut edges: Vec<(u32, u32)> = welded
        .par_chunks_exact(3)
        .flat_map_iter(|t| [(t[0], t[1]), (t[1], t[2]), (t[2], t[0])])
        .filter(|(x, y)| x != y)
        .map(|(x, y)| (x.min(y), x.max(y)))
        .collect();
    edges.par_sort_unstable();
    let (mut all, mut open) = (0usize, 0usize);
    for uses in edges.chunk_by(|a, b| a == b) {
        all += 1;
        open += usize::from(uses.len() != 2);
    }
    all > 0 && open as f64 <= 0.01 * all as f64
}

/// What `triangles` enclose, above nought if they are wound to face out of
/// it.
pub fn volume(triangles: &[[Vec3; 3]]) -> f64 {
    let Some(from) = triangles.first().map(|t| t[0]) else { return 0.0 };
    triangles.iter().map(|t| f64::from((t[0] - from).dot((t[1] - from).cross(t[2] - from)))).sum::<f64>() / 6.0
}

/// A box round some points.
#[derive(Clone, Copy, Debug)]
pub struct Bounds {
    pub lo: Vec3,
    pub hi: Vec3,
}

impl Bounds {
    pub fn empty() -> Bounds {
        Bounds { lo: Vec3::splat(f32::INFINITY), hi: Vec3::splat(f32::NEG_INFINITY) }
    }

    pub fn of(points: impl IntoIterator<Item = Vec3>) -> Bounds {
        points.into_iter().fold(Bounds::empty(), |b, p| Bounds { lo: b.lo.min(p), hi: b.hi.max(p) })
    }

    pub fn overlaps(&self, other: &Bounds) -> bool {
        self.lo.x <= other.hi.x && other.lo.x <= self.hi.x && self.lo.y <= other.hi.y && other.lo.y <= self.hi.y && self.lo.z <= other.hi.z && other.lo.z <= self.hi.z
    }

    pub fn grown(&self, by: f32) -> Bounds {
        Bounds { lo: self.lo - Vec3::splat(by), hi: self.hi + Vec3::splat(by) }
    }

    pub fn contains(&self, p: Vec3) -> bool {
        p.x >= self.lo.x && p.x <= self.hi.x && p.y >= self.lo.y && p.y <= self.hi.y && p.z >= self.lo.z && p.z <= self.hi.z
    }

    /// Where along `origin + t direction` the ray enters and leaves, if it
    /// meets the box at all ahead of the origin.
    fn hit(&self, origin: Vec3, inverse: Vec3) -> bool {
        let (mut near, mut far) = (0.0f32, f32::INFINITY);
        for (o, inv, lo, hi) in [(origin.x, inverse.x, self.lo.x, self.hi.x), (origin.y, inverse.y, self.lo.y, self.hi.y), (origin.z, inverse.z, self.lo.z, self.hi.z)] {
            let (a, b) = ((lo - o) * inv, (hi - o) * inv);
            near = near.max(a.min(b));
            far = far.min(a.max(b));
        }
        near <= far
    }
}

/// A mesh's triangles, to ask where things are by them.
#[derive(Debug)]
pub struct Solid {
    triangles: Vec<[Vec3; 3]>,
    pub bounds: Bounds,
    nodes: Vec<Branch>,
}

/// A node of the bounding-volume tree: a box, and either two children (the
/// first at `first`, the second after it) or a run of triangles.
#[derive(Clone, Copy, Debug)]
struct Branch {
    bounds: Bounds,
    first: u32,
    count: u32,
}

impl Solid {
    pub fn new(mut triangles: Vec<[Vec3; 3]>) -> Solid {
        let nodes = branches(&mut triangles, 0);
        Solid { bounds: nodes[0].bounds, triangles, nodes }
    }

    /// Whether `p` is inside: the surface crossed an odd number of times on
    /// the way out, in each of three directions chosen to miss the grid an
    /// exporter's vertices sit on, by majority, so that a ray grazing an
    /// edge does not decide it.
    pub fn contains(&self, p: Vec3) -> bool {
        if !self.bounds.contains(p) {
            return false;
        }
        const WAYS: [[f32; 3]; 3] = [[0.5773, 0.5779, 0.5767], [-0.6015, 0.3112, 0.7356], [0.2441, -0.8513, 0.4645]];
        let odd = WAYS.iter().filter(|w| self.crossings(p, tequila_core::math::vec3(w[0], w[1], w[2]).normalize()) % 2 == 1).count();
        odd >= 2
    }

    /// What the surface encloses, above nought if its triangles are wound
    /// to face out of it.
    pub fn volume(&self) -> f64 {
        volume(&self.triangles)
    }

    /// Whether the surface has a wall within `off` of `p` along one there
    /// that faces `n`.
    pub fn flush(&self, p: Vec3, n: Vec3, off: f32) -> bool {
        self.any_near(Bounds::of([p]).grown(off), |o| along(n, normal(o)) && depth(&[p; 3], o) >= -off)
    }

    /// Whether the surface has walls that triangle `t` lies on, one no
    /// further than `off` from the other: walls that face as it does, and
    /// walls that face it.
    pub fn walls_on(&self, t: &[Vec3; 3], off: f32) -> (bool, bool) {
        let (mut with, mut against) = (false, false);
        self.any_near(Bounds::of(*t).grown(off), |o| {
            if on(t, o, off) {
                *(if normal(t).dot(normal(o)) > 0.0 { &mut with } else { &mut against }) = true;
            }
            with && against
        });
        (with, against)
    }

    /// Whether the surface crosses triangle `t`, or ends at it. Not where
    /// the two lie along each other, no more than `off` into one another:
    /// walls drawn flush, which nothing changes over.
    pub fn meets(&self, t: &[Vec3; 3], off: f32) -> bool {
        let furthest = [self.bounds.lo, self.bounds.hi, t[0], t[1], t[2]].iter().flat_map(|p| [p.x.abs(), p.y.abs(), p.z.abs()]).fold(0.0f32, f32::max);
        let slack = 1e-6 * furthest;
        self.any_near(Bounds::of(*t).grown(slack), |o| {
            let deep = depth(t, o);
            deep >= -slack && (deep > off || !along(normal(t), normal(o)))
        })
    }

    /// Whether `is` says yes to any of the triangles whose boxes meet
    /// `around`, asked until it does.
    fn any_near(&self, around: Bounds, mut is: impl FnMut(&[Vec3; 3]) -> bool) -> bool {
        let mut stack = vec![0usize];
        while let Some(at) = stack.pop() {
            let node = &self.nodes[at];
            if !node.bounds.overlaps(&around) {
                continue;
            }
            if node.count == 0 {
                stack.push(node.first as usize);
                stack.push(node.first as usize + 1);
                continue;
            }
            let own = &self.triangles[node.first as usize..(node.first + node.count) as usize];
            if own.iter().any(|o| Bounds::of(*o).overlaps(&around) && is(o)) {
                return true;
            }
        }
        false
    }

    fn crossings(&self, origin: Vec3, direction: Vec3) -> usize {
        let inverse = tequila_core::math::vec3(1.0 / direction.x, 1.0 / direction.y, 1.0 / direction.z);
        let mut count = 0;
        let mut stack = vec![0usize];
        while let Some(at) = stack.pop() {
            let node = &self.nodes[at];
            if !node.bounds.hit(origin, inverse) {
                continue;
            }
            if node.count == 0 {
                stack.push(node.first as usize);
                stack.push(node.first as usize + 1);
                continue;
            }
            for t in &self.triangles[node.first as usize..(node.first + node.count) as usize] {
                if crosses(origin, direction, t) {
                    count += 1;
                }
            }
        }
        count
    }
}

/// The tree over `triangles`, sorted into its order, its root first. They are
/// the whole's from `first` on.
fn branches(triangles: &mut [[Vec3; 3]], first: u32) -> Vec<Branch> {
    /// Triangles worth another core.
    const SHARED: usize = 16_384;
    let count = triangles.len();
    let bounds = Bounds::of(triangles.iter().flatten().copied());
    if count <= 8 {
        return vec![Branch { bounds, first, count: count as u32 }];
    }
    let centres = Bounds::of(triangles.iter().map(|t| (t[0] + t[1] + t[2]) / 3.0));
    let size = centres.hi - centres.lo;
    let axis = if size.x >= size.y && size.x >= size.z { 0 } else if size.y >= size.z { 1 } else { 2 };
    let key = |t: &[Vec3; 3]| {
        let c = t[0] + t[1] + t[2];
        [c.x, c.y, c.z][axis]
    };
    let half = count / 2;
    triangles.select_nth_unstable_by(half, |a, b| key(a).total_cmp(&key(b)));
    let (low, high) = triangles.split_at_mut(half);
    let second = first + half as u32;
    let (left, right) =
        if count > SHARED { rayon::join(|| branches(low, first), || branches(high, second)) } else { (branches(low, first), branches(high, second)) };
    // The two roots beside each other, after them what is under each.
    let (under_left, under_right) = (3u32, 2 + left.len() as u32);
    let moved = |branch: Branch, under: u32| if branch.count == 0 { Branch { first: branch.first - 1 + under, ..branch } } else { branch };
    let mut nodes = Vec::with_capacity(1 + left.len() + right.len());
    nodes.push(Branch { bounds, first: 1, count: 0 });
    let (mut left, mut right) = (left.into_iter().map(|b| moved(b, under_left)), right.into_iter().map(|b| moved(b, under_right)));
    nodes.extend(left.next());
    nodes.extend(right.next());
    nodes.extend(left);
    nodes.extend(right);
    nodes
}

/// The way triangle `t` faces as it is wound, as long as twice its area.
pub fn normal(t: &[Vec3; 3]) -> Vec3 {
    (t[1] - t[0]).cross(t[2] - t[0])
}

/// Whether triangles with the normals `n` and `m` lie along each other,
/// within 25 degrees: two round walls of one size, each in facets of its own.
fn along(n: Vec3, m: Vec3) -> bool {
    n.dot(m).abs() > 0.906 * n.length() * m.length()
}

/// How far `a` and `b` overlap along `way`, or, below nought, how far apart
/// they are, and the lesser of their widths along it.
fn overlap(a: &[Vec3; 3], b: &[Vec3; 3], way: Vec3) -> Option<(f32, f32)> {
    let long = way.length();
    if !(long > 0.0) {
        return None;
    }
    let span = |t: &[Vec3; 3]| t.iter().map(|v| v.dot(way)).fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), d| (lo.min(d), hi.max(d)));
    let ((a_lo, a_hi), (b_lo, b_hi)) = (span(a), span(b));
    Some(((a_hi - b_lo).min(b_hi - a_lo) / long, (a_hi - a_lo).min(b_hi - b_lo) / long))
}

/// Whether triangles `a` and `b` lie one on the other, no further than `off`
/// apart or into each other: over some of their faces, and not at an edge
/// alone as two beside each other do.
fn on(a: &[Vec3; 3], b: &[Vec3; 3], off: f32) -> bool {
    let (p, q) = (a.map(|v| v - a[0]), b.map(|v| v - a[0]));
    let (n, m) = (normal(&p), normal(&q));
    let beside = |t: &[Vec3; 3], n: Vec3| [t[1] - t[0], t[2] - t[1], t[0] - t[2]].map(|e| n.cross(e));
    along(n, m)
        && [n, m].iter().all(|way| overlap(&p, &q, *way).is_some_and(|(deep, _)| deep.abs() <= off))
        && beside(&p, n).iter().chain(&beside(&q, m)).all(|way| overlap(&p, &q, *way).is_some_and(|(deep, width)| deep > off.min(0.05 * width)))
}

/// How deep triangles `a` and `b` are in one another, or, below nought, how
/// far apart they are at least, by the directions that tell two triangles
/// apart if any does: their normals, an edge of each across the other, and,
/// for two in one plane, across each edge within it.
pub fn depth(a: &[Vec3; 3], b: &[Vec3; 3]) -> f32 {
    // From a corner of `a`, where the sums lose least.
    let (p, q) = (a.map(|v| v - a[0]), b.map(|v| v - a[0]));
    let edges = |t: &[Vec3; 3]| [t[1] - t[0], t[2] - t[1], t[0] - t[2]];
    let (e, f) = (edges(&p), edges(&q));
    let (n, m) = (e[0].cross(e[1]), f[0].cross(f[1]));
    let mut least = f32::INFINITY;
    let mut look = |way: Vec3| {
        if let Some((deep, _)) = overlap(&p, &q, way) {
            least = least.min(deep);
        }
    };
    look(n);
    look(m);
    for x in e {
        for y in f {
            look(x.cross(y));
        }
    }
    for k in 0..3 {
        look(n.cross(e[k]));
        look(m.cross(f[k]));
    }
    least
}

/// Whether the ray from `origin` along `direction` crosses triangle `t`
/// ahead of the origin (Möller and Trumbore).
fn crosses(origin: Vec3, direction: Vec3, t: &[Vec3; 3]) -> bool {
    let (e1, e2) = (t[1] - t[0], t[2] - t[0]);
    let p = direction.cross(e2);
    let det = e1.dot(p);
    if det.abs() < 1e-12 {
        return false;
    }
    let inv = 1.0 / det;
    let s = origin - t[0];
    let u = s.dot(p) * inv;
    if !(0.0..=1.0).contains(&u) {
        return false;
    }
    let q = s.cross(e1);
    let v = direction.dot(q) * inv;
    if v < 0.0 || u + v > 1.0 {
        return false;
    }
    e2.dot(q) * inv > 0.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use tequila_core::math::vec3;

    /// A square of two triangles facing up, `side` across from `low`.
    fn square(low: Vec3, side: f32) -> Vec<[Vec3; 3]> {
        let at = |x: f32, z: f32| low + vec3(x * side, 0.0, z * side);
        vec![[at(0.0, 0.0), at(0.0, 1.0), at(1.0, 1.0)], [at(0.0, 0.0), at(1.0, 1.0), at(1.0, 0.0)]]
    }

    /// A wall on another is told from one over it, through it, and beside it
    /// at an edge, whichever is the larger and wherever their corners are;
    /// and one that faces it from one that faces as it does.
    #[test]
    fn a_wall_on_another_is_told_from_one_beside_it() {
        let floor = Solid::new(square(vec3(-1.0, 0.0, -1.0), 2.0));
        let on = |walls: Vec<[Vec3; 3]>| walls.iter().map(|t| floor.walls_on(t, 1e-4)).fold((false, false), |(a, b), (c, d)| (a | c, b | d));
        let turned = |walls: Vec<[Vec3; 3]>| -> Vec<[Vec3; 3]> { walls.into_iter().map(|[a, b, c]| [a, c, b]).collect() };
        assert_eq!(on(square(vec3(0.1, 0.0, 0.2), 0.3)), (true, false));
        assert_eq!(on(turned(square(vec3(0.1, 0.0, 0.2), 0.3))), (false, true));
        assert_eq!(on(square(vec3(-9.0, 0.00005, -9.0), 18.0)), (true, false), "a larger one over all of it");
        assert_eq!(on(square(vec3(0.9, 0.0, 0.9), 0.3)), (true, false), "one over its corner");
        assert_eq!(on(square(vec3(0.1, 0.001, 0.2), 0.3)), (false, false), "over it");
        assert_eq!(on(square(vec3(1.0, 0.0, 0.0), 0.3)), (false, false), "beside it");
        assert_eq!(on(square(vec3(5.0, 0.0, 0.0), 0.3)), (false, false), "far off");
        let steep = square(vec3(0.0, 0.0, 0.0), 0.3).into_iter().map(|t| t.map(|p| vec3(p.x * 0.5, p.x, p.z))).collect();
        assert_eq!(on(steep), (false, false), "standing on it");
        let through = square(vec3(-0.3, 0.0, 0.0), 0.6).into_iter().map(|t| t.map(|p| vec3(p.x, 0.2 * p.x, p.z))).collect();
        assert_eq!(on(through), (false, false), "through it");
    }

    /// Round walls of one size lie on each other, whatever facets each has;
    /// and the edge where a wall's facets meet is not one lying on another.
    #[test]
    fn round_walls_lie_on_each_other_in_facets_of_their_own() {
        let tube = |sides: usize, radius: f32, low: f32, high: f32| -> Vec<[Vec3; 3]> {
            let at = |k: usize, y: f32| {
                let (sin, cos) = (std::f32::consts::TAU * (k % sides) as f32 / sides as f32).sin_cos();
                vec3(radius * cos, y, radius * sin)
            };
            (0..sides).flat_map(|k| [[at(k, low), at(k, high), at(k + 1, low)], [at(k + 1, low), at(k, high), at(k + 1, high)]]).collect()
        };
        let glass = Solid::new(tube(128, 0.032, 0.0, 0.14));
        let touched = |walls: Vec<[Vec3; 3]>| walls.iter().filter(|t| glass.walls_on(t, 4e-5) != (false, false)).count();
        assert_eq!(touched(tube(128, 0.032, 0.0, 0.13)), 256);
        assert_eq!(touched(tube(96, 0.032, 0.0, 0.13)), 192);
        assert_eq!(touched(tube(96, 0.0322, 0.0, 0.13)), 0, "a fifth of a millimetre into it");
        assert_eq!(touched(tube(128, 0.032, 0.14, 0.2)), 0, "standing on its rim");
    }
}
