//! Clear parts that touch another part, a hair apart from it or in it: a
//! drink drawn exactly against its glass, a glass standing on a table.
//!
//! CAD parts are drawn touching: the wall of the one is the wall of the
//! other, in one place. Light goes through a clear part, so it has both walls
//! to cross there, and no renderer can. The ray tracer finds one of the two,
//! the next ray starts a hair past it so as not to meet it again, and so past
//! the other too, which is never seen. Drinks came out pale; a jar of cream
//! dark, and on the graphics card all but empty; a block of glass on a white
//! table black, since the table's top was never met and its inside was.
//!
//! So the two walls are put apart as the renderers' scene is made, by a two
//! thousandth of the part's size: a twentieth of a millimetre on a jar. The
//! smaller of the two parts has its wall moved, where the two touch and
//! nowhere else, and every renderer has the same scene and knows of nothing.
//!
//! Which way is what is there between them:
//!
//! - A liquid is in contact with what holds it, and so are two parts light
//!   goes on inside of, as the medium stack has them (`docs/01` §6.1): the
//!   one is moved into the other, as a liquid is modelled.
//! - Anything hard only rests against what it touches, with air between: a
//!   glass on its table, a pane in its frame, a metal core in a glass block.
//!   It is moved away.
//!
//! Parts nothing shines through are left alone, touching or not: nobody sees
//! their walls meet. So is a part that is no solid, which has no inside to
//! be moved into or out of. The floor keeps itself below what stands on it
//! ([`tequila_render_core::scene::SceneSnapshot::floor_gap`]).

use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use tequila_core::ids::{MaterialId, MeshId};
use tequila_core::math::{vec3, Aabb, Mat4, Transform, Vec3};
use tequila_materials::openpbr::Material;
use tequila_render_core::scene::{Instance, Mesh};
use tequila_render_core::solids::{closed, normal, volume, Bounds, Solid};

/// How near two walls are for the parts to touch, as a share of the smaller
/// part's size: what two round walls of one size are apart when each has
/// facets of its own.
const NEAR: f32 = 1.0 / 4000.0;

/// The most of a part's thickness that is, so that a film on a screen is
/// still a film.
const OF_ITS_THICKNESS: f32 = 1.0 / 40.0;

/// How far a renderer's next ray starts from the surface the last one met,
/// as a share of the largest coordinate there
/// ([`tequila_core::math::offset_ray_origin_at`]): walls are put several
/// times that apart at least.
const STEP: f32 = 1.0 / 262_144.0;

/// What was worked out for the last scene, held with what it was made from
/// so that an address cannot come to mean something else.
#[derive(Debug, Default)]
pub(crate) struct TouchingCache {
    /// What each part that touches or may touch another was given.
    parts: Vec<Settled>,
}

/// A part, where the others near it are to it, and the mesh it has for them.
#[derive(Debug)]
struct Settled {
    mesh: Arc<Mesh>,
    near: f32,
    others: Vec<(Arc<Mesh>, Mat4, Way)>,
    /// What the mesh says of itself, once it was asked: nothing of one that
    /// is not closed.
    solid: Option<Option<Solidity>>,
    moved: Option<Moved>,
}

/// A mesh with some of its vertices moved.
#[derive(Clone, Debug)]
struct Moved {
    by: Arc<Vec<(u32, Vec3)>>,
    mesh: Arc<Mesh>,
}

/// How a part is kept from the one it touches.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Way {
    /// In contact with it: moved into it, and where the two face one way
    /// with the one of them that is there, `over` if that is this one.
    Into { over: bool },
    /// Resting against it, with air between.
    Off,
}

/// What a closed mesh says of itself, in its own units.
#[derive(Clone, Copy, Debug)]
struct Solidity {
    /// Whether its triangles are wound to face into it.
    inward: bool,
    /// How thick it is: of a plate its thickness, of a bottle its wall's.
    thickness: f32,
}

/// Whether light goes on inside a part wearing this.
fn has_inside(material: &Material) -> bool {
    !material.geometry_thin_walled && (material.is_transmissive() || material.subsurface_weight > 0.0)
}

/// Put the clear parts of a scene apart from what they touch. `liquids` are
/// the materials of the Liquid type. The meshes made are at the end of
/// `meshes`.
pub(crate) fn part_touching(
    meshes: &mut Vec<Arc<Mesh>>,
    instances: &mut [Instance],
    liquids: &[MaterialId],
    materials: &[Material],
    cache: &mut TouchingCache,
) {
    let before = std::mem::take(cache);
    // Every part that is there, the box round it, and its size.
    let there: Vec<(usize, &Material, Aabb, f32)> = instances
        .iter()
        .enumerate()
        .filter_map(|(index, instance)| {
            let (mesh, material) = (meshes.get(instance.mesh.index())?, materials.get(instance.material.index())?);
            let is = !instance.light_proxy && mesh.fibres.is_none() && mesh.triangle_count() > 0;
            is.then(|| (index, material, mesh.bounds().transformed(&instance.transform), size(mesh, &instance.transform)))
        })
        .collect();
    if !there.iter().any(|(_, material, ..)| material.is_transmissive()) {
        return;
    }
    // Of each part, the larger ones it may touch, and how it is to be kept
    // from them.
    let mut asked: BTreeMap<usize, Vec<(usize, Way)>> = BTreeMap::new();
    for (i, (a, clear, a_box, a_size)) in there.iter().enumerate().filter(|(_, (_, material, ..))| material.is_transmissive()) {
        for (j, (b, other, b_box, b_size)) in there.iter().enumerate() {
            // Two clear ones are met twice.
            if i == j || (other.is_transmissive() && j < i) {
                continue;
            }
            let near = NEAR * a_size.min(*b_size);
            let apart = |a: &Aabb, b: &Aabb| a.min.x - near > b.max.x || a.min.y - near > b.max.y || a.min.z - near > b.max.z;
            if apart(a_box, b_box) || apart(b_box, a_box) {
                continue;
            }
            // Of two as large, the first is the one moved.
            let larger = b_size.total_cmp(a_size).then(b.cmp(a)).is_gt();
            let ((small, its), (large, of_it)) = if larger { ((*a, *clear), (*b, *other)) } else { ((*b, *other), (*a, *clear)) };
            let liquid = [*a, *b].iter().any(|&i| liquids.contains(&instances[i].material));
            let thin = clear.geometry_thin_walled || other.geometry_thin_walled;
            let contact = !thin && (liquid || (has_inside(clear) && has_inside(other)));
            let way = if contact { Way::Into { over: its.medium_priority > of_it.medium_priority } } else { Way::Off };
            asked.entry(small).or_default().push((large, way));
        }
    }

    let settled: Vec<(usize, Settled, Option<Vec<(u32, Vec3)>>)> = asked
        .into_par_iter()
        .map(|(index, others)| {
            let (mesh, transform) = (&meshes[instances[index].mesh.index()], &instances[index].transform);
            let around = mesh.bounds().transformed(transform);
            let furthest = [around.min, around.max].iter().flat_map(|p| [p.x.abs(), p.y.abs(), p.z.abs()]).fold(0.0f32, f32::max);
            let least = 4.0 * STEP * furthest;
            let near = (NEAR * size(mesh, transform)).max(least);
            let others: Vec<(Arc<Mesh>, Mat4, Way)> = others
                .into_iter()
                .map(|(other, way)| (meshes[instances[other].mesh.index()].clone(), instances[other].transform.inverse * transform.matrix, way))
                .collect();
            let of_this = || before.parts.iter().filter(|was| Arc::ptr_eq(&was.mesh, mesh));
            // As the last scene had it, if nothing moved against anything.
            if let Some(was) = of_this().find(|was| was.holds_for(near, &others)) {
                return (index, Settled { mesh: mesh.clone(), near: was.near, others: was.others.clone(), solid: was.solid, moved: was.moved.clone() }, None);
            }
            let mut solid = of_this().find_map(|was| was.solid);
            let by = moves(mesh, transform, near, least, &others, &mut solid);
            (index, Settled { mesh: mesh.clone(), near, others, solid, moved: None }, by)
        })
        .collect();

    // One mesh for all that are moved alike: screws of one kind against one
    // pane, and a glass pushed over its table, which touches it as it did.
    let mut given: Vec<(Moved, Arc<Mesh>, MeshId)> = Vec::new();
    for (index, mut settled, by) in settled {
        if let Some(by) = by {
            let of_this = given.iter().filter(|(_, of, _)| Arc::ptr_eq(of, &settled.mesh)).map(|(moved, ..)| moved);
            let last = before.parts.iter().filter(|was| Arc::ptr_eq(&was.mesh, &settled.mesh)).filter_map(|was| was.moved.as_ref());
            let same = of_this.chain(last).find(|moved| alike(&moved.by, &by)).cloned();
            settled.moved = Some(same.unwrap_or_else(|| Moved { mesh: Arc::new(with_moved(&settled.mesh, &by)), by: Arc::new(by) }));
        }
        if let Some(moved) = &settled.moved {
            let known = given.iter().find(|(other, ..)| Arc::ptr_eq(&other.mesh, &moved.mesh)).map(|(.., id)| *id);
            instances[index].mesh = known.unwrap_or_else(|| {
                let id = MeshId(meshes.len() as u32);
                meshes.push(moved.mesh.clone());
                given.push((moved.clone(), settled.mesh.clone(), id));
                id
            });
        }
        cache.parts.push(settled);
    }
}

impl Settled {
    /// Whether this is what the mesh would be given among `others` again:
    /// the same parts, no further from where they were to it than rounding
    /// has it when all of them are carried off together.
    fn holds_for(&self, near: f32, others: &[(Arc<Mesh>, Mat4, Way)]) -> bool {
        let bounds = self.mesh.bounds();
        (self.near - near).abs() <= 1e-3 * near
            && self.others.len() == others.len()
            && self.others.iter().zip(others).all(|((mesh, was, way), (other, is, now))| {
                // In the other part's units, along each of its axes.
                let unit = [Vec3::X, Vec3::Y, Vec3::Z].iter().map(|v| is.transform_vector(*v).length()).fold(0.0f32, f32::max);
                let within = 0.1 * NEAR * bounds.diagonal().length() * unit;
                Arc::ptr_eq(mesh, other) && way == now && (0..8).all(|corner| {
                    let p = corner_of(&bounds, corner);
                    (was.transform_point(p) - is.transform_point(p)).length() <= within
                })
            })
    }
}

/// How large a part is in the world, however it is turned.
fn size(mesh: &Mesh, transform: &Transform) -> f32 {
    let across = mesh.bounds().diagonal();
    vec3(transform.vector(Vec3::X).length() * across.x, transform.vector(Vec3::Y).length() * across.y, transform.vector(Vec3::Z).length() * across.z).length()
}

fn corner_of(bounds: &Aabb, corner: usize) -> Vec3 {
    let pick = |bit: usize, low: f32, high: f32| if corner & bit == 0 { low } else { high };
    vec3(pick(1, bounds.min.x, bounds.max.x), pick(2, bounds.min.y, bounds.max.y), pick(4, bounds.min.z, bounds.max.z))
}

/// Whether two lists move the same vertices as far.
fn alike(a: &[(u32, Vec3)], b: &[(u32, Vec3)]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|((i, p), (j, q))| i == j && (*p - *q).length() <= 0.05 * p.length())
}

fn with_moved(mesh: &Mesh, by: &[(u32, Vec3)]) -> Mesh {
    let mut positions = mesh.positions.clone();
    for (vertex, by) in by {
        positions[*vertex as usize] += *by;
    }
    mesh.with_positions(positions)
}

/// What a mesh says of itself if it is closed.
fn solidity(mesh: &Mesh) -> Option<Solidity> {
    let triangles: Vec<[Vec3; 3]> = triangles(mesh).map(|(_, t)| t).collect();
    if !closed(&triangles) {
        return None;
    }
    let area: f64 = triangles.iter().map(|t| 0.5 * f64::from(normal(t).length())).sum();
    let volume = volume(&triangles);
    (area > 0.0 && volume != 0.0).then(|| Solidity { inward: volume < 0.0, thickness: (2.0 * volume.abs() / area) as f32 })
}

/// A mesh's triangles and their vertices, those that are none left out.
fn triangles(mesh: &Mesh) -> impl Iterator<Item = ([u32; 3], [Vec3; 3])> + '_ {
    mesh.indices.chunks_exact(3).filter_map(|t| {
        let at = |i: u32| mesh.positions.get(i as usize).copied();
        Some(([t[0], t[1], t[2]], [at(t[0])?, at(t[1])?, at(t[2])?]))
    })
}

/// The triangles of `mesh`, placed by `matrix`, whose boxes meet `around`.
fn placed(mesh: &Mesh, matrix: &Mat4, around: &Bounds) -> Vec<([u32; 3], [Vec3; 3])> {
    const RUN: usize = 3 * 16_384;
    // The same box as the mesh has its vertices, or one round that: most are
    // out of reach, and are not placed to find it out.
    let reach = match matrix.inverse() {
        Some(inverse) => {
            let whole = Aabb { min: around.lo, max: around.hi };
            let reach = Bounds::of((0..8).map(|corner| inverse.transform_point(corner_of(&whole, corner))));
            reach.grown(1e-5 * (reach.hi - reach.lo).length())
        }
        None => return Vec::new(),
    };
    mesh.indices
        .par_chunks(RUN)
        .flat_map_iter(|run| {
            run.chunks_exact(3).filter_map(|t| {
                let at = |i: u32| mesh.positions.get(i as usize).copied();
                let drawn = [at(t[0])?, at(t[1])?, at(t[2])?];
                if !Bounds::of(drawn).overlaps(&reach) {
                    return None;
                }
                let corners = drawn.map(|p| matrix.transform_point(p));
                Bounds::of(corners).overlaps(around).then_some(([t[0], t[1], t[2]], corners))
            })
        })
        .collect()
}

/// How far each vertex of `mesh` is to be moved, in its own units, for its
/// walls to be apart from those of `others`, no further than `near` from
/// them: nothing if none touch. By `least` at the least, and `solid` is
/// what the mesh says of itself, asked if it was not.
///
/// Worked out with the part turned and sized as in the world and about its
/// own middle, so that where the whole stands rounds nothing off.
fn moves(
    mesh: &Mesh,
    transform: &Transform,
    near: f32,
    least: f32,
    others: &[(Arc<Mesh>, Mat4, Way)],
    solid: &mut Option<Option<Solidity>>,
) -> Option<Vec<(u32, Vec3)>> {
    let bounds = mesh.bounds();
    let middle = transform.point((bounds.min + bounds.max) * 0.5);
    let own = Mat4::translation(Vec3::ZERO - middle) * transform.matrix;
    let around = Bounds::of((0..8).map(|corner| own.transform_point(corner_of(&bounds, corner))));

    // Each of the part's triangles on a wall of another's, whether the two
    // face each other, and how the part is to be kept from it.
    type Found = ([u32; 3], [Vec3; 3], bool, Way);
    let walls: Vec<(Solid, Bounds, Way)> = others
        .iter()
        .filter_map(|(other, to_other, way)| {
            let from_other = own * to_other.inverse()?;
            let walls: Vec<[Vec3; 3]> = placed(other, &from_other, &around.grown(near)).into_iter().map(|(_, t)| t).collect();
            let meets = Bounds::of(walls.iter().flatten().copied()).grown(near);
            (!walls.is_empty()).then(|| (Solid::new(walls), meets, *way))
        })
        .collect();
    let find = |near: f32| -> Vec<Found> {
        walls
            .iter()
            .flat_map(|(solid, meets, way)| {
                placed(mesh, &own, meets)
                    .into_par_iter()
                    .filter_map(|(corners, t)| {
                        let (with, against) = solid.walls_on(&t, near);
                        (with || against).then_some((corners, t, against, *way))
                    })
                    .collect::<Vec<Found>>()
            })
            .collect()
    };
    let mut found = find(near);
    if found.is_empty() {
        return None;
    }
    let solid = (*solid.get_or_insert_with(|| solidity(mesh)))?;
    // A film is moved by less than it is thick.
    let thin = (OF_ITS_THICKNESS * solid.thickness / transform.inv_length_scale()).max(least);
    let near = near.min(thin);
    if near == thin {
        found = find(near);
    }
    if found.is_empty() {
        return None;
    }

    // By the place a vertex is at: a hard edge has several there, and all of
    // them are moved as one.
    let place = |p: Vec3| [p.x + 0.0, p.y + 0.0, p.z + 0.0].map(f32::to_bits);
    let mut ways: HashMap<[u32; 3], Vec3> = HashMap::new();
    // Mirrored, a part's triangles are wound the other way.
    let [x, y, z] = [Vec3::X, Vec3::Y, Vec3::Z].map(|v| transform.vector(v));
    let inward = solid.inward != (x.cross(y).dot(z) < 0.0);
    for (corners, t, against, way) in found {
        let Some(n) = normal(&t).try_normalize() else { continue };
        let out = if inward { Vec3::ZERO - n } else { n };
        // Two walls that face each other, and two that face one way.
        let by = match way {
            Way::Into { over } => if against || over { out } else { Vec3::ZERO - out },
            Way::Off => if against { Vec3::ZERO - out } else { out },
        };
        for corner in corners {
            *ways.entry(place(mesh.positions[corner as usize])).or_insert(Vec3::ZERO) += by;
        }
    }
    let by: Vec<(u32, Vec3)> = mesh
        .positions
        .par_iter()
        .enumerate()
        .filter_map(|(v, p)| {
            let way = ways.get(&place(*p))?.try_normalize()?;
            Some((v as u32, transform.inv_vector(way * (2.0 * near))))
        })
        .collect();
    (!by.is_empty()).then_some(by)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tequila_core::ids::InstanceId;
    use tequila_materials::material_type::MaterialType;

    /// A box, or with `wall` a box of that thickness round nothing. Its
    /// faces have vertices of their own, as an exporter's hard edges do.
    fn block(low: Vec3, high: Vec3, wall: Option<f32>) -> Arc<Mesh> {
        let mut positions = Vec::new();
        let mut add = |low: Vec3, high: Vec3, inward: bool| {
            let at = |i: u32| vec3(if i & 1 == 0 { low.x } else { high.x }, if i & 2 == 0 { low.y } else { high.y }, if i & 4 == 0 { low.z } else { high.z });
            for [a, b, c, d] in [[0, 2, 3, 1], [4, 5, 7, 6], [0, 1, 5, 4], [2, 6, 7, 3], [0, 4, 6, 2], [1, 3, 7, 5]] {
                for [a, b, c] in [[a, b, c], [a, c, d]] {
                    positions.extend(if inward { [at(a), at(c), at(b)] } else { [at(a), at(b), at(c)] });
                }
            }
        };
        add(low, high, false);
        if let Some(wall) = wall {
            add(low + Vec3::splat(wall), high - Vec3::splat(wall), true);
        }
        let count = positions.len() as u32;
        Arc::new(Mesh::new(positions, (0..count).collect()))
    }

    fn glass() -> Material {
        MaterialType::GlassSolid.defaults()
    }
    fn liquid() -> Material {
        MaterialType::Liquid.defaults()
    }
    fn plastic() -> Material {
        MaterialType::Plastic.defaults()
    }

    /// A scene of parts, as the renderers' is made: again and again, with
    /// what the last left kept.
    struct Scene {
        meshes: Vec<Arc<Mesh>>,
        materials: Vec<Material>,
        places: Vec<Transform>,
        cache: TouchingCache,
    }

    impl Scene {
        fn of(parts: &[(Arc<Mesh>, Material)]) -> Scene {
            let (meshes, materials): (Vec<_>, Vec<_>) = parts.iter().cloned().unzip();
            Scene { places: vec![Transform::IDENTITY; meshes.len()], meshes, materials, cache: TouchingCache::default() }
        }

        /// The mesh each part comes out with.
        fn made(&mut self) -> Vec<Arc<Mesh>> {
            let mut meshes = self.meshes.clone();
            let mut instances: Vec<Instance> = (0..meshes.len())
                .map(|i| Instance::new(InstanceId(i as u32), MeshId(i as u32), MaterialId(i as u32)).with_transform(self.places[i]))
                .collect();
            let usual = MaterialType::Liquid.defaults().medium_priority;
            let liquids: Vec<MaterialId> = (0..self.materials.len()).filter(|&i| self.materials[i].medium_priority == usual).map(|i| MaterialId(i as u32)).collect();
            part_touching(&mut meshes, &mut instances, &liquids, &self.materials, &mut self.cache);
            instances.iter().map(|i| meshes[i.mesh.index()].clone()).collect()
        }

        fn untouched(&mut self) -> bool {
            let made = self.made();
            made.iter().zip(&self.meshes).all(|(a, b)| Arc::ptr_eq(a, b))
        }
    }

    /// A glass 60 mm across and 80 high with 3 mm walls, all but its lid
    /// there, and what fills it to 50 mm, drawn `into` its walls.
    fn jar() -> Arc<Mesh> {
        block(vec3(-0.03, 0.0, -0.03), vec3(0.03, 0.08, 0.03), Some(0.003))
    }
    fn filling(into: f32) -> Arc<Mesh> {
        block(vec3(-0.027 - into, 0.003 - into, -0.027 - into), vec3(0.027 + into, 0.05, 0.027 + into), None)
    }

    /// How far out of `was` each side of `is` is: left, right, bottom, top,
    /// back, front.
    fn out(is: &Mesh, was: &Mesh) -> [f32; 6] {
        let (a, b) = (is.bounds(), was.bounds());
        [b.min.x - a.min.x, a.max.x - b.max.x, b.min.y - a.min.y, a.max.y - b.max.y, b.min.z - a.min.z, a.max.z - b.max.z]
    }

    const NEARLY: f32 = 1e-8;

    /// A drink drawn exactly against its glass goes a hair into it, all but
    /// its surface, and its glass stays.
    #[test]
    fn a_drink_goes_into_the_glass_it_touches() {
        let mut scene = Scene::of(&[(jar(), glass()), (filling(0.0), liquid())]);
        let made = scene.made();
        assert!(Arc::ptr_eq(&made[0], &scene.meshes[0]), "the glass moved");
        let by = out(&made[1], &scene.meshes[1]);
        for side in [0, 1, 2, 4, 5] {
            assert!((1e-5..6e-5).contains(&by[side]), "side {side} went {} into the glass", by[side]);
        }
        assert!(by[3].abs() < NEARLY, "the surface rose by {}", by[3]);
        assert!(solidity(&made[1]).is_some(), "the drink came open");
    }

    /// Anything hard is a hair off what it touches: a glass off its table, a
    /// block of plastic off the glass round it. Plastic against plastic is
    /// left alone: nothing shines through either.
    #[test]
    fn what_is_hard_rests_against_what_it_touches() {
        let table = || (block(vec3(-0.2, -0.02, -0.2), vec3(0.2, 0.0, 0.2), None), plastic());
        let mut scene = Scene::of(&[(jar(), glass()), table()]);
        let made = scene.made();
        assert!(Arc::ptr_eq(&made[1], &scene.meshes[1]), "the table moved");
        let by = out(&made[0], &scene.meshes[0]);
        assert!((-6e-5..-1e-5).contains(&by[2]), "the glass's foot went {} out", by[2]);
        assert!([0, 1, 3, 4, 5].iter().all(|&side| by[side].abs() < NEARLY), "{by:?}");

        let mut scene = Scene::of(&[(jar(), glass()), (filling(0.0), plastic())]);
        let made = scene.made();
        let by = out(&made[1], &scene.meshes[1]);
        assert!(Arc::ptr_eq(&made[0], &scene.meshes[0]));
        assert!([0, 1, 2, 4, 5].iter().all(|&side| (-6e-5..-1e-5).contains(&by[side])) && by[3].abs() < NEARLY, "the plastic went {by:?} out");
        assert!(Scene::of(&[(jar(), plastic()), (filling(0.0), plastic())]).untouched());
    }

    /// A liquid is in contact with what holds it, clear or not; but in a
    /// thin wall, which is a skin and has no inside, it is a hair off it.
    #[test]
    fn a_liquid_is_in_contact_with_what_holds_it() {
        let side = |mug: Material| {
            let mut scene = Scene::of(&[(jar(), mug), (filling(0.0), liquid())]);
            out(&scene.made()[1], &scene.meshes[1])[0]
        };
        assert!(side(plastic()) > 1e-5);
        assert!(side(Material { geometry_thin_walled: true, ..glass() }) < -1e-5);
        // Wax, which light only scatters in, is poured too.
        let mut candle = Scene::of(&[(jar(), glass()), (filling(0.0), MaterialType::Translucent.defaults())]);
        assert!(out(&candle.made()[1], &candle.meshes[1])[0] > 1e-5);
    }

    /// Parts that do not touch are left as they are, the same mesh: drawn
    /// into each other, apart, through each other, beside each other at an
    /// edge.
    #[test]
    fn parts_that_do_not_touch_are_left_alone() {
        for into in [0.0003, -0.0003] {
            assert!(Scene::of(&[(jar(), glass()), (filling(into), liquid())]).untouched(), "drawn {into} into the glass");
        }
        let rod = block(vec3(-0.002, 0.01, -0.002), vec3(0.002, 0.12, 0.002), None);
        assert!(Scene::of(&[(filling(0.0), liquid()), (rod, glass())]).untouched(), "a rod through the surface");
        let cube = |x: f32, y: f32| block(vec3(x, y, 0.0), vec3(x + 0.05, y + 0.05, 0.05), None);
        assert!(Scene::of(&[(cube(0.0, 0.0), glass()), (cube(0.05, 0.05), glass())]).untouched(), "two that share an edge");
        assert!(!Scene::of(&[(cube(0.0, 0.0), glass()), (cube(0.05, 0.01), glass())]).untouched(), "two that share part of a face");
    }

    /// Two bars laid across each other touch in the middle of both, where
    /// neither has a vertex.
    #[test]
    fn faces_touch_wherever_their_vertices_are() {
        let along_x = block(vec3(-0.1, 0.0, -0.01), vec3(0.1, 0.01, 0.01), None);
        let along_z = block(vec3(-0.01, 0.01, -0.09), vec3(0.01, 0.02, 0.09), None);
        let mut scene = Scene::of(&[(along_x, plastic()), (along_z, glass())]);
        let made = scene.made();
        assert!(Arc::ptr_eq(&made[0], &scene.meshes[0]));
        assert!(out(&made[1], &scene.meshes[1])[2] < -1e-5, "the glass bar is on the other still");
    }

    /// The same scene gives the same meshes, and so do one carried off whole
    /// and a glass pushed over its table: a renderer moves its parts and
    /// builds nothing again. Lifted, a glass is as it was drawn.
    #[test]
    fn a_scene_made_again_has_the_same_meshes() {
        let table = block(vec3(-0.4, -0.02, -0.4), vec3(0.4, 0.0, 0.4), None);
        let mut scene = Scene::of(&[(jar(), glass()), (filling(0.0), liquid()), (table, plastic())]);
        let first = scene.made();
        let same = |now: &[Arc<Mesh>]| now.iter().zip(&first).all(|(a, b)| Arc::ptr_eq(a, b));
        assert!(same(&scene.made()), "made again");
        let step = Transform::from_matrix(Mat4::translation(vec3(0.013, 0.002, -0.007)) * Mat4::rotation(vec3(0.3, 0.8, 0.1).normalize(), 0.11)).unwrap();
        for number in 0..40 {
            scene.places = scene.places.iter().map(|at| Transform::from_matrix(step.matrix * at.matrix).unwrap()).collect();
            assert!(same(&scene.made()), "carried off whole, step {number}");
        }
        scene.places = vec![Transform::IDENTITY; 3];
        for number in 1..20 {
            let along = Transform::from_matrix(Mat4::translation(vec3(0.01 * number as f32, 0.0, 0.003)) * Mat4::rotation(Vec3::Y, 0.1 * number as f32)).unwrap();
            (scene.places[0], scene.places[1]) = (along, along);
            assert!(same(&scene.made()), "pushed over the table, step {number}");
        }
        (scene.places[0], scene.places[1]) = (Transform::translation(vec3(0.0, 0.01, 0.0)), Transform::translation(vec3(0.0, 0.01, 0.0)));
        let lifted = scene.made();
        assert!(Arc::ptr_eq(&lifted[0], &scene.meshes[0]) && Arc::ptr_eq(&lifted[1], &first[1]), "lifted off the table");
    }

    /// What two parts of a million triangles each cost that touch all over,
    /// and a clear cover close round a hundred parts: as the scene is first
    /// made, made again, and with a part dragged. Run with
    /// `cargo test --release -p tequila-scene --lib what_touching_costs -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement"]
    fn what_touching_costs() {
        let sphere = |radius: f32, fine: usize| Arc::new(crate::demo::uv_sphere(radius, 2 * fine, fine));
        let hollow = |outer: f32, inner: &Mesh, fine: usize| {
            let outside = sphere(outer, fine);
            let first = outside.positions.len() as u32;
            let positions = outside.positions.iter().chain(&inner.positions).copied().collect();
            let inside = inner.indices.chunks_exact(3).flat_map(|t| [first + t[0], first + t[2], first + t[1]]);
            Arc::new(Mesh::new(positions, outside.indices.iter().copied().chain(inside).collect()))
        };
        let ball = sphere(0.05, 500);
        let filled = Scene::of(&[(hollow(0.055, &ball, 500), glass()), (ball, liquid())]);
        let mut parts = vec![(hollow(0.5, &sphere(0.49, 500), 500), glass())];
        parts.extend((0..100).map(|_| (sphere(0.02, 100), plastic())));
        let mut cover = Scene::of(&parts);
        for i in 0..100 {
            cover.places[i + 1] = Transform::translation(vec3((i % 10) as f32 * 0.05 - 0.22, (i / 10) as f32 * 0.05 - 0.22, 0.0));
        }
        for (name, mut scene) in [("a ball in its shell", filled), ("a hundred parts under a cover", cover)] {
            let mut timed = |scene: &mut Scene| {
                let start = std::time::Instant::now();
                scene.made();
                start.elapsed().as_secs_f64() * 1e3
            };
            let (first, again) = (timed(&mut scene), timed(&mut scene));
            let dragged: Vec<f64> = (1..6)
                .map(|step| {
                    scene.places[1] = Transform::translation(vec3(0.0, 0.001 * step as f32, 0.0));
                    timed(&mut scene)
                })
                .collect();
            println!("{name}: first {first:.1} ms, again {again:.2} ms, dragged {dragged:.1?} ms");
        }
    }

    /// Parts moved alike are given one mesh between them.
    #[test]
    fn a_shelf_of_one_bottle_has_one_mesh() {
        let shelf = block(vec3(-1.0, -0.02, -0.2), vec3(1.0, 0.0, 0.2), None);
        let bottle = jar();
        let mut parts = vec![(shelf, plastic())];
        parts.extend((0..6).map(|_| (bottle.clone(), glass())));
        let mut scene = Scene::of(&parts);
        for i in 1..7 {
            scene.places[i] = Transform::translation(vec3(-0.8 + 0.25 * i as f32, 0.0, 0.0));
        }
        let made = scene.made();
        assert!(!Arc::ptr_eq(&made[1], &bottle));
        assert!(made[1..].iter().all(|mesh| Arc::ptr_eq(mesh, &made[1])));
    }

    /// Wherever the parts stand, turned, sized, mirrored or wound inside
    /// out, the drink goes into its glass and not out of it.
    #[test]
    fn which_way_is_out_is_the_parts_own() {
        let flipped = |mesh: &Mesh| Arc::new(Mesh::new(mesh.positions.clone(), mesh.indices.chunks_exact(3).flat_map(|t| [t[0], t[2], t[1]]).collect()));
        let places = [
            Mat4::translation(vec3(1.5, 0.4, -0.7)) * Mat4::rotation(vec3(0.3, 0.8, 0.1).normalize(), 0.8),
            Mat4::scale(Vec3::splat(4.0)),
            Mat4::scale(vec3(-1.0, 1.0, 1.0)),
        ];
        for (place, drink) in places.iter().flat_map(|m| [(m, filling(0.0)), (m, flipped(&filling(0.0)))]) {
            let mut scene = Scene::of(&[(jar(), glass()), (drink, liquid())]);
            scene.places = vec![Transform::from_matrix(*place).unwrap(); 2];
            let by = out(&scene.made()[1], &scene.meshes[1]);
            assert!([0, 1, 2, 4, 5].iter().all(|&side| (1e-5..6e-5).contains(&by[side])) && by[3].abs() < NEARLY, "{by:?} under {place:?}");
        }
    }

    /// A film a tenth of a millimetre thick between two others keeps its
    /// thickness all but, and what is no solid is let be.
    #[test]
    fn a_film_stays_a_film() {
        let sheet = |low: f32, high: f32| block(vec3(-0.08, low, -0.05), vec3(0.08, high, 0.05), None);
        let wide = |low: f32, high: f32| block(vec3(-0.1, low, -0.06), vec3(0.1, high, 0.06), None);
        let mut scene = Scene::of(&[(wide(-0.01, 0.0), plastic()), (sheet(0.0, 0.0001), glass()), (wide(0.0001, 0.01), plastic())]);
        let film = scene.made()[1].bounds();
        let thick = film.max.y - film.min.y;
        assert!((0.00008..0.0000999).contains(&thick), "the film is {thick} thick");
        let mut skin = (*sheet(0.0, 0.0001)).clone();
        skin.indices.truncate(6);
        assert!(Scene::of(&[(wide(-0.01, 0.0), plastic()), (Arc::new(skin), glass())]).untouched());
    }
}
