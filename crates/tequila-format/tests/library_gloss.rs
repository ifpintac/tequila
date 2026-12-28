//! What a library preset says it is, its graph draws.
//!
//! Every preset has a value for its gloss - what a view without its graph
//! shows, and what its recipe was written towards - and most have a graph
//! that varies it. Until 2026-12-28 the 24 polished and satin metals read a
//! scratch pattern the wrong way round: it is 1 on the untouched surface, so
//! every bit of the metal came out 0.12 rougher than its recipe says, and
//! Chrome was a blur.

use tequila_core::math::{vec2, vec3, Vec3};
use tequila_core::rng::Pcg32;
use tequila_core::spectrum::Spectrum;
use tequila_format::library::{self, LibraryEntry};
use tequila_materials::graph::NodeKind;
use tequila_materials::openpbr::Material;
use tequila_render_core::shade::{shade, Registers, TextureTable};
use tequila_texture::procedural::Procedural;
use tequila_texture::projection::SurfacePoint;

fn standard_library() -> Vec<LibraryEntry> {
    let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/library/standard");
    let (entries, problems) = library::read_directory(&folder);
    assert!(problems.is_empty(), "the library failed to load: {problems:#?}");
    entries
}

/// The roughness of `entry` at `count` places on a ball the size of an
/// apple, sorted: every way a surface can face, seen from close to.
fn gloss(entry: &LibraryEntry, count: usize) -> Vec<f32> {
    let program = entry.graph.compile().unwrap_or_else(|e| panic!("{}: {e:?}", entry.name));
    let (textures, mut registers, mut scratch) = (TextureTable::default(), Registers::new(), Material::default());
    let mut rng = Pcg32::new(7, 3);
    let mut found: Vec<f32> = (0..count)
        .map(|_| {
            let normal = loop {
                let v = vec3(rng.next_f32(), rng.next_f32(), rng.next_f32()) * 2.0 - Vec3::ONE;
                if v.length() > 0.05 && v.length() < 1.0 {
                    break v.normalize();
                }
            };
            let point = SurfacePoint {
                position: normal * 0.04,
                normal,
                uv: vec2(rng.next_f32(), rng.next_f32()),
                footprint: 2e-5,
                scale: 1.0,
                uv_footprint: None,
                curvature: 25.0,
                occlusion: 0.0,
                vertex_color: Spectrum::ONE,
                world: Default::default(),
            };
            shade(&program, &textures, &point, &mut registers, &mut scratch).specular_roughness
        })
        .collect();
    found.sort_by(f32::total_cmp);
    found
}

/// Metals with a second surface on them, which say how glossy the bare
/// metal is: rust and what else grows, the duller of Damascus' two steels,
/// fingerprints.
const TWO_SURFACES: [&str; 5] = ["Steel Rusted", "Copper Verdigris", "Bronze Patina", "Damascus Steel", "Nickel Plated Handled"];

/// A metal's middle gloss is the one it says it has. Half the surface is
/// glossier and half duller, so scratches and brushing leave the middle
/// alone, and a pattern read the wrong way round does not: that put it 0.12
/// off or more.
#[test]
fn a_metal_is_as_glossy_as_it_says() {
    let mut wrong = Vec::new();
    let metals: Vec<LibraryEntry> = standard_library().into_iter().filter(|e| e.category == "Metal").collect();
    assert!(metals.len() > 60, "only {} metals", metals.len());
    for entry in &metals {
        let (found, says) = (gloss(entry, 2000), entry.material.specular_roughness);
        let middle = found[found.len() / 2];
        println!("{:<32} says {says:.3} middle {middle:.3} from {:.3} to {:.3}", entry.name, found[20], found[found.len() - 20]);
        if (middle - says).abs() > 0.07 && !TWO_SURFACES.contains(&entry.name.as_str()) {
            wrong.push(format!("{} says {says:.3} and is {middle:.3}", entry.name));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A mirror finish is a mirror: nine tenths of each polished metal is
/// smooth enough to read a reflection in.
#[test]
fn polished_metals_are_mirrors() {
    let library = standard_library();
    for name in [
        "Chrome", "Chrome Black", "Black Nickel", "Aluminium Polished", "Stainless Polished", "Silver Polished", "Platinum",
        "Tungsten Carbide", "Gold Polished", "Rose Gold", "Copper Polished", "Brass Polished", "Bronze Polished",
    ] {
        let entry = library.iter().find(|e| e.name == name).unwrap_or_else(|| panic!("no {name}"));
        let found = gloss(entry, 40_000);
        let most = found[found.len() * 9 / 10];
        assert!(most <= 0.1, "{name} is {most:.3} rough");
        // And it has been handled: some of it is scratched.
        let worst = found[found.len() - 10];
        assert!(worst > most + 0.03, "{name} has no scratches: {worst:.3} at its roughest");
    }
}

/// No preset draws the flat scratches, which lie in the part's own x-z
/// plane: a wall standing up from it is cut along them, and shows one as a
/// straight line from top to bottom.
#[test]
fn no_preset_draws_flat_scratches() {
    for entry in standard_library() {
        let flat = entry.graph.nodes().any(|(_, n)| matches!(&n.kind, NodeKind::Procedural { procedural, .. } if matches!(**procedural, Procedural::Scratches { .. })));
        assert!(!flat, "{} draws flat scratches", entry.name);
    }
}
