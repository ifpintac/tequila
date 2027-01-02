//! The WGSL modules, and the step that joins one to what it includes
//! (`docs/07` R2.1).
//!
//! WGSL has no includes. A module names the ones it needs on lines of its
//! own, `//#include rng`, and [`source`] puts each included module in front
//! of it once, in the order first asked for, so a module read on its own is
//! still the file in `src/wgsl/` and the error a shader compiler gives is
//! about a line that exists there.

/// Every module, by name.
pub const MODULES: &[(&str, &str)] = &[
    ("rng", include_str!("wgsl/rng.wgsl")),
    ("features", include_str!("wgsl/features.wgsl")),
    ("tables", include_str!("wgsl/tables.wgsl")),
    ("sobol", include_str!("wgsl/sobol.wgsl")),
    ("sampler", include_str!("wgsl/sampler.wgsl")),
    ("scene", include_str!("wgsl/scene.wgsl")),
    ("microfacet", include_str!("wgsl/microfacet.wgsl")),
    ("fresnel", include_str!("wgsl/fresnel.wgsl")),
    ("energy", include_str!("wgsl/energy.wgsl")),
    ("lobes", include_str!("wgsl/lobes.wgsl")),
    ("sheen", include_str!("wgsl/sheen.wgsl")),
    ("openpbr", include_str!("wgsl/openpbr.wgsl")),
    ("frame", include_str!("wgsl/frame.wgsl")),
    ("nodes", include_str!("wgsl/nodes.wgsl")),
    ("textures", include_str!("wgsl/textures.wgsl")),
    ("wear", include_str!("wgsl/wear.wgsl")),
    ("procedural", include_str!("wgsl/procedural.wgsl")),
    ("flakes", include_str!("wgsl/flakes.wgsl")),
    ("film", include_str!("wgsl/film.wgsl")),
    ("dispersion", include_str!("wgsl/dispersion.wgsl")),
    ("spectral", include_str!("wgsl/spectral.wgsl")),
    ("program", include_str!("wgsl/program.wgsl")),
    ("environment", include_str!("wgsl/environment.wgsl")),
    ("onb", include_str!("wgsl/onb.wgsl")),
    ("lights", include_str!("wgsl/lights.wgsl")),
    ("lamps", include_str!("wgsl/lamps.wgsl")),
    ("emitters", include_str!("wgsl/emitters.wgsl")),
    ("media", include_str!("wgsl/media.wgsl")),
    ("transport", include_str!("wgsl/transport.wgsl")),
    ("lanes", include_str!("wgsl/lanes.wgsl")),
    ("settle", include_str!("wgsl/settle.wgsl")),
    ("tree", include_str!("wgsl/tree.wgsl")),
    ("passes", include_str!("wgsl/passes.wgsl")),
    ("gather", include_str!("wgsl/gather.wgsl")),
    ("photon_map", include_str!("wgsl/photon_map.wgsl")),
    ("photons", include_str!("wgsl/photons.wgsl")),
    ("photon_grid", include_str!("wgsl/photon_grid.wgsl")),
    ("maths", include_str!("wgsl/maths.wgsl")),
];

const INCLUDE: &str = "//#include ";

/// What begins a line only the kernel that keeps a render's passes has
/// ([`passes_source`]).
const PASSES: &str = "//#aov ";

/// A module's text.
pub fn module(name: &str) -> Option<&'static str> {
    MODULES.iter().find(|(n, _)| *n == name).map(|(_, text)| *text)
}

/// `name` with everything it includes in front of it, each once.
///
/// Panics on a module that is not in [`MODULES`] or includes itself through
/// others: both are mistakes in this crate, not in anyone's scene.
pub fn source(name: &str) -> String {
    let mut done: Vec<&str> = Vec::new();
    let mut out = String::new();
    join(name, &mut done, &mut Vec::new(), &mut out);
    chosen_lines(&passes_lines(&hoist_enables(&out), false), &[])
}

/// [`source`] as a render that asks for passes or light groups runs it
/// (`passes.wgsl`): with the lines that keep them, and what they call. A
/// kernel of its own, so that no other render pays for what it asks: the
/// text of [`source`] is what it was before there were any.
pub fn passes_source(name: &str) -> String {
    let mut done: Vec<&str> = Vec::new();
    let mut out = String::new();
    join(name, &mut done, &mut Vec::new(), &mut out);
    let mut out = chosen_lines(&passes_lines(&hoist_enables(&out), true), &[]);
    out.push_str(module("passes").expect("it is above"));
    out
}

/// [`source`] with the light the product sends onto the floor traced by the
/// workgroup together (`gather.wgsl`, whose entry point it is then), for the
/// scenes whose floor shows it on the cards it is known to help
/// ([`crate::device::gathers`]). The picture is [`source`]'s but for the
/// order its sums are added in.
pub fn gathered_source(name: &str) -> String {
    let mut done: Vec<&str> = Vec::new();
    let mut out = String::new();
    join(name, &mut done, &mut Vec::new(), &mut out);
    let mut out = chosen_lines(&passes_lines(&hoist_enables(&out), false), &["gather"]);
    out.push_str(module("gather").expect("it is above"));
    out
}

/// [`source`] for a render that traces caustic photons (`docs/01` §6.5):
/// with what reads them (`photon_map.wgsl`) and what traces them
/// (`photons.wgsl`, a second entry point), and the lines of a render's
/// passes where `passes`. A kernel of its own, as [`passes_source`] is.
pub fn photons_source(name: &str, passes: bool) -> String {
    let mut done: Vec<&str> = Vec::new();
    let mut out = String::new();
    join(name, &mut done, &mut Vec::new(), &mut out);
    let mut out = chosen_lines(&passes_lines(&hoist_enables(&out), passes), &["photons"]);
    for (module_name, wanted) in [("passes", passes), ("photon_map", true), ("photons", true)] {
        if wanted {
            out.push_str(module(module_name).expect("it is above"));
            out.push('\n');
        }
    }
    out
}

/// The lines that begin with [`PASSES`] uncovered where `keep`, else left
/// out.
fn passes_lines(text: &str, keep: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        match line.strip_prefix(PASSES) {
            Some(line) if keep => out.push_str(line),
            Some(_) => continue,
            None => out.push_str(line),
        }
        out.push('\n');
    }
    out
}

/// [`source`] as the transport's split pipelines build it (`docs/07` D5,
/// `crate::lanes`): with the lines `//#if split` keeps, and what a lane
/// carries between the pipelines written out from the structs'
/// declarations. [`source`] is the kernel as one pipeline, with none of the
/// split's code, so the driver builds it exactly as before the split: left
/// in behind constants that leave it out, the split's code cost the
/// Headphones' variant 15% of its speed.
pub fn split_source(name: &str) -> String {
    let mut done: Vec<&str> = Vec::new();
    let mut out = String::new();
    join(name, &mut done, &mut Vec::new(), &mut out);
    crate::lanes::expand(&chosen_lines(&passes_lines(&hoist_enables(&out), false), &["split"]))
}

/// A joined source as a card without ray queries runs it (`docs/07` R5.1):
/// the scene's structure a buffer of trees (`crate::tree`), its one query
/// their walk (`tree.wgsl`), and a hit the walk's own record with the same
/// members. One that asks no rays is handed back as it is.
pub fn walked_by_tree(source: &str) -> String {
    const ENABLE: &str = "enable wgpu_ray_query;";
    const STRUCTURE: &str = "var scene_tlas: acceleration_structure;";
    if !source.contains(ENABLE) {
        return source.to_string();
    }
    let mut out = String::with_capacity(source.len() + 16_000);
    let mut in_query = false;
    for line in source.lines() {
        match line.trim() {
            ENABLE => continue,
            "//#query" => {
                in_query = true;
                continue;
            }
            "//#query end" => {
                in_query = false;
                continue;
            }
            trimmed => match trimmed.strip_prefix("//#tree ") {
                Some(tree) => out.push_str(tree),
                None if in_query => continue,
                None => out.push_str(line),
            },
        }
        out.push('\n');
    }
    assert!(!in_query, "a //#query that is never ended");
    assert!(out.contains(STRUCTURE), "the scene's structure is declared another way");
    out.push_str(module("tree").expect("it is above"));
    out.replace(STRUCTURE, "var<storage, read> scene_tree: array<vec4<u32>>;")
        .replace("RayIntersection", "TreeHit")
        .replace("RAY_QUERY_INTERSECTION_NONE", "TREE_NOTHING")
        .replace("RAY_FLAG_", "TREE_FLAG_")
}

/// The transport's joined source with the kernel's own functions
/// (`maths.wgsl`) where it calls WGSL's sines, arcs, exponentials and
/// powers: for a card whose own are looser than the processor's
/// (`crate::device::loose_maths`). A source without what they are made of is
/// handed back as it is.
pub fn with_own_maths(source: &str) -> String {
    const OWN: [(&str, &str); 8] = [
        ("sin", "own_sin"),
        ("cos", "own_cos"),
        ("asin", "own_asin"),
        ("acos", "own_acos"),
        ("atan2", "tex_atan2"),
        ("exp", "md_exp"),
        ("log", "md_ln"),
        ("pow", "md_pow"),
    ];
    if !source.contains("fn md_sincos(") {
        return source.to_string();
    }
    let part_of_a_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut out = String::with_capacity(source.len() + 16_000);
    for line in source.lines() {
        let mut rest = line;
        while let Some(at) = rest.find('(') {
            let name = rest[..at].rfind(|c| !part_of_a_name(c)).map_or(0, |i| i + 1);
            out.push_str(&rest[..name]);
            let called = &rest[name..at];
            out.push_str(OWN.iter().find(|(theirs, _)| *theirs == called).map_or(called, |(_, own)| own));
            out.push('(');
            rest = &rest[at + 1..];
        }
        out.push_str(rest);
        out.push('\n');
    }
    out.push_str(module("maths").expect("it is above"));
    out
}

/// The transport's joined source with the flags `path()` keeps from one turn
/// of its loops to the next held as numbers, 0 and 1: for a card that is not
/// NVIDIA's or Apple's (`crate::device::loose_maths`). Intel's compiler loses
/// them where the lanes of a group part: on its UHD Graphics the floor's
/// shadow and reflection met nothing, or, the loop a line different, its path
/// never ended and the card was lost. Written as numbers, both are right.
pub fn with_flags_as_numbers(source: &str) -> String {
    const PATH: &str = "\nfn path(";
    let Some(start) = source.find(PATH) else {
        return source.to_string();
    };
    let end = start + source[start..].find("\n}\n").expect("path() ends");
    let part_of_a_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let body = &source[start..end];
    // `var name = false;`
    let flags: Vec<&str> = body
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("var ")?.strip_suffix(';')?.split_once(" = "))
        .filter(|(_, value)| ["false", "true"].contains(value))
        .map(|(name, _)| name)
        .collect();
    let mut out = String::with_capacity(source.len() + 8_000);
    out.push_str(&source[..start]);
    // Within a flag's assignment, whose end closes its `select`.
    let mut assigned = false;
    for line in body.split_inclusive('\n') {
        let (code, comment) = line.split_at(line.find("//").unwrap_or(line.len()));
        let mut rest = code;
        while let Some(c) = rest.chars().next() {
            let length = rest.find(|c| !part_of_a_name(c)).unwrap_or(rest.len());
            if length == 0 {
                if c == ';' && std::mem::take(&mut assigned) {
                    out.push(')');
                }
                out.push(c);
                rest = &rest[c.len_utf8()..];
                continue;
            }
            let word = &rest[..length];
            rest = &rest[length..];
            // A member of the same name is another thing.
            if !flags.contains(&word) || out.ends_with('.') {
                out.push_str(word);
                continue;
            }
            match rest.strip_prefix(" = ") {
                Some(value) => {
                    out.push_str(word);
                    out.push_str(" = select(0u, 1u, ");
                    assigned = true;
                    rest = value;
                }
                None => {
                    out.push('(');
                    out.push_str(word);
                    out.push_str(" != 0u)");
                }
            }
        }
        out.push_str(comment);
    }
    out.push_str(&source[end..]);
    out
}

/// What marks a line that only a card whose compiler is not to be left to
/// end a path runs ([`with_a_last_turn`]).
const ENDS: &str = "//#ends ";

/// The transport's joined source with a path's turns counted, and the path
/// given up past more than any can take (`transport.wgsl`'s MOST_TURNS): for
/// the cards [`with_flags_as_numbers`] is for. Intel's compiler takes some
/// lanes out of the path's loops at the wrong place and leaves others in: on
/// its UHD Graphics a walk through milk over a floor never ended, with
/// orange juice in its place one pixel in twenty-five was dark, and while
/// the chip was at it no other program could draw. With a way out of both
/// loops at once every path ends, and ends right. (A bound that leaves the
/// inner loop alone, as wgpu's own does, cures nothing.)
pub fn with_a_last_turn(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    for line in source.lines() {
        out.push_str(line.strip_prefix(ENDS).unwrap_or(line));
        out.push('\n');
    }
    out
}

/// A joined source as a card runs it whose maker's compiler and maths are
/// not to be relied on (`crate::device::loose_maths`).
pub fn made_over(source: &str) -> String {
    with_a_last_turn(&with_flags_as_numbers(&with_own_maths(source)))
}

/// The buffers a joined source binds - its storage and uniform buffers and
/// its acceleration structures - each a slot of the 29 a Metal pipeline has
/// (`wgsl_modules.rs`' `the_transport_kernel_fits_metals_buffer_slots`
/// counts them through naga).
pub fn bound_buffers(source: &str) -> usize {
    source
        .lines()
        .map(str::trim_start)
        .filter(|l| l.starts_with('@') && l.contains("@binding(") && (l.contains("var<storage") || l.contains("var<uniform") || l.contains("acceleration_structure")))
        .count()
}

/// The lines between `//#if name` and `//#else` (or `//#endif`) kept where
/// `chosen` has that name - `split`, `gather` or `photons` - those between `//#else`
/// and `//#endif` where not, and the directives dropped; not split, the
/// shade's gate on the turn's steps (`SPLIT_STAGE != SPLIT_SHADE && `) taken
/// out of the lines that carry it.
fn chosen_lines(text: &str, chosen: &[&str]) -> String {
    const NAMES: [&str; 3] = ["split", "gather", "photons"];
    if !text.contains("//#if ") {
        return text.to_string();
    }
    let split = chosen.contains(&"split");
    // Within an //#if: whether its name is chosen, and whether past its
    // //#else.
    let mut part: Option<(bool, bool)> = None;
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        match line.trim() {
            "//#else" => {
                let Some((on, false)) = part else { panic!("a //#else outside an //#if") };
                part = Some((on, true));
            }
            "//#endif" => {
                assert!(part.is_some(), "a //#endif with no //#if");
                part = None;
            }
            trimmed => {
                if let Some(name) = trimmed.strip_prefix("//#if ") {
                    assert!(part.is_none(), "an //#if {name} inside another");
                    assert!(NAMES.contains(&name), "an //#if {name}, which nothing chooses");
                    part = Some((chosen.contains(&name), false));
                    continue;
                }
                if part.is_none_or(|(on, past_else)| on != past_else) {
                    if split {
                        out.push_str(line);
                    } else {
                        out.push_str(&line.replace("SPLIT_STAGE != SPLIT_SHADE && ", ""));
                    }
                    out.push('\n');
                }
            }
        }
    }
    assert!(part.is_none(), "an //#if that is never closed");
    out
}

/// WGSL's `enable` directives must come before anything else in a module,
/// so the ones the joined modules carry are moved to the top, each once.
fn hoist_enables(text: &str) -> String {
    let mut enables: Vec<&str> = Vec::new();
    let mut rest = String::with_capacity(text.len());
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("enable ") && trimmed.ends_with(';') {
            if !enables.contains(&trimmed) {
                enables.push(trimmed);
            }
        } else {
            rest.push_str(line);
            rest.push('\n');
        }
    }
    let mut out: String = enables.iter().map(|e| format!("{e}\n")).collect();
    out.push_str(&rest);
    out
}

/// [`source`] for a kernel that is not a module: `text` with what it
/// includes in front of it.
pub fn with_includes(text: &str) -> String {
    let mut done: Vec<&str> = Vec::new();
    let mut out = String::new();
    for line in text.lines() {
        if let Some(name) = line.trim().strip_prefix(INCLUDE) {
            let name = MODULES
                .iter()
                .map(|(n, _)| *n)
                .find(|n| *n == name.trim())
                .unwrap_or_else(|| panic!("no WGSL module {name:?}"));
            join(name, &mut done, &mut Vec::new(), &mut out);
        }
    }
    out.push_str(text);
    hoist_enables(&out)
}

fn join(name: &str, done: &mut Vec<&'static str>, path: &mut Vec<String>, out: &mut String) {
    let (key, text) = MODULES
        .iter()
        .find(|(n, _)| *n == name)
        .copied()
        .unwrap_or_else(|| panic!("no WGSL module {name:?}"));
    if done.contains(&key) {
        return;
    }
    assert!(!path.iter().any(|p| p == key), "WGSL modules include each other in a circle: {path:?} -> {key}");
    path.push(key.to_string());
    for line in text.lines() {
        if let Some(included) = line.trim().strip_prefix(INCLUDE) {
            join(included.trim(), done, path, out);
        }
    }
    path.pop();
    done.push(key);
    out.push_str(&format!("// ---- {key}.wgsl ----\n"));
    out.push_str(text);
    if !text.ends_with('\n') {
        out.push('\n');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The kernel as one pipeline carries none of the split's code, which
    /// is the split's pipelines' alone.
    #[test]
    fn the_kernel_as_one_pipeline_has_none_of_the_split() {
        let whole = source("transport");
        for split_only in ["SPLIT_STAGE", "fn stage_main", "fn program_main", "lane_parked", "//#if", "//#else", "//#endif", "//#lanes"] {
            assert!(!whole.contains(split_only), "the split's {split_only:?} is in the kernel as one pipeline");
        }
        let split = split_source("transport");
        assert!(split.contains("override SPLIT_STAGE") && split.contains("fn stage_main") && split.contains("fn program_main"));
        // Nor does either gather the floor's light, which only the kernel
        // that does has the code of.
        let gathered = super::gathered_source("transport");
        for only in ["gathered_at", "NOT_GATHERED", "fn gather_main", "var<workgroup>"] {
            assert!(!whole.contains(only) && !split.contains(only) && gathered.contains(only), "{only} is in the wrong kernel");
        }
        assert!(!gathered.contains("floor_resume = true") && !gathered.contains("//#if"));
        for directive in ["//#if", "//#else", "//#endif", "//#lanes"] {
            assert!(!split.contains(directive), "a {directive} is left in the split's source");
        }
    }

    /// Only the kernel a render's passes ask for has any of their code: a
    /// render without them pays nothing for it.
    #[test]
    fn only_the_passes_kernel_has_the_passes() {
        for (kernel, text) in [("as one pipeline", source("transport")), ("split", split_source("transport")), ("as one pipeline, by a tree", walked_by_tree(&source("transport")))] {
            for passes_only in ["pass_now", "pass_light", "pass_keep", "//#aov"] {
                assert!(!text.contains(passes_only), "the passes' {passes_only:?} is in the kernel {kernel}");
            }
        }
        let passes = passes_source("transport");
        assert!(!passes.contains(PASSES) && passes.contains("pass_keep(pixel);") && passes.contains("fn pass_keep("));
        // It takes the lanes' slot, so it fits where the split's does.
        assert_eq!(bound_buffers(&passes), bound_buffers(&split_source("transport")));
    }

    /// A card whose own sines are loose is given none of them to work out,
    /// and nothing else of the kernel is another's.
    #[test]
    fn own_maths_takes_the_place_of_every_call() {
        let own = with_own_maths(&source("transport"));
        for theirs in ["sin", "cos", "tan", "asin", "acos", "atan", "atan2", "exp", "log", "pow"] {
            let called = own.lines().filter(|l| !l.trim_start().starts_with("//")).find(|l| l.match_indices(&format!("{theirs}(")).any(|(i, _)| !l[..i].ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_')));
            assert_eq!(called, None, "the card's own {theirs}");
        }
        assert!(own.contains("own_cos(") && own.contains("fn own_cos("));
        assert_eq!(with_own_maths("fn a() -> f32 { return sin(1.0); }"), "fn a() -> f32 { return sin(1.0); }");
    }

    /// Each kernel's path() has no flag of its own left, and what is not
    /// path()'s is as it was.
    #[test]
    fn the_paths_flags_become_numbers() {
        let small = "\nfn path() -> bool {\n    var on = false;\n    // on = off\n    on = a.on &&\n        !on;\n    return on;\n}\nfn b() { var on = true; }\n";
        assert_eq!(
            with_flags_as_numbers(small),
            "\nfn path() -> bool {\n    var on = select(0u, 1u, false);\n    // on = off\n    on = select(0u, 1u, a.on &&\n        !(on != 0u));\n    return (on != 0u);\n}\nfn b() { var on = true; }\n",
        );
        for kernel in [source("transport"), split_source("transport"), passes_source("transport")] {
            let made = with_flags_as_numbers(&kernel);
            let path = |text: &str| { let at = text.find("\nfn path(").unwrap(); text[at..at + text[at..].find("\n}\n").unwrap()].to_string() };
            assert!(path(&kernel).contains("var mirror = false;") && path(&made).contains("var mirror = select(0u, 1u, false);"));
            assert!(!path(&made).lines().any(|l| l.trim_start().starts_with("var ") && (l.contains("= false;") || l.contains("= true;") || l.contains(": bool"))), "a flag of path()'s is left");
        }
    }

    /// Each kernel's path() counts its turns once made over, and not before:
    /// another card's kernel is as it was.
    #[test]
    fn a_path_made_over_has_a_last_turn() {
        for kernel in [source("transport"), split_source("transport"), passes_source("transport")] {
            let uncovered = |text: &str| text.lines().filter(|l| !l.trim_start().starts_with("//") && (l.contains("turns") || l.contains("MOST_TURNS"))).count();
            assert_eq!(uncovered(&kernel), 0);
            let made = made_over(&walked_by_tree(&kernel));
            assert_eq!(uncovered(&made), 4, "its bound, its count, a turn counted and the way out");
            assert!(!made.contains(ENDS));
        }
    }

    #[test]
    fn a_module_comes_after_what_it_includes_and_each_comes_once() {
        let joined = source("sampler");
        let at = |name: &str| joined.find(&format!("// ---- {name}.wgsl ----")).unwrap_or_else(|| panic!("{name} missing"));
        assert!(at("rng") < at("sobol") && at("sobol") < at("sampler"));
        assert_eq!(joined.matches("// ---- rng.wgsl ----").count(), 1);
    }
}
