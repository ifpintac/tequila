//! What stands in a liquid pushes it aside: a straw in a drink, an ice cube,
//! a perfume's dip tube.
//!
//! Where two clear parts overlap, the one of the higher Priority is there
//! (`docs/01` §6.1), and a liquid has 1 where everything else has 0: it is
//! modelled a little into its glass, and fills it. By that rule alone a
//! straw was there down to the liquid's surface and no further. Below it the
//! straw lost to the liquid all round it, and a part that loses everywhere
//! has no surface at all: perfume with no tube in it, a drink with no ice.
//!
//! So a part left at 0 that meets a liquid left at 1 is one of two things. A
//! glass, a bottle, a block with the liquid drawn inside it goes round the
//! liquid, and the liquid fills it, as before. Anything else stands in the
//! liquid, and is there. Which it is is told by their boxes: a container's
//! holds the liquid's. Not by size, since the one large cube in a whisky is
//! more than the whisky.
//!
//! What stands in a liquid goes just over it, and under whatever somebody
//! gave a higher Priority. A Priority somebody chose is never changed, the
//! liquid's included. It is worked out as the renderers' scene is made, so
//! every renderer has the same answer and none of them knows of it. A scene
//! with no liquid in it is untouched.

use std::collections::BTreeMap;
use std::sync::Arc;
use tequila_core::ids::MaterialId;
use tequila_core::math::{Aabb, Vec3};
use tequila_materials::graph::CompiledGraph;
use tequila_materials::material_type::MaterialType;
use tequila_materials::openpbr::Material;
use tequila_render_core::scene::{joined_pieces, Instance, Mesh};

/// The Priority of what stands in a liquid: over a liquid's own 1, and under
/// the 2 that is the least anybody can have put above it.
pub(crate) const IN_A_LIQUID: f32 = 1.5;

/// How far a liquid may stand over the top of its container and still be in
/// it, as a share of its own height: a drink filled to a dome over the rim.
/// On the other sides a container has walls.
const OVER_THE_RIM: f32 = 0.05;

/// What was worked out for the last scene, held with what it was made from
/// so that an address cannot come to mean something else: meshes' open
/// edges, and programs under the other Priority. A scene whose parts have
/// only moved is given the same programs again.
#[derive(Debug, Default)]
pub(crate) struct MediaCache {
    open: BTreeMap<usize, (Arc<Mesh>, Arc<Vec<(Vec3, Vec3)>>)>,
    programs: BTreeMap<usize, (Arc<CompiledGraph>, Arc<CompiledGraph>)>,
}

/// A material worn by parts of which only some stand in a liquid: its copy
/// for those, and what the copy is of.
pub(crate) struct Copied {
    pub copy: MaterialId,
    pub of: MaterialId,
}

/// Whether light goes on inside a part wearing this, through it or
/// scattered in it, so that what the part is made of can be in another's
/// way.
fn has_inside(material: &Material) -> bool {
    !material.geometry_thin_walled && (material.is_transmissive() || material.subsurface_weight > 0.0)
}

fn overlap(a: &Aabb, b: &Aabb) -> bool {
    a.min.x < b.max.x && b.min.x < a.max.x && a.min.y < b.max.y && b.min.y < a.max.y && a.min.z < b.max.z && b.min.z < a.max.z
}

/// The box round both.
fn both(a: &Aabb, b: &Aabb) -> Aabb {
    Aabb { min: a.min.min(b.min), max: a.max.max(b.max) }
}

/// Whether what fills `outer` has the liquid of `liquid` inside it.
fn holds(outer: &Aabb, liquid: &Aabb) -> bool {
    // Drawn flush with it, but for the last digits.
    let flush = (liquid.max - liquid.min) * 1e-4;
    let (low, mut high) = (liquid.min + flush, liquid.max - flush);
    high.y -= (liquid.max.y - liquid.min.y) * OVER_THE_RIM;
    outer.min.x <= low.x && outer.min.y <= low.y && outer.min.z <= low.z && outer.max.x >= high.x && outer.max.y >= high.y && outer.max.z >= high.z
}

/// Put the parts that stand in a liquid over it. `liquids` are the materials
/// of the Liquid type. The copies of materials it needed are at the end of
/// `materials` and `programs`, and returned.
pub(crate) fn displace_liquids(
    meshes: &[Arc<Mesh>],
    instances: &mut [Instance],
    liquids: &[MaterialId],
    materials: &mut Vec<Material>,
    programs: &mut Vec<Option<Arc<CompiledGraph>>>,
    cache: &mut MediaCache,
) -> Vec<Copied> {
    let before = std::mem::take(cache);
    let usual = MaterialType::Liquid.defaults().medium_priority;
    let liquids: Vec<MaterialId> =
        liquids.iter().copied().filter(|id| materials.get(id.index()).is_some_and(|m| has_inside(m) && m.medium_priority == usual)).collect();
    // Nearly every scene ends here: nothing in it is a liquid.
    if liquids.is_empty() {
        return Vec::new();
    }

    // The liquids' boxes, and those of the parts left at 0.
    let mut pools: Vec<Aabb> = Vec::new();
    let mut parts: Vec<Option<Aabb>> = vec![None; instances.len()];
    let mut pieces = vec![None; instances.len()];
    for (index, instance) in instances.iter().enumerate() {
        if instance.light_proxy || instance.shadow_catcher.is_some() {
            continue;
        }
        let (Some(mesh), Some(material)) = (meshes.get(instance.mesh.index()), materials.get(instance.material.index())) else {
            continue;
        };
        if mesh.fibres.is_some() || !has_inside(material) {
            continue;
        }
        let bounds = mesh.bounds().transformed(&instance.transform);
        if liquids.contains(&instance.material) {
            pools.push(bounds);
        } else if material.medium_priority == 0.0 {
            let address = Arc::as_ptr(mesh) as usize;
            let open = match before.open.get(&address) {
                Some((source, open)) if Arc::ptr_eq(source, mesh) => open.clone(),
                _ => Arc::new(mesh.open_edges()),
            };
            cache.open.insert(address, (mesh.clone(), open.clone()));
            parts[index] = Some(bounds);
            pieces[index] = Some((instance.transform, open));
        }
    }

    // A glass in two pieces goes round its liquid as one.
    let everything = pools.iter().chain(parts.iter().flatten()).fold(Aabb::EMPTY, |all, b| both(&all, b));
    let solids = joined_pieces(&pieces, everything.diagonal().length()).unwrap_or_else(|| (0..instances.len()).collect());
    let mut boxes: BTreeMap<usize, Aabb> = BTreeMap::new();
    for (solid, bounds) in solids.iter().zip(&parts) {
        if let Some(bounds) = bounds {
            let whole = boxes.entry(*solid).or_insert(Aabb::EMPTY);
            *whole = both(whole, bounds);
        }
    }
    let stands: Vec<bool> = solids
        .iter()
        .zip(&parts)
        .map(|(solid, part)| part.is_some() && pools.iter().any(|pool| overlap(&boxes[solid], pool) && !holds(&boxes[solid], pool)))
        .collect();

    // The material itself where all that wear it stand in a liquid, and a
    // copy where some do.
    let mut copies: Vec<Copied> = Vec::new();
    for material in 0..materials.len() {
        let worn = |stood: bool| instances.iter().zip(&stands).any(|(i, stands)| i.material.index() == material && *stands == stood);
        if !worn(true) {
            continue;
        }
        let over = Material { medium_priority: IN_A_LIQUID, ..materials[material].clone() };
        let program = programs.get(material).cloned().flatten().map(|program| {
            // The parameters a program leaves alone are its own copy.
            let address = Arc::as_ptr(&program) as usize;
            let made = match before.programs.get(&address) {
                Some((source, made)) if Arc::ptr_eq(source, &program) => made.clone(),
                _ => {
                    let mut made = (*program).clone();
                    made.constants.medium_priority = IN_A_LIQUID;
                    Arc::new(made)
                }
            };
            cache.programs.insert(address, (program, made.clone()));
            made
        });
        if worn(false) {
            copies.push(Copied { copy: MaterialId(materials.len() as u32), of: MaterialId(material as u32) });
            materials.push(over);
            programs.push(program);
        } else {
            materials[material] = over;
            programs[material] = program;
        }
    }
    for (instance, stands) in instances.iter_mut().zip(&stands) {
        if let Some(copied) = copies.iter().find(|c| *stands && c.of == instance.material) {
            instance.material = copied.copy;
        }
    }
    copies
}

#[cfg(test)]
mod tests {
    use super::*;
    use tequila_core::ids::{InstanceId, MeshId};
    use tequila_core::math::{vec3, Mat4, Transform};

    /// A box, or with `wall` a box of that thickness round nothing.
    fn block(low: Vec3, high: Vec3, wall: Option<f32>) -> Arc<Mesh> {
        let mut positions = Vec::new();
        let mut indices = Vec::new();
        let mut add = |low: Vec3, high: Vec3, inward: bool| {
            let first = positions.len() as u32;
            for i in 0..8 {
                positions.push(vec3(
                    if i & 1 == 0 { low.x } else { high.x },
                    if i & 2 == 0 { low.y } else { high.y },
                    if i & 4 == 0 { low.z } else { high.z },
                ));
            }
            for [a, b, c, d] in [[0, 2, 3, 1], [4, 5, 7, 6], [0, 1, 5, 4], [2, 6, 7, 3], [0, 4, 6, 2], [1, 3, 7, 5]] {
                for t in [[a, b, c], [a, c, d]] {
                    let t = if inward { [t[0], t[2], t[1]] } else { t };
                    indices.extend(t.map(|i: u32| first + i));
                }
            }
        };
        add(low, high, false);
        if let Some(wall) = wall {
            add(low + Vec3::splat(wall), high - Vec3::splat(wall), true);
        }
        Arc::new(Mesh::new(positions, indices))
    }

    fn cube(size: f32, at: Vec3) -> Arc<Mesh> {
        block(at - Vec3::splat(size / 2.0), at + Vec3::splat(size / 2.0), None)
    }

    fn glass() -> Material {
        MaterialType::GlassSolid.defaults()
    }

    fn liquid() -> Material {
        MaterialType::Liquid.defaults()
    }

    /// Each part's Priority once the liquids are displaced; material 0 is
    /// the liquid.
    fn priorities(parts: &[(Arc<Mesh>, usize)], materials: &mut Vec<Material>) -> Vec<f32> {
        let meshes: Vec<_> = parts.iter().map(|(mesh, _)| mesh.clone()).collect();
        let mut instances: Vec<_> = parts
            .iter()
            .enumerate()
            .map(|(i, (_, material))| Instance::new(InstanceId(i as u32), MeshId(i as u32), MaterialId(*material as u32)))
            .collect();
        let mut programs = vec![None; materials.len()];
        displace_liquids(&meshes, &mut instances, &[MaterialId(0)], materials, &mut programs, &mut MediaCache::default());
        assert_eq!(programs.len(), materials.len());
        instances.iter().map(|i| materials[i.material.index()].medium_priority).collect()
    }

    /// A straw through a drink's surface is there, an ice cube in it, and
    /// one larger than what is left of the drink round it.
    #[test]
    fn what_stands_in_a_liquid_goes_over_it() {
        let drink = || (cube(2.0, Vec3::ZERO), 0);
        let straw = (block(vec3(-0.1, -0.9, -0.1), vec3(0.1, 4.0, 0.1), None), 1);
        let ice = (cube(0.6, vec3(0.6, 0.6, 0.6)), 2);
        assert_eq!(priorities(&[drink(), straw, ice], &mut vec![liquid(), glass(), glass()]), [1.0, IN_A_LIQUID, IN_A_LIQUID]);
        let boulder = (block(vec3(-0.9, -0.9, -0.9), vec3(0.9, 6.0, 0.9), None), 1);
        assert_eq!(priorities(&[drink(), boulder], &mut vec![liquid(), glass()]), [1.0, IN_A_LIQUID]);
        // Wax and ice that only scatter light have an inside too.
        let milky = MaterialType::Translucent.defaults();
        assert_eq!(priorities(&[drink(), (cube(0.3, Vec3::ZERO), 1)], &mut vec![liquid(), milky]), [1.0, IN_A_LIQUID]);
    }

    /// What goes round the liquid is filled by it as it was: a thin glass, a
    /// thick bottle, a block with the liquid drawn inside it, a glass in two
    /// pieces, and one filled over its rim.
    #[test]
    fn a_container_is_filled_as_it_was() {
        let drink = || (cube(2.0, Vec3::ZERO), 0);
        for wall in [Some(0.02), Some(0.6), None] {
            let glassware = (block(Vec3::splat(-1.01), Vec3::splat(1.01), wall), 1);
            assert_eq!(priorities(&[drink(), glassware], &mut vec![liquid(), glass()]), [1.0, 0.0], "walls of {wall:?}");
        }
        let whole = block(Vec3::splat(-1.01), Vec3::splat(1.01), Some(0.02));
        let half = |from: usize, to: usize| Arc::new(Mesh::new(whole.positions.clone(), whole.indices[from..to].to_vec()));
        let middle = whole.indices.len() / 4;
        let halves = [drink(), (half(0, middle), 1), (half(middle, whole.indices.len()), 2)];
        assert_eq!(priorities(&halves, &mut vec![liquid(), glass(), glass()]), [1.0, 0.0, 0.0], "a glass in two pieces");
        let brim = (block(vec3(-1.01, -1.01, -1.01), vec3(1.01, 0.95, 1.01), Some(0.02)), 1);
        assert_eq!(priorities(&[drink(), brim], &mut vec![liquid(), glass()]), [1.0, 0.0], "a glass filled over its rim");
    }

    /// The bottle and the rod in it may wear one glass: the rod's is a copy
    /// over the liquid, and the bottle keeps its own.
    #[test]
    fn a_shared_material_is_copied_for_the_part_in_the_liquid() {
        let bottle = block(Vec3::splat(-1.5), Vec3::splat(1.5), Some(0.45));
        let mut materials = vec![liquid(), glass()];
        let parts = [(bottle, 1), (cube(2.2, Vec3::ZERO), 0), (cube(0.3, Vec3::ZERO), 1)];
        assert_eq!(priorities(&parts, &mut materials), [0.0, 1.0, IN_A_LIQUID]);
        assert_eq!(materials.len(), 3);
        assert_eq!(materials[1], glass());
        assert_eq!(materials[2], Material { medium_priority: IN_A_LIQUID, ..glass() });
    }

    /// A Priority somebody chose stays, the part's or the liquid's; and what
    /// meets no liquid, is no solid or is opaque is left as it was.
    #[test]
    fn only_a_clear_solid_left_at_0_in_a_liquid_is_changed() {
        let drink = || (cube(2.0, Vec3::ZERO), 0);
        let small = || (cube(0.3, Vec3::ZERO), 1);
        let after = |liquid: Material, other: Material| priorities(&[drink(), small()], &mut vec![liquid, other])[1];
        assert_eq!(after(liquid(), Material { medium_priority: 1.0, ..glass() }), 1.0);
        assert_eq!(after(liquid(), Material { medium_priority: 3.0, ..glass() }), 3.0);
        assert_eq!(after(Material { medium_priority: 5.0, ..liquid() }, glass()), 0.0);
        assert_eq!(after(Material { medium_priority: 0.0, ..liquid() }, glass()), 0.0);
        assert_eq!(after(liquid(), Material { geometry_thin_walled: true, ..glass() }), 0.0);
        assert_eq!(after(liquid(), MaterialType::Metal.defaults()), 0.0);
        let beside = (cube(0.3, vec3(5.0, 0.0, 0.0)), 1);
        assert_eq!(priorities(&[drink(), beside], &mut vec![liquid(), glass()]), [1.0, 0.0]);
    }

    /// Parts are where and as large as the scene has them, and a program's
    /// own copy of the Priority goes with the material's: the same program
    /// each time the scene is made, or every edit would build it again.
    #[test]
    fn places_are_the_scenes_and_programs_follow() {
        let meshes = [cube(2.0, Vec3::ZERO), cube(20.0, Vec3::ZERO)];
        let drink = Instance::new(InstanceId(0), MeshId(0), MaterialId(0));
        let large = Instance::new(InstanceId(1), MeshId(1), MaterialId(1));
        let small = large.clone().with_transform(Transform::from_matrix(Mat4::scale(Vec3::splat(0.05))).unwrap());
        let program = Arc::new(crate::material::MaterialDefinition::new("Ice", MaterialType::GlassSolid, glass()).graph.compile().unwrap());
        let mut cache = MediaCache::default();
        let mut made = |ice: &Instance| {
            let (mut materials, mut programs) = (vec![liquid(), glass()], vec![None, Some(program.clone())]);
            displace_liquids(&meshes, &mut [drink.clone(), ice.clone()], &[MaterialId(0)], &mut materials, &mut programs, &mut cache);
            (materials[1].medium_priority, programs[1].clone().unwrap())
        };
        assert_eq!(made(&large).0, 0.0, "a block round the drink");
        let (priority, first) = made(&small);
        assert_eq!((priority, first.constants.medium_priority), (IN_A_LIQUID, IN_A_LIQUID));
        assert!(Arc::ptr_eq(&first, &made(&small).1), "a scene made again has another program");
    }
}
