//! Nested media for Cycles: a liquid in its glass, as Tequila's renderer
//! has it.
//!
//! A filled container is two media that overlap: the liquid is modelled a
//! fraction of a millimetre into its glass so that no air gap can open
//! between them, and in the overlap the liquid, whose priority is higher,
//! is what is there. Tequila's renderer keeps a stack of the media a path is
//! in and bends light at each surface by the indices actually meeting there
//! (`Media` in tequila-render-core's integrator). Cycles has no such stack:
//! every surface of the liquid met the air, and the glass's inner wall,
//! inside the liquid, bent light a second time as glass meeting air. Light
//! crossed an air gap that was not there, and perfume and drinks came out
//! paler than in Tequila's renderer.
//!
//! So the media are worked out here, from the geometry, before Cycles sees
//! it: for every vertex of every clear solid, which other solids it lies
//! inside. A vertex inside a medium of higher priority is on a surface that
//! is no boundary at all - the glass's inner wall under the liquid - and
//! light should pass it straight. A vertex inside one of lower priority is
//! on a surface that meets that medium rather than the air - the liquid's
//! side against the glass - and light should bend there by the ratio of
//! the two indices. Both go to Cycles as a vertex attribute
//! ([`MEDIA_ATTRIBUTE`]), which the material's shader reads: the outside
//! index in red, less one so that a mesh without it reads air, and in
//! green how far the surface is no boundary.
//!
//! Only along the line where two surfaces cross does it change over a
//! surface, so only there is a mesh made finer (`refined_where`), and only a
//! part whose box meets another's is looked at at all.
//!
//! A liquid may also be drawn flush with its glass, the two walls one. What
//! a point of such a wall is inside of is rounding's to say, so the
//! question is asked there just off the surface, on its outer side
//! ([`OFF`]), where the liquid's wall is in the glass and the glass's in the
//! liquid, as where they overlap; and the liquid's is moved that little
//! into the glass.

use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use tequila_core::math::Vec3;
use tequila_render_core::scene::SceneSnapshot;

/// The vertex attribute the media go to Cycles as.
pub const MEDIA_ATTRIBUTE: &str = "tq_media";

/// How long an edge of a medium's mesh may be, in metres, for what is
/// worked out at its vertices to follow the line where it meets another:
/// a bottle's walls are long strips from its base to its shoulder, whose
/// corners alone would spread "under the liquid" over the whole wall.
const FINEST_EDGE: f32 = 0.001;

/// How near to each other two walls are one wall, drawn flush, as a share of
/// the finest edge: a twentieth of a millimetre on a bottle.
const OFF: f32 = 0.05;

/// The most triangles a medium's mesh is refined to, past which its edges
/// stay longer than [`FINEST_EDGE`] and the line it meets another along is
/// that much softer. Only surfaces that lie in one another over a large area
/// come near it.
const MOST_TRIANGLES: usize = 1_500_000;

/// A medium's mesh as it goes to Cycles - refined where its edges were too
/// long to follow the line it meets another along - with what lies outside
/// each of its vertices: four numbers a vertex, red the outside medium's
/// index less one, green 1 where the surface is no boundary.
pub struct Outside {
    pub mesh: tequila_render_core::scene::Mesh,
    pub values: Vec<[f32; 4]>,
}

/// The instances, by index, whose surfaces meet another medium than the
/// air somewhere, and what they meet. Instances that meet only the air are
/// left out, and go to Cycles as they always did.
pub fn attributes(scene: &SceneSnapshot) -> HashMap<usize, Outside> {
    struct Part<'a> {
        instance: usize,
        priority: f32,
        ior: f32,
        mesh: &'a tequila_render_core::scene::Mesh,
        transform: &'a tequila_core::math::Transform,
        solid: Solid,
    }
    // Those whose boxes meet another's: a lens on its own, however fine its
    // mesh, costs nothing here.
    let boxes = clear_boxes(scene);
    let near: Vec<usize> =
        boxes.par_iter().filter(|(index, a)| boxes.iter().any(|(other, b)| other != index && a.overlaps(b))).map(|(index, _)| *index).collect();
    let parts: Vec<Part> = near
        .into_par_iter()
        .filter_map(|index| {
            let instance = &scene.instances[index];
            let (mesh, material) = (scene.meshes.get(instance.mesh.index())?, scene.materials.get(instance.material.index())?);
            let world: Vec<Vec3> = mesh.positions.iter().map(|p| instance.transform.matrix.transform_point(*p)).collect();
            let triangles: Vec<[Vec3; 3]> = mesh
                .indices
                .chunks_exact(3)
                .filter_map(|t| Some([*world.get(t[0] as usize)?, *world.get(t[1] as usize)?, *world.get(t[2] as usize)?]))
                .collect();
            closed(&triangles).then(|| Part {
                instance: index,
                priority: material.medium_priority,
                ior: material.specular_ior,
                mesh,
                transform: &instance.transform,
                solid: Solid::new(triangles),
            })
        })
        .collect();
    // Which of two parts flush with each other goes into the other: the one
    // that wins where both are, a liquid; of two alike, the smaller, which
    // is what stands in the other if either does.
    let goes_into = |a: &Part, b: &Part| {
        let size = |p: &Part| (p.solid.bounds.hi - p.solid.bounds.lo).length();
        b.priority.total_cmp(&a.priority).then(size(a).total_cmp(&size(b))).then(a.instance.cmp(&b.instance)).is_lt()
    };
    let outside = |a: &Part| {
        let others: Vec<&Part> = parts.iter().filter(|b| b.instance != a.instance && a.solid.bounds.overlaps(&b.solid.bounds)).collect();
        if others.is_empty() {
            return None;
        }
        // Fine enough, in the part's own units, for the line it meets
        // another along: a millimetre on a bottle, a three-hundredth of it
        // on a tank, where a millimetre would be millions of triangles.
        let m = &a.transform.matrix;
        let scale = [Vec3::X, Vec3::Y, Vec3::Z].iter().map(|v| m.transform_vector(*v).length()).sum::<f32>() / 3.0;
        let size = (a.solid.bounds.hi - a.solid.bounds.lo).length();
        let finest = FINEST_EDGE.max(size / 300.0);
        let off = finest * OFF;
        // Out of the part, by the way its triangles are wound.
        let out = if a.solid.volume() < 0.0 { -1.0 } else { 1.0 };
        // And only where it crosses another's surface: anywhere else a
        // triangle is all in the other or all out of it, its corners alike.
        // Refined all over, a shelf of twelve bottles took 29 s on one core,
        // and went to Cycles as millions of triangles.
        let mesh = refined_where(a.mesh, finest / scale.max(1e-9), MOST_TRIANGLES, |t| {
            let t = t.map(|p| m.transform_point(p));
            let n = normal(&t).try_normalize().unwrap_or(Vec3::ZERO) * out;
            others.iter().any(|b| {
                let within = |p: Vec3| b.solid.contains(if b.solid.flush(p, n, off) { p + n * off } else { p });
                b.solid.meets(&t, off) || within(t[0]) != within(t[1]) || within(t[1]) != within(t[2])
            })
        });
        let world: Vec<Vec3> = mesh.positions.par_iter().map(|p| m.transform_point(*p)).collect();
        let mut places = Places::default();
        places.add(&mesh.positions);
        let triangles: Vec<[usize; 3]> = mesh.indices.chunks_exact(3).map(|t| [t[0], t[1], t[2]].map(|i| i as usize)).collect();
        let mut values = vec![[0.0f32, 0.0, 0.0, 1.0]; world.len()];
        // The priority of the medium each vertex is found to meet so far.
        let mut meets = vec![f32::NEG_INFINITY; world.len()];
        // Where each place goes to lie in what it is flush with.
        let mut moved = vec![Vec3::ZERO; places.count()];
        let mut any = false;
        for b in &others {
            // The way out of each place on a wall flush with one of `b`'s:
            // nought anywhere else.
            let flush: Vec<(usize, Vec3)> = triangles
                .par_iter()
                .filter_map(|&t| {
                    let n = normal(&t.map(|i| world[i])).try_normalize()? * out;
                    let at = t.map(|i| b.solid.flush(world[i], n, off).then_some((places.of[i] as usize, n)));
                    at.iter().any(Option::is_some).then_some(at)
                })
                .flatten_iter()
                .flatten()
                .collect();
            let mut ways = vec![Vec3::ZERO; if flush.is_empty() { 0 } else { places.count() }];
            for (place, n) in flush {
                ways[place] += n;
            }
            let way = |v: usize| ways.get(places.of[v] as usize).and_then(|n| n.try_normalize()).map(|n| n * off);
            let within: Vec<bool> = world.par_iter().enumerate().map(|(v, p)| b.solid.contains(way(v).map_or(*p, |n| *p + n))).collect();
            for (v, _) in within.iter().enumerate().filter(|(_, within)| **within) {
                any = true;
                if b.priority > a.priority {
                    // Inside a medium that wins here: no boundary.
                    values[v][1] = 1.0;
                    continue;
                }
                if b.priority > meets[v] {
                    // Meeting `b` rather than the air: the highest-priority
                    // of the media around it that do not win over it.
                    meets[v] = b.priority;
                    values[v][0] = (b.ior - 1.0).max(0.0);
                }
                if goes_into(a, b) {
                    if let Some(n) = way(v) {
                        moved[places.of[v] as usize] = n * 2.0;
                    }
                }
            }
        }
        if !any {
            return None;
        }
        // A liquid flush with its glass, a hair into it, as one is modelled:
        // of two walls in one place a ray meets either or both, and drinks
        // came out streaked and short of their colour.
        if moved.iter().all(|by| *by == Vec3::ZERO) {
            return Some((a.instance, Outside { mesh, values }));
        }
        let pushed = |(v, p): (usize, &Vec3)| {
            let by = moved[places.of[v] as usize];
            if by == Vec3::ZERO { *p } else { a.transform.inverse.transform_point(world[v] + by) }
        };
        let positions = mesh.positions.iter().enumerate().map(pushed).collect();
        let mut apart = tequila_render_core::scene::Mesh::new(positions, mesh.indices);
        if !mesh.normals.is_empty() {
            apart = apart.with_normals(mesh.normals);
        }
        if !mesh.uvs.is_empty() {
            apart = apart.with_uvs(mesh.uvs);
        }
        Some((a.instance, Outside { mesh: apart, values }))
    };
    parts.par_iter().filter_map(outside).collect()
}

/// Whether a part may be a clear solid: something a path is inside once it is
/// through the surface. A thin wall is a pane, never a medium.
fn clear(mesh: &tequila_render_core::scene::Mesh, material: &tequila_materials::openpbr::Material) -> bool {
    mesh.fibres.is_none() && !material.geometry_thin_walled && material.transmission_weight >= 0.5
}

/// Whether one of `parts` may meet another clear part as [`attributes`] has
/// it, by the boxes around them alone: hidden or shown, what the other is
/// sent with changes.
pub fn any_may_meet(scene: &SceneSnapshot, parts: &[usize]) -> bool {
    let boxes = clear_boxes(scene);
    let parts: std::collections::HashSet<usize> = parts.iter().copied().collect();
    boxes.iter().filter(|(index, _)| parts.contains(index)).any(|(index, a)| boxes.iter().any(|(other, b)| other != index && a.overlaps(b)))
}

/// Whether a clear part moved against another it met, or may meet now, in
/// `new`, which has the parts of `old` in other places: what each is sent
/// with is where it met the other. A bottle moved with what is in it meets
/// it as it did.
pub fn meet_otherwise(old: &SceneSnapshot, new: &SceneSnapshot) -> bool {
    let moved = |i: usize| old.instances[i].transform != new.instances[i].transform;
    let is_clear = |i: usize| {
        let instance = &new.instances[i];
        new.meshes.get(instance.mesh.index()).zip(new.materials.get(instance.material.index())).is_some_and(|(mesh, material)| clear(mesh, material))
    };
    if old.instances.len() != new.instances.len() || !(0..new.instances.len()).any(|i| moved(i) && is_clear(i)) {
        return false;
    }
    // Whether the first's move, given to the second, puts it where it is, to
    // within what the sums are rounded by.
    let together = |a: usize, b: usize| {
        let Some(mesh) = new.meshes.get(new.instances[b].mesh.index()) else { return false };
        let motion = new.instances[a].transform.matrix * old.instances[a].transform.inverse;
        let bounds = mesh.bounds();
        (0..8).all(|corner| {
            let pick = |bit: usize, lo: f32, hi: f32| if corner & bit == 0 { lo } else { hi };
            let at = tequila_core::math::vec3(pick(1, bounds.min.x, bounds.max.x), pick(2, bounds.min.y, bounds.max.y), pick(4, bounds.min.z, bounds.max.z));
            let (was, is) = (old.instances[b].transform.matrix.transform_point(at), new.instances[b].transform.matrix.transform_point(at));
            (motion.transform_point(was) - is).length() <= 4e-6 * (was.length() + is.length())
        })
    };
    [old, new].iter().any(|scene| {
        let boxes = clear_boxes(scene);
        boxes.iter().filter(|(a, _)| moved(*a)).any(|(a, at)| boxes.iter().any(|(b, other)| a != b && at.overlaps(other) && !together(*a, *b)))
    })
}

/// The clear parts of `scene`, by instance, and the boxes around them.
fn clear_boxes(scene: &SceneSnapshot) -> Vec<(usize, Bounds)> {
    scene
        .instances
        .iter()
        .enumerate()
        .filter(|(_, instance)| !instance.light_proxy && instance.shadow_catcher.is_none())
        .filter_map(|(index, instance)| {
            let (mesh, material) = (scene.meshes.get(instance.mesh.index())?, scene.materials.get(instance.material.index())?);
            clear(mesh, material).then(|| {
                let bounds = mesh.bounds().transformed(&instance.transform);
                (index, Bounds { lo: bounds.min, hi: bounds.max })
            })
        })
        .collect()
}

/// The place each vertex is at, one number for all the vertices there.
#[derive(Default)]
struct Places {
    numbers: HashMap<[u32; 3], u32>,
    of: Vec<u32>,
}

impl Places {
    /// Number the places of `positions`, those numbered already left out.
    fn add(&mut self, positions: &[Vec3]) {
        for p in &positions[self.of.len()..] {
            let next = self.numbers.len() as u32;
            // Nought and minus nought are one place.
            self.of.push(*self.numbers.entry([p.x + 0.0, p.y + 0.0, p.z + 0.0].map(f32::to_bits)).or_insert(next));
        }
    }

    fn count(&self) -> usize {
        self.numbers.len()
    }
}

/// `mesh` with every edge longer than `longest` split at its middle,
/// again and again until none is, or until it has `most` triangles, in the
/// triangles `wanted` says yes to, asked of them and then of what they are
/// split into. An edge two triangles share is split once, for both, wanted
/// or not, and whether or not they share its corners' vertices - a hard
/// edge's faces each have their own - so nothing cracks open; the normals
/// and UVs at a new vertex are its edge's ends' between.
pub fn refined_where(
    mesh: &tequila_render_core::scene::Mesh,
    longest: f32,
    most: usize,
    wanted: impl Fn([Vec3; 3]) -> bool + Sync,
) -> tequila_render_core::scene::Mesh {
    let mut positions = mesh.positions.clone();
    let shaded = mesh.normals.len() == positions.len();
    let mapped = mesh.uvs.len() == positions.len();
    let mut normals = if shaded { mesh.normals.clone() } else { Vec::new() };
    let mut uvs = if mapped { mesh.uvs.clone() } else { Vec::new() };
    // Each triangle, and whether it may still be wanted: what is split off
    // one that is not is not either.
    let mut triangles: Vec<([u32; 3], bool)> = mesh
        .indices
        .chunks_exact(3)
        .filter(|t| t.iter().all(|&i| (i as usize) < positions.len()))
        .map(|t| ([t[0], t[1], t[2]], true))
        .collect();
    let limit = longest * longest;
    let long = |positions: &[Vec3], a: u32, b: u32| (positions[a as usize] - positions[b as usize]).length_squared() > limit;
    let mut places = Places::default();
    for _ in 0..16 {
        if triangles.len() >= most {
            break;
        }
        triangles.par_iter_mut().for_each(|(t, may)| {
            if *may && (0..3).any(|e| long(&positions, t[e], t[(e + 1) % 3])) {
                *may = wanted(t.map(|i| positions[i as usize]));
            }
        });
        let asked = |(t, may): &&([u32; 3], bool)| *may && (0..3).any(|e| long(&positions, t[e], t[(e + 1) % 3]));
        if !triangles.iter().any(|t| asked(&t)) {
            break;
        }
        places.add(&positions);
        let at = |a: u32, b: u32| {
            let (a, b) = (places.of[a as usize], places.of[b as usize]);
            (a.min(b), a.max(b))
        };
        let split: HashSet<(u32, u32)> = triangles
            .iter()
            .filter(asked)
            .flat_map(|(t, _)| (0..3).map(|e| (t[e], t[(e + 1) % 3])))
            .filter(|&(a, b)| long(&positions, a, b))
            .map(|(a, b)| at(a, b))
            .collect();
        let mut middles: HashMap<(u32, u32), u32> = HashMap::new();
        let mut next = Vec::with_capacity(triangles.len() + 3 * split.len());
        for &(t, may) in &triangles {
            let mut middle = [None; 3];
            for e in 0..3 {
                let (a, b) = (t[e], t[(e + 1) % 3]);
                if !long(&positions, a, b) || !split.contains(&at(a, b)) {
                    continue;
                }
                let key = (a.min(b), a.max(b));
                let m = *middles.entry(key).or_insert_with(|| {
                    let (i, j) = (a as usize, b as usize);
                    positions.push((positions[i] + positions[j]) * 0.5);
                    if shaded {
                        normals.push((normals[i] + normals[j]).try_normalize().unwrap_or(normals[i]));
                    }
                    if mapped {
                        uvs.push((uvs[i] + uvs[j]) * 0.5);
                    }
                    (positions.len() - 1) as u32
                });
                middle[e] = Some(m);
            }
            let mut push = |t: [u32; 3]| next.push((t, may));
            match middle.iter().filter(|m| m.is_some()).count() {
                0 => push(t),
                1 => {
                    // Turned so the split edge is the first.
                    let e = middle.iter().position(|m| m.is_some()).unwrap();
                    let (v0, v1, v2, m0) = (t[e], t[(e + 1) % 3], t[(e + 2) % 3], middle[e].unwrap());
                    push([v0, m0, v2]);
                    push([m0, v1, v2]);
                }
                2 => {
                    // Turned so the edge left whole is the last.
                    let whole = middle.iter().position(|m| m.is_none()).unwrap();
                    let r = (whole + 1) % 3;
                    let (v0, v1, v2) = (t[r], t[(r + 1) % 3], t[(r + 2) % 3]);
                    let (m0, m1) = (middle[r].unwrap(), middle[(r + 1) % 3].unwrap());
                    push([m0, v1, m1]);
                    push([v0, m0, m1]);
                    push([v0, m1, v2]);
                }
                _ => {
                    let (m0, m1, m2) = (middle[0].unwrap(), middle[1].unwrap(), middle[2].unwrap());
                    push([t[0], m0, m2]);
                    push([m0, t[1], m1]);
                    push([m2, m1, t[2]]);
                    push([m0, m1, m2]);
                }
            }
        }
        triangles = next;
    }
    let mut out = tequila_render_core::scene::Mesh::new(positions, triangles.into_iter().flat_map(|(t, _)| t).collect());
    if shaded {
        out = out.with_normals(normals);
    }
    if mapped {
        out = out.with_uvs(uvs);
    }
    out
}

/// Whether `triangles` close a solid: every edge shared by two of them,
/// their corners welded by position, since a UV seam or a hard edge stores
/// one corner several times; a gap or two, a CAD export's sliver, allowed.
pub fn closed(triangles: &[[Vec3; 3]]) -> bool {
    let bounds = Bounds::of(triangles.iter().flatten().copied());
    let reach = (bounds.hi - bounds.lo).length();
    if triangles.is_empty() || !(reach > 0.0) {
        return false;
    }
    let step = f64::from(reach) * 1e-6;
    let mut welded: HashMap<(i64, i64, i64), u32> = HashMap::new();
    let mut weld = |p: Vec3| {
        let key = ((f64::from(p.x) / step).round() as i64, (f64::from(p.y) / step).round() as i64, (f64::from(p.z) / step).round() as i64);
        let next = welded.len() as u32;
        *welded.entry(key).or_insert(next)
    };
    let mut edges: HashMap<(u32, u32), u32> = HashMap::new();
    for t in triangles {
        let [a, b, c] = t.map(&mut weld);
        for (x, y) in [(a, b), (b, c), (c, a)] {
            if x != y {
                *edges.entry((x.min(y), x.max(y))).or_insert(0) += 1;
            }
        }
    }
    let open = edges.values().filter(|&&uses| uses != 2).count();
    !edges.is_empty() && open as f64 <= 0.01 * edges.len() as f64
}

#[derive(Clone, Copy, Debug)]
struct Bounds {
    lo: Vec3,
    hi: Vec3,
}

impl Bounds {
    fn empty() -> Bounds {
        Bounds { lo: Vec3::splat(f32::INFINITY), hi: Vec3::splat(f32::NEG_INFINITY) }
    }

    fn of(points: impl IntoIterator<Item = Vec3>) -> Bounds {
        points.into_iter().fold(Bounds::empty(), |b, p| Bounds { lo: b.lo.min(p), hi: b.hi.max(p) })
    }

    fn overlaps(&self, other: &Bounds) -> bool {
        self.lo.x <= other.hi.x && other.lo.x <= self.hi.x && self.lo.y <= other.hi.y && other.lo.y <= self.hi.y && self.lo.z <= other.hi.z && other.lo.z <= self.hi.z
    }

    fn grown(&self, by: f32) -> Bounds {
        Bounds { lo: self.lo - Vec3::splat(by), hi: self.hi + Vec3::splat(by) }
    }

    fn contains(&self, p: Vec3) -> bool {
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

/// A closed mesh in the world, to ask whether a point is inside it.
struct Solid {
    triangles: Vec<[Vec3; 3]>,
    bounds: Bounds,
    nodes: Vec<Branch>,
}

/// A node of the bounding-volume tree: a box, and either two children (the
/// first at `first`, the second after it) or a run of triangles.
struct Branch {
    bounds: Bounds,
    first: u32,
    count: u32,
}

impl Solid {
    fn new(mut triangles: Vec<[Vec3; 3]>) -> Solid {
        let bounds = Bounds::of(triangles.iter().flatten().copied());
        let mut nodes = vec![Branch { bounds, first: 0, count: triangles.len() as u32 }];
        let mut stack = vec![0usize];
        while let Some(at) = stack.pop() {
            let (first, count) = (nodes[at].first as usize, nodes[at].count as usize);
            if count <= 8 {
                continue;
            }
            let span = &mut triangles[first..first + count];
            let centres = Bounds::of(span.iter().map(|t| (t[0] + t[1] + t[2]) / 3.0));
            let size = centres.hi - centres.lo;
            let axis = if size.x >= size.y && size.x >= size.z { 0 } else if size.y >= size.z { 1 } else { 2 };
            let key = |t: &[Vec3; 3]| {
                let c = t[0] + t[1] + t[2];
                [c.x, c.y, c.z][axis]
            };
            span.sort_unstable_by(|a, b| key(a).total_cmp(&key(b)));
            let half = count / 2;
            let left = Branch { bounds: Bounds::of(span[..half].iter().flatten().copied()), first: first as u32, count: half as u32 };
            let right = Branch { bounds: Bounds::of(span[half..].iter().flatten().copied()), first: (first + half) as u32, count: (count - half) as u32 };
            let child = nodes.len();
            nodes.push(left);
            nodes.push(right);
            // A branch: its children's index, no triangles of its own.
            nodes[at] = Branch { bounds: nodes[at].bounds, first: child as u32, count: 0 };
            stack.push(child);
            stack.push(child + 1);
        }
        Solid { triangles, bounds, nodes }
    }

    /// Whether `p` is inside: the surface crossed an odd number of times on
    /// the way out, in each of three directions chosen to miss the grid an
    /// exporter's vertices sit on, by majority, so that a ray grazing an
    /// edge does not decide it.
    fn contains(&self, p: Vec3) -> bool {
        if !self.bounds.contains(p) {
            return false;
        }
        const WAYS: [[f32; 3]; 3] = [[0.5773, 0.5779, 0.5767], [-0.6015, 0.3112, 0.7356], [0.2441, -0.8513, 0.4645]];
        let odd = WAYS.iter().filter(|w| self.crossings(p, tequila_core::math::vec3(w[0], w[1], w[2]).normalize()) % 2 == 1).count();
        odd >= 2
    }

    /// What the surface encloses, above nought if its triangles are wound
    /// to face out of it.
    fn volume(&self) -> f64 {
        let from = self.bounds.lo;
        self.triangles.iter().map(|t| f64::from((t[0] - from).dot((t[1] - from).cross(t[2] - from)))).sum::<f64>() / 6.0
    }

    /// Whether the surface has a wall within `off` of `p` along one there
    /// that faces `n`.
    fn flush(&self, p: Vec3, n: Vec3, off: f32) -> bool {
        let around = Bounds::of([p]).grown(off);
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
            if own.iter().any(|o| Bounds::of(*o).overlaps(&around) && along(n, normal(o)) && depth(&[p; 3], o) >= -off) {
                return true;
            }
        }
        false
    }

    /// Whether the surface crosses triangle `t`, or ends at it. Not where
    /// the two lie along each other, no more than `off` into one another:
    /// walls drawn flush, which nothing changes over.
    fn meets(&self, t: &[Vec3; 3], off: f32) -> bool {
        let furthest = [self.bounds.lo, self.bounds.hi, t[0], t[1], t[2]].iter().flat_map(|p| [p.x.abs(), p.y.abs(), p.z.abs()]).fold(0.0f32, f32::max);
        let slack = 1e-6 * furthest;
        let around = Bounds::of(*t).grown(slack);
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
            let crossed = |o: &[Vec3; 3]| {
                let deep = depth(t, o);
                deep >= -slack && (deep > off || !along(normal(t), normal(o)))
            };
            if own.iter().any(|o| Bounds::of(*o).overlaps(&around) && crossed(o)) {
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

fn normal(t: &[Vec3; 3]) -> Vec3 {
    (t[1] - t[0]).cross(t[2] - t[0])
}

/// Whether triangles with the normals `n` and `m` lie along each other,
/// within 25 degrees: two round walls of one size, each in facets of its own.
fn along(n: Vec3, m: Vec3) -> bool {
    n.dot(m).abs() > 0.906 * n.length() * m.length()
}

/// How deep triangles `a` and `b` are in one another, or, below nought, how
/// far apart they are at least, by the directions that tell two triangles
/// apart if any does: their normals, an edge of each across the other, and,
/// for two in one plane, across each edge within it.
fn depth(a: &[Vec3; 3], b: &[Vec3; 3]) -> f32 {
    // From a corner of `a`, where the sums lose least.
    let (p, q) = (a.map(|v| v - a[0]), b.map(|v| v - a[0]));
    let edges = |t: &[Vec3; 3]| [t[1] - t[0], t[2] - t[1], t[0] - t[2]];
    let (e, f) = (edges(&p), edges(&q));
    let (n, m) = (e[0].cross(e[1]), f[0].cross(f[1]));
    let mut least = f32::INFINITY;
    let mut look = |way: Vec3| {
        let long = way.length();
        if !(long > 0.0) {
            return;
        }
        let span = |t: &[Vec3; 3]| t.iter().map(|v| v.dot(way)).fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), d| (lo.min(d), hi.max(d)));
        let ((a_lo, a_hi), (b_lo, b_hi)) = (span(&p), span(&q));
        least = least.min((a_hi - b_lo).min(b_hi - a_lo) / long);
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

    /// A box from `lo` to `hi`, its faces turned out (or in, for a cavity).
    pub(crate) fn boxed(lo: Vec3, hi: Vec3, inward: bool) -> (Vec<Vec3>, Vec<u32>) {
        let p = |x: f32, y: f32, z: f32| vec3(x, y, z);
        let positions = vec![
            p(lo.x, lo.y, lo.z), p(hi.x, lo.y, lo.z), p(hi.x, hi.y, lo.z), p(lo.x, hi.y, lo.z),
            p(lo.x, lo.y, hi.z), p(hi.x, lo.y, hi.z), p(hi.x, hi.y, hi.z), p(lo.x, hi.y, hi.z),
        ];
        let faces: [[u32; 4]; 6] = [[0, 3, 2, 1], [4, 5, 6, 7], [0, 1, 5, 4], [2, 3, 7, 6], [1, 2, 6, 5], [0, 4, 7, 3]];
        let mut indices = Vec::new();
        for [a, b, c, d] in faces {
            if inward {
                indices.extend_from_slice(&[a, c, b, a, d, c]);
            } else {
                indices.extend_from_slice(&[a, b, c, a, c, d]);
            }
        }
        (positions, indices)
    }

    fn triangles(positions: &[Vec3], indices: &[u32]) -> Vec<[Vec3; 3]> {
        indices.chunks_exact(3).map(|t| [positions[t[0] as usize], positions[t[1] as usize], positions[t[2] as usize]]).collect()
    }

    /// Refined, no edge is longer than asked, the surface does not crack
    /// open, and the solid is the same solid.
    #[test]
    fn refining_splits_long_edges_and_keeps_the_solid_closed() {
        let (positions, indices) = boxed(vec3(0.0, 0.0, 0.0), vec3(0.1, 0.01, 0.002), false);
        let mesh = tequila_render_core::scene::Mesh::new(positions, indices);
        let refined = |mesh: &tequila_render_core::scene::Mesh, longest: f32, most: usize| refined_where(mesh, longest, most, |_| true);
        let fine = refined(&mesh, 0.001, 1_000_000);
        let longest = fine
            .indices
            .chunks_exact(3)
            .flat_map(|t| [(t[0], t[1]), (t[1], t[2]), (t[2], t[0])])
            .map(|(a, b)| (fine.positions[a as usize] - fine.positions[b as usize]).length())
            .fold(0.0f32, f32::max);
        assert!(longest <= 0.001 + 1e-6, "an edge {longest} long is left");
        assert!(closed(&triangles(&fine.positions, &fine.indices)), "refining cracked the box open");
        let volume = |m: &tequila_render_core::scene::Mesh| {
            m.indices
                .chunks_exact(3)
                .map(|t| {
                    let [a, b, c] = [t[0], t[1], t[2]].map(|i| m.positions[i as usize]);
                    f64::from(a.dot(b.cross(c))) / 6.0
                })
                .sum::<f64>()
        };
        assert!((volume(&fine) / volume(&mesh) - 1.0).abs() < 1e-4, "the solid changed");
        assert!(refined(&mesh, 0.0001, 5_000).indices.len() / 3 < 20_000, "the budget was not kept");
    }

    /// Refined in one corner of one face, a box whose faces each have their
    /// own vertices stays closed: the face beside it is split where it is,
    /// though they share no vertex. And away from there nothing is split.
    #[test]
    fn refining_part_of_a_solid_cracks_no_edge_open() {
        let (shared, indices) = boxed(vec3(0.0, 0.0, 0.0), vec3(0.1, 0.1, 0.1), false);
        // A vertex a corner of each face, as a hard edge has them.
        let positions: Vec<Vec3> = indices.iter().map(|&i| shared[i as usize]).collect();
        let count = positions.len() as u32;
        let mesh = tequila_render_core::scene::Mesh::new(positions, (0..count).collect());
        let corner = Solid::new(triangles(&shared, &indices).iter().map(|t| t.map(|p| p * 0.05 - Vec3::splat(0.001))).collect());
        let fine = refined_where(&mesh, 0.001, 1_000_000, |t| corner.meets(&t, 0.0));
        let made = triangles(&fine.positions, &fine.indices);
        // Every edge shared by two, none let off.
        let mut edges: HashMap<[[u32; 3]; 2], u32> = HashMap::new();
        for t in &made {
            for e in 0..3 {
                let mut ends = [t[e], t[(e + 1) % 3]].map(|p| [p.x + 0.0, p.y + 0.0, p.z + 0.0].map(f32::to_bits));
                ends.sort_unstable();
                *edges.entry(ends).or_insert(0) += 1;
            }
        }
        assert!(edges.values().all(|&uses| uses == 2), "an edge is split on one side and not on the other");
        assert!(made.len() > 100, "the corner was not refined: {} triangles", made.len());
        assert!(made.len() < 2_000, "the box was refined all over: {} triangles", made.len());
    }

    /// Triangles apart, touching and crossing, in one plane and not.
    #[test]
    fn triangles_that_cross_are_told_from_those_that_do_not() {
        let apart = |a: &[Vec3; 3], b: &[Vec3; 3], slack: f32| depth(a, b) < -slack;
        let t = [vec3(0.0, 0.0, 0.0), vec3(1.0, 0.0, 0.0), vec3(0.0, 1.0, 0.0)];
        let moved = |by: Vec3| t.map(|p| p + by);
        assert!(apart(&t, &moved(vec3(0.0, 0.0, 0.01)), 1e-6), "one above the other");
        assert!(!apart(&t, &t, 1e-6), "the same");
        assert!(apart(&t, &moved(vec3(1.01, 0.0, 0.0)), 1e-6), "side by side in a plane");
        assert!(apart(&t, &t.map(|p| vec3(1.02 - p.x, 1.02 - p.y, 0.0)), 1e-6), "in a plane, their boxes over one another");
        assert!(!apart(&t, &moved(vec3(1.0, 0.0, 0.0)), 1e-6), "a corner touches");
        let through = [vec3(0.2, 0.2, -1.0), vec3(0.2, 0.2, 1.0), vec3(0.3, 0.2, 1.0)];
        assert!(!apart(&t, &through, 1e-6), "one through the other");
        assert!(apart(&t, &through.map(|p| p + vec3(0.5, 0.5, 0.0)), 1e-6), "past its slanting side");
    }

    /// A hollow box of glass and a liquid in it, and beside them a block of
    /// glass and one of plastic.
    fn liquid_in_glass() -> SceneSnapshot {
        use std::sync::Arc;
        use tequila_core::ids::{InstanceId, MaterialId, MeshId};
        use tequila_materials::material_type::MaterialType;
        use tequila_render_core::environment::Environment;
        use tequila_render_core::scene::{Instance, Mesh};
        let (mut glass_positions, mut glass_indices) = boxed(vec3(-0.03, 0.0, -0.03), vec3(0.03, 0.08, 0.03), false);
        let (cavity, cavity_indices) = boxed(vec3(-0.027, 0.003, -0.027), vec3(0.027, 0.077, 0.027), true);
        glass_positions.extend(cavity);
        glass_indices.extend(cavity_indices.iter().map(|i| i + 8));
        let (liquid_positions, liquid_indices) = boxed(vec3(-0.028, 0.002, -0.028), vec3(0.028, 0.05, 0.028), false);
        let block = |x: f32| {
            let (positions, indices) = boxed(vec3(x, 0.0, -0.02), vec3(x + 0.04, 0.04, 0.02), false);
            Arc::new(Mesh::new(positions, indices))
        };
        SceneSnapshot::new(
            vec![Arc::new(Mesh::new(glass_positions, glass_indices)), Arc::new(Mesh::new(liquid_positions, liquid_indices)), block(0.2), block(0.3)],
            (0..4).map(|i| Instance::new(InstanceId(i), MeshId(i), MaterialId([0, 1, 0, 2][i as usize]))).collect(),
            vec![MaterialType::GlassSolid.defaults(), MaterialType::Liquid.defaults(), MaterialType::Plastic.defaults()],
            Arc::new(Environment::uniform(tequila_core::spectrum::Spectrum::splat(0.5))),
        )
    }

    /// A liquid moved in its glass, or a clear part into or out of another,
    /// is more than a move: where they meet is in what each is sent with. The
    /// two moved together, however far, are only moved, as are parts that
    /// meet no clear one.
    #[test]
    fn a_clear_part_moved_against_one_it_meets_is_more_than_a_move() {
        use crate::translate::only_moved;
        use tequila_core::math::{Mat4, Transform};
        let old = liquid_in_glass();
        let moved = |scene: &SceneSnapshot, parts: &[usize], by: Transform| {
            let mut new = scene.clone();
            for &part in parts {
                new.instances[part].transform = Transform::from_matrix(by.matrix * scene.instances[part].transform.matrix).expect("it inverts");
            }
            new
        };
        let up = Transform::translation(vec3(0.0, 0.0002, 0.0));
        let lifted = moved(&old, &[1], up);
        assert!(!only_moved(&old, &lifted), "the liquid moved in its glass");
        assert!(!only_moved(&lifted, &old), "and back");
        assert!(!only_moved(&old, &moved(&old, &[0], up)), "the glass moved round its liquid");
        let away = moved(&old, &[1], Transform::translation(vec3(0.0, 0.5, 0.0)));
        assert!(!only_moved(&old, &away) && !only_moved(&away, &old), "the liquid out of its glass, and into it");
        assert!(only_moved(&away, &moved(&away, &[1], up)), "a liquid that met nothing, and does not now");
        assert!(!only_moved(&old, &moved(&old, &[2], Transform::translation(vec3(-0.2, 0.0, 0.0)))), "another clear part into the glass");

        // Turned and carried off in steps, as a hand does it, together.
        let step = Transform::from_matrix(Mat4::translation(vec3(0.013, 0.002, -0.007)) * Mat4::rotation(vec3(0.3, 0.8, 0.1).normalize(), 0.11)).expect("it inverts");
        let mut at = old.clone();
        for number in 0..50 {
            let next = moved(&at, &[0, 1], step);
            assert!(only_moved(&at, &next), "the glass carried off with its liquid, step {number}");
            at = next;
        }
        assert!(only_moved(&old, &moved(&old, &[2], up)), "a clear part by itself");
        assert!(only_moved(&old, &moved(&old, &[3], Transform::translation(vec3(-0.3, 0.0, 0.0)))), "plastic into the glass");
    }

    /// A box of glass, hollow, and a liquid in it modelled a millimetre into
    /// its walls and floor and filled two thirds up: the liquid's side
    /// against the wall meets the glass, its surface the air; the glass's
    /// wall under the liquid is no boundary, above it glass meeting air.
    #[test]
    fn a_liquid_meets_its_glass_and_the_glass_wall_under_it_is_no_boundary() {
        use tequila_materials::material_type::MaterialType;
        let scene = liquid_in_glass();
        let found = attributes(&scene);
        // What the surface carries at `p`, a point on it: its triangle's
        // corners' between them, as the renderer reads it.
        let at = |outside: &Outside, p: Vec3| {
            let found = outside.mesh.indices.chunks_exact(3).find_map(|t| {
                let [a, b, c] = [t[0], t[1], t[2]].map(|i| outside.mesh.positions[i as usize]);
                let n = (b - a).cross(c - a);
                let share = |x: Vec3, y: Vec3| (y - x).cross(p - x).dot(n) / n.dot(n);
                let w = [share(b, c), share(c, a), share(a, b)];
                let on = (p - a).dot(n).abs() <= 1e-6 * n.length() && w.iter().all(|w| *w >= -1e-4);
                on.then(|| [0, 1, 2, 3].map(|k| (0..3).map(|v| w[v] * outside.values[t[v] as usize][k]).sum::<f32>()))
            });
            found.expect("a point on the surface")
        };
        let liquid = found.get(&1).expect("the liquid meets its glass");
        let glass_ior = MaterialType::GlassSolid.defaults().specular_ior;
        let side = at(liquid, vec3(0.028, 0.025, 0.0));
        assert!((side[0] - (glass_ior - 1.0)).abs() < 1e-4 && side[1] == 0.0, "the liquid's side reads {side:?}");
        let top = at(liquid, vec3(0.0, 0.05, 0.0));
        assert_eq!((top[0], top[1]), (0.0, 0.0), "the liquid's surface meets the air");
        let glass = found.get(&0).expect("the glass meets its liquid");
        let under = at(glass, vec3(0.027, 0.025, 0.0));
        assert!((under[1] - 1.0).abs() < 1e-4, "the wall under the liquid reads {under:?}");
        let above = at(glass, vec3(0.027, 0.065, 0.0));
        assert_eq!((above[0], above[1]), (0.0, 0.0), "the wall above the liquid reads {above:?}");
        let outer = at(glass, vec3(0.03, 0.025, 0.0));
        assert_eq!((outer[0], outer[1]), (0.0, 0.0), "the glass's outside reads {outer:?}");
    }

    /// The triangles of `scene`'s first two parts refined all over.
    fn all_over(scene: &SceneSnapshot) -> usize {
        scene.meshes[..2].iter().map(|m| refined_where(m, FINEST_EDGE, MOST_TRIANGLES, |_| true).indices.len() / 3).sum()
    }

    /// What each part carries is right all over it and not only at its
    /// corners, and is carried on few triangles: refined where the surfaces
    /// cross and nowhere else. They were refined all over, and a shelf of
    /// bottles took half a minute to get ready for Cycles.
    #[test]
    fn what_a_part_meets_is_right_all_over_it_on_few_triangles() {
        let scene = liquid_in_glass();
        let found = attributes(&scene);
        let solid = |i: usize| Solid::new(triangles(&scene.meshes[i].positions, &scene.meshes[i].indices));
        let solids = [solid(0), solid(1)];
        let ior = |i: usize| scene.materials[i].specular_ior - 1.0;
        let mut count = 0;
        for (part, other) in [(0usize, 1usize), (1, 0)] {
            let outside = &found[&part];
            count += outside.mesh.indices.len() / 3;
            let (mut looked, mut inside) = (0, 0);
            for t in outside.mesh.indices.chunks_exact(3).map(|t| [t[0], t[1], t[2]].map(|i| i as usize)) {
                let corners = t.map(|i| outside.mesh.positions[i]);
                // A triangle the other's surface crosses is part in, part out.
                if solids[other].meets(&corners, FINEST_EDGE * OFF) {
                    let longest = (0..3).map(|e| (corners[e] - corners[(e + 1) % 3]).length()).fold(0.0f32, f32::max);
                    assert!(longest <= FINEST_EDGE + 1e-6, "part {part} changes over a triangle {longest} long");
                    continue;
                }
                for w in [[0.9, 0.05, 0.05], [0.05, 0.9, 0.05], [0.05, 0.05, 0.9], [0.34, 0.33, 0.33]] {
                    let p = corners[0] * w[0] + corners[1] * w[1] + corners[2] * w[2];
                    let has = [0, 1].map(|c| (0..3).map(|k| outside.values[t[k]][c] * w[k]).sum::<f32>());
                    let within = solids[other].contains(p);
                    // The liquid wins where both are: the glass is no
                    // boundary there, and the liquid meets the glass.
                    let wants = if !within { [0.0, 0.0] } else if part == 0 { [0.0, 1.0] } else { [ior(0), 0.0] };
                    assert!((0..2).all(|c| (has[c] - wants[c]).abs() < 1e-5), "part {part} at {p:?} carries {has:?}, not {wants:?}");
                    (looked, inside) = (looked + 1, inside + usize::from(within));
                }
            }
            assert!(looked > 100 && inside > 0 && inside < looked, "part {part}: {inside} of {looked} points inside the other");
        }
        let all_over = all_over(&scene);
        assert!(count * 5 < all_over, "{count} triangles for a box and its liquid, {all_over} refined all over");
    }

    /// A liquid drawn flush with its glass is sent a tenth of a millimetre
    /// into it and meets it all along, and its glass's wall is no boundary
    /// under it: as one drawn into the glass, on as few triangles, with a
    /// Priority of its own or not. In one place the two walls were anybody's,
    /// and cut fine all over for it.
    #[test]
    fn a_liquid_flush_with_its_glass_goes_into_it() {
        use std::sync::Arc;
        let mut scene = liquid_in_glass();
        let (positions, indices) = boxed(vec3(-0.027, 0.003, -0.027), vec3(0.027, 0.05, 0.027), false);
        scene.meshes[1] = Arc::new(tequila_render_core::scene::Mesh::new(positions, indices));
        for priority in [1.0, 0.0] {
            scene.materials[1].medium_priority = priority;
            let found = attributes(&scene);
            let count: usize = found.values().map(|o| o.mesh.indices.len() / 3).sum();
            let all_over = all_over(&scene);
            assert!(count * 5 < all_over, "{count} triangles for a box and its liquid, {all_over} refined all over");
            let liquid = &found[&1];
            let bounds = liquid.mesh.bounds();
            for (is, was) in [(bounds.min.x, -0.027f32), (bounds.max.x, 0.027), (bounds.min.z, -0.027), (bounds.max.z, 0.027), (bounds.min.y, 0.003)] {
                let by = if was == 0.003 { was - is } else { is.abs() - was.abs() };
                assert!((0.3e-4..=1.1e-4).contains(&by), "priority {priority}: a wall at {was} went {by} into the glass");
            }
            assert!(closed(&triangles(&liquid.mesh.positions, &liquid.mesh.indices)), "moving its walls opened the liquid");
            let meets_glass = scene.materials[0].specular_ior - 1.0;
            let (mut walls, mut tops) = (0, 0);
            for (p, v) in liquid.mesh.positions.iter().zip(&liquid.values) {
                let rim = p.x.abs().max(p.z.abs()) > 0.0269;
                if rim || p.y < 0.01 {
                    assert!((v[0] - meets_glass).abs() < 1e-5 && v[1] == 0.0, "priority {priority}: the wall at {p:?} reads {v:?}");
                    walls += 1;
                } else {
                    assert!(v[0] == 0.0 && v[1] == 0.0, "priority {priority}: the surface at {p:?} reads {v:?}");
                    tops += 1;
                }
            }
            assert!(walls > 8 && tops > 8, "{walls} vertices on the walls and {tops} on the surface");
            // The glass stays where it is, and its wall knows the liquid.
            let glass = &found[&0];
            let (glass_bounds, its) = (glass.mesh.bounds(), scene.meshes[0].bounds());
            assert!((glass_bounds.min - its.min).length() == 0.0 && (glass_bounds.max - its.max).length() == 0.0, "the glass moved");
            let under = glass.mesh.positions.iter().zip(&glass.values).filter(|(p, _)| (p.x - 0.027).abs() < 1e-6 && p.y < 0.049 && p.z.abs() < 0.0271);
            for (p, v) in under {
                let wants = if priority > 0.0 { [0.0, 1.0] } else { [scene.materials[1].specular_ior - 1.0, 0.0] };
                assert!((v[0] - wants[0]).abs() < 1e-5 && v[1] == wants[1], "priority {priority}: the glass's wall at {p:?} reads {v:?}");
            }
        }
    }

    /// Clear parts near each other that do not touch - lenses under a cover -
    /// go to Cycles as they are.
    #[test]
    fn clear_parts_that_do_not_touch_are_not_refined() {
        use std::sync::Arc;
        let mut scene = liquid_in_glass();
        // The liquid a small block in the middle of the cavity, clear of it.
        let (positions, indices) = boxed(vec3(-0.01, 0.02, -0.01), vec3(0.01, 0.04, 0.01), false);
        scene.meshes[1] = Arc::new(tequila_render_core::scene::Mesh::new(positions, indices));
        assert!(attributes(&scene).is_empty(), "in the cavity's air it meets nothing");
        // And one wholly in the glass block beside it: it meets the glass all
        // over, and is one value all over.
        let (positions, indices) = boxed(vec3(0.21, 0.01, -0.01), vec3(0.23, 0.03, 0.01), false);
        scene.meshes[1] = Arc::new(tequila_render_core::scene::Mesh::new(positions, indices));
        let found = attributes(&scene);
        assert_eq!(found.keys().copied().collect::<Vec<_>>(), [1]);
        assert_eq!(found[&1].mesh.indices.len() / 3, 12, "one value needs no more triangles");
        assert!(found[&1].values.iter().all(|v| (v[0] - (scene.materials[0].specular_ior - 1.0)).abs() < 1e-6 && v[1] == 0.0));
    }

    /// A box knows what is inside it, edges and corners included; an open
    /// box is not closed, a whole one is.
    #[test]
    fn a_solid_knows_its_inside() {
        let (positions, indices) = boxed(vec3(-1.0, -1.0, -1.0), vec3(1.0, 1.0, 1.0), false);
        let solid = Solid::new(triangles(&positions, &indices));
        assert!(solid.contains(Vec3::ZERO));
        assert!(solid.contains(vec3(0.99, 0.99, -0.99)), "near a corner");
        assert!(solid.contains(vec3(0.0, 0.0, 0.999)), "near a face");
        assert!(!solid.contains(vec3(1.01, 0.0, 0.0)));
        assert!(!solid.contains(vec3(5.0, 5.0, 5.0)));
        assert!(closed(&triangles(&positions, &indices)));
        assert!(!closed(&triangles(&positions, &indices[6..])), "a box with its lid off");
    }
}
