//! What a path carries from one of the transport's pipelines to the next
//! (`docs/07` D5's split).
//!
//! Split, the transport is three pipelines built from the one kernel, each
//! with the part of `path()` the others leave out: the trace (`SPLIT_TRACE`:
//! a segment's ray and everything up to its vertex - the walks, the lamps
//! met and the sky, the floor, the rounded edges, a cutout's coverage), the
//! shade (`SPLIT_SHADE`: the vertex - its lobes, its bounce and its light
//! sample with their shadow rays) and the programs (`program_main`: the
//! interpreter, run for a lane's material or a cutout's opacity). A lane is
//! a pixel taking its samples in order, as the whole kernel's thread is.
//! Where a lane's next step is in another pipeline it leaves at the top of
//! `path()`'s turn - the one place it does - writing what it carries into
//! its words, and the next pipeline's dispatch reads them back and goes on
//! at that turn.
//!
//! What it carries is every variable of `path()` that lives over a turn,
//! and the private variables the walk and the wavelengths keep. [`expand`]
//! writes the WGSL that keeps them - the codecs of the structs (`lw_*`,
//! `lr_*`, from the structs' own declarations in the joined source, so a
//! member added to one is kept with no change here), and the statements
//! that write and read the list below - into the placeholders the kernel
//! leaves for them (`//#lanes ...`). A group of variables only some paths
//! use is kept only while its condition holds, a bit of the lane's first
//! word saying which were.

/// Where a kept variable is declared in `path()`: before its loop of
/// segments (`Path`, read back before that loop) or inside it (`Segment`,
/// read back at the first segment of a lane taken up; `Vertex`, those of
/// them the vertex reads, which are all a lane carries from the trace to
/// the shade), or a private variable of the module (`Private`, read with
/// `Path`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Scope {
    Path,
    Private,
    Segment,
    Vertex,
}

/// The groups of variables kept only while their condition holds, each a
/// bit of the lane's flags; the condition is WGSL, read where the lane
/// leaves, and whether it reads only `path()`'s own variables (so it can be
/// read where a segment sets out, before the segment's are declared).
const GROUPS: &[(u32, &str, bool)] = &[
    (1, "on_floor || mirror || product || floor_resume", true),
    (2, "have_next", true),
    (4, "reflecting", true),
    (8, "FEATURE_CUT_PROGRAMS && (frame.glass_flags & SCENE_CUT_PROGRAMS) != 0u", true),
    (16, "walking", false),
    (32, "colliding", false),
    (64, "phase == PH_LAYER || phase == PH_BEVEL", false),
    (128, "phase >= PH_HIT", false),
    (512, "seg_drawn", false),
    (1024, "spectral_on", true),
    (2048, "FEATURE_LAYERS && (phase == PH_LAYER || phase == PH_BEVEL)", false),
];

/// The lane's flag that it left as a segment set out, carrying `path()`'s
/// own variables alone: the next pipeline sets the segment out itself.
pub const SETS_OUT: u32 = 0x8000_0000;

/// Members of a kept struct written only while their condition holds (WGSL
/// on the value, `v`), a bit each of a word written before the struct; one
/// not written reads back as its default, the value the condition is false
/// for, which is what the kernel itself holds there in a path that never
/// set it.
const OPTIONAL: &[(&str, &str, &str, &str)] = &[
    ("PathState", "media", "v.media.len != 0u", "v.media.len = 0u;"),
    ("PathState", "seen", "v.seen.valid", "v.seen.valid = false;"),
    // Which way the camera's view set out, while the path is still that view.
    ("PathState", "view", "v.clear", ""),
    ("PathState", "guide", "v.guide.solid != NO_WALK", "v.guide = md_no_guide();"),
    ("PathState", "tp4", "any(v.tp4 != vec4<f32>(1.0))", "v.tp4 = vec4<f32>(1.0);"),
    ("PathState", "rad4", "any(v.rad4 != vec4<f32>(0.0))", "v.rad4 = vec4<f32>(0.0);"),
    // A scattering medium at the path's wavelengths, while the path is in it.
    ("PathState", "walk_sigma", "v.walk_sigma.x > 0.0", "v.walk_sigma = vec4<f32>(0.0);"),
    ("PathState", "walk_albedo", "v.walk_sigma.x > 0.0", "v.walk_albedo = vec4<f32>(0.0);"),
    ("PathState", "receiver_position", "v.receiver", ""),
    ("PathState", "receiver_normal", "v.receiver", ""),
    ("PathState", "receiver_two_sided", "v.receiver", ""),
    // The denoiser's guides, once the path has them.
    ("PathState", "aov_albedo", "v.aov_set", "v.aov_albedo = vec3<f32>(0.0);"),
    ("PathState", "aov_normal", "v.aov_set", "v.aov_normal = vec3<f32>(0.0);"),
    // What only a cutter's cap keeps in a hit.
    ("RayIntersection", "geometry_index", "v.primitive_index == CAP_PRIMITIVE", ""),
    ("RayIntersection", "object_to_world", "v.primitive_index == CAP_PRIMITIVE", ""),
];

/// Every variable a lane keeps: where it is declared, its name, its WGSL
/// type and its group (0: always).
const KEPT: &[(Scope, &str, &str, u32)] = &[
    // path()'s, before its loop of segments.
    (Scope::Path, "s", "Sampler", 0),
    (Scope::Path, "st", "PathState", 0),
    (Scope::Path, "background", "vec3<f32>", 0),
    (Scope::Path, "coverage", "f32", 0),
    (Scope::Path, "object", "u32", 0),
    (Scope::Path, "on_floor", "bool", 0),
    (Scope::Path, "mirror", "bool", 0),
    (Scope::Path, "product", "bool", 0),
    (Scope::Path, "floor_resume", "bool", 0),
    (Scope::Path, "have_next", "bool", 0),
    (Scope::Path, "reflecting", "bool", 0),
    (Scope::Path, "keep_cut", "bool", 0),
    (Scope::Path, "settled", "f32", 0),
    (Scope::Path, "catcher_behind", "bool", 0),
    (Scope::Path, "split_light", "vec3<f32>", 0),
    (Scope::Path, "floor", "FloorSeen", 1),
    (Scope::Path, "product_open", "f32", 1),
    (Scope::Path, "floor_raw", "Surface", 1),
    (Scope::Path, "floor_slot", "u32", 1),
    (Scope::Path, "floor_max_bounces", "u32", 1),
    (Scope::Path, "floor_reflected", "bool", 1),
    (Scope::Path, "floor_alone_at", "bool", 1),
    (Scope::Path, "floor_wavelength_at", "f32", 1),
    (Scope::Path, "floor_s", "Sampler", 1),
    (Scope::Path, "escaped", "bool", 1),
    (Scope::Path, "depth", "f32", 1),
    (Scope::Path, "floor_wavelength", "f32", 1),
    (Scope::Path, "floor_alone", "bool", 1),
    (Scope::Path, "next", "RayIntersection", 2),
    (Scope::Path, "parked", "PathState", 4),
    (Scope::Path, "parked_ends", "bool", 4),
    (Scope::Path, "parked_roulette", "bool", 4),
    (Scope::Path, "split_share", "f32", 4),
    (Scope::Path, "carried", "vec3<f32>", 4),
    (Scope::Path, "start_st", "PathState", 8),
    (Scope::Path, "start_s", "Sampler", 8),
    // The module's private variables a path carries.
    (Scope::Private, "camera_film", "vec2<f32>", 0),
    (Scope::Private, "cut_known", "u32", 0),
    (Scope::Private, "cut_next", "u32", 0),
    (Scope::Private, "cut_wanted", "bool", 0),
    (Scope::Private, "cut_known_opacity", "array<f32, 32>", 8),
    // The crossing a program is to be asked about: kept wherever programs
    // drive cutouts, as a shadow ray of the shade's can meet one and the
    // lane then leaves as the segment sets out again.
    (Scope::Private, "cut_hit", "RayIntersection", 8),
    (Scope::Private, "cut_direction", "vec3<f32>", 8),
    (Scope::Private, "spectral_lambda", "vec4<f32>", 1024),
    (Scope::Private, "spectral_u", "vec4<f32>", 1024),
    (Scope::Private, "spectral_film_r", "vec4<f32>", 1024),
    (Scope::Private, "spectral_film_g", "vec4<f32>", 1024),
    (Scope::Private, "spectral_film_b", "vec4<f32>", 1024),
    // path()'s, inside its loop: the segment's.
    (Scope::Vertex, "ended", "bool", 0),
    (Scope::Vertex, "phase", "u32", 0),
    (Scope::Segment, "at_i", "u32", 0),
    (Scope::Segment, "at_step", "u32", 0),
    (Scope::Segment, "at_carried", "vec3<f32>", 0),
    (Scope::Segment, "walking", "bool", 0),
    (Scope::Segment, "want", "u32", 0),
    (Scope::Vertex, "seg_hit", "RayIntersection", 0),
    (Scope::Segment, "seg_drawn", "bool", 0),
    (Scope::Segment, "seg_short", "bool", 0),
    (Scope::Segment, "seg_chance", "vec4<f32>", 0),
    (Scope::Segment, "seg_depth", "f32", 0),
    (Scope::Vertex, "colliding", "bool", 0),
    (Scope::Segment, "mirror_dir", "vec3<f32>", 0),
    (Scope::Segment, "mirror_rise", "f32", 0),
    (Scope::Segment, "mirror_near", "f32", 0),
    (Scope::Segment, "hit_next", "u32", 0),
    (Scope::Segment, "seg_raw", "Surface", 0),
    (Scope::Vertex, "seg_surf", "Surface", 0),
    (Scope::Segment, "seg_rounded", "vec3<f32>", 0),
    (Scope::Segment, "seg_turn", "bool", 0),
    (Scope::Segment, "w", "Walk", 16),
    // A light sample's only where a collision in a medium asked for it: a
    // surface's is set up and taken at its vertex, in the shade.
    (Scope::Vertex, "struck", "Struck", 32),
    (Scope::Segment, "bevel_at", "BevelAt", 64),
    // Which of a mixed material's surfaces the path sees, while it is chosen
    // and its edges rounded.
    (Scope::Segment, "seg_entry", "u32", 2048),
    (Scope::Segment, "seg_pick", "f32", 2048),
    (Scope::Segment, "seg_asked", "bool", 2048),
    (Scope::Vertex, "material", "ProgShaded", 128),
    (Scope::Segment, "seg_pre_s", "Sampler", 512),
    (Scope::Segment, "seg_st", "PathState", 8),
    (Scope::Segment, "seg_s", "Sampler", 8),
    (Scope::Segment, "hit_st", "PathState", 8),
    (Scope::Segment, "hit_s", "Sampler", 8),
];

/// The members of ray queries' predeclared `RayIntersection` that the
/// kernel reads of a hit it keeps (no declaration in the source spells them
/// out): a member read later must be added here, or a lane carries it as
/// nought.
const RAY_INTERSECTION: &[(&str, &str)] = &[
    ("kind", "u32"),
    ("t", "f32"),
    ("instance_custom_data", "u32"),
    ("primitive_index", "u32"),
    ("barycentrics", "vec2<f32>"),
    // A cutter's cap (cut_judge): its material, and its normal, point and
    // magnitude in the first three columns.
    ("geometry_index", "u32"),
    ("object_to_world", "mat4x3<f32>"),
];

/// The request a lane leaves for the programs (`program_main`), in its
/// mailbox: what the program site reads.
const REQUEST: &[(&str, &str)] = &[
    ("want", "u32"),
    ("seg_hit", "RayIntersection"),
    ("seg_surf", "Surface"),
    ("st.direction", "vec3<f32>"),
    ("st.ray", "u32"),
    ("seg_rounded", "vec3<f32>"),
    ("cut_hit", "RayIntersection"),
    ("cut_direction", "vec3<f32>"),
];

/// The structs a source declares: name, then each member's name and type.
fn structs(source: &str) -> Vec<(String, Vec<(String, String)>)> {
    let mut out = Vec::new();
    let mut rest = source;
    while let Some(at) = rest.find("\nstruct ") {
        let after = &rest[at + "\nstruct ".len()..];
        let Some(open) = after.find('{') else { break };
        let name = after[..open].trim().to_string();
        let Some(close) = after.find("};") else { break };
        let body = &after[open + 1..close];
        let mut members = Vec::new();
        for line in body.lines() {
            let line = line.split("//").next().unwrap_or("").trim();
            let Some((member, ty)) = line.split_once(':') else { continue };
            members.push((member.trim().to_string(), ty.trim().trim_end_matches(',').trim().to_string()));
        }
        out.push((name, members));
        rest = &after[close..];
    }
    out
}

/// The generic part and length of `array<T, N>`, `vecN<T>` or `matCxR<T>`.
fn generic(ty: &str) -> Option<(&str, &str)> {
    let open = ty.find('<')?;
    Some((&ty[..open], &ty[open + 1..ty.len() - 1]))
}

struct Codecs<'a> {
    structs: &'a [(String, Vec<(String, String)>)],
    /// The structs a codec has been asked for, in the order first asked.
    wanted: Vec<String>,
}

impl Codecs<'_> {
    fn members(&self, name: &str) -> Vec<(String, String)> {
        if name == "RayIntersection" {
            return RAY_INTERSECTION.iter().map(|(m, t)| (m.to_string(), t.to_string())).collect();
        }
        self.structs
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, m)| m.clone())
            .unwrap_or_else(|| panic!("a lane keeps a {name}, which the source does not declare"))
    }

    /// How many words a value of `ty` takes.
    fn words(&self, ty: &str) -> u32 {
        match ty {
            "f32" | "u32" | "i32" | "bool" => 1,
            _ => match generic(ty) {
                Some(("array", inner)) => {
                    let (element, count) = inner.rsplit_once(',').expect("array<T, N>");
                    self.words(element.trim()) * count.trim().trim_end_matches('u').parse::<u32>().expect("an array's length")
                }
                Some((kind, scalar)) if kind.starts_with("vec") => kind[3..].parse::<u32>().expect("vecN") * self.words(scalar),
                Some((kind, _)) if kind.starts_with("mat") => {
                    let (c, r) = kind[3..].split_once('x').expect("matCxR");
                    c.parse::<u32>().unwrap() * r.parse::<u32>().unwrap()
                }
                _ => {
                    let mask = u32::from(OPTIONAL.iter().any(|(s, ..)| *s == ty));
                    mask + self.members(ty).iter().map(|(_, t)| self.words(t)).sum::<u32>()
                }
            },
        }
    }

    /// Statements writing `expr`, of type `ty`, to the lane's words.
    fn write(&mut self, expr: &str, ty: &str, out: &mut String, indent: &str) {
        match ty {
            "f32" => out.push_str(&format!("{indent}lw_u(bitcast<u32>({expr}));\n")),
            "u32" => out.push_str(&format!("{indent}lw_u({expr});\n")),
            "i32" => out.push_str(&format!("{indent}lw_u(bitcast<u32>({expr}));\n")),
            "bool" => out.push_str(&format!("{indent}lw_u(select(0u, 1u, {expr}));\n")),
            _ => match generic(ty) {
                Some(("array", inner)) => {
                    let (element, count) = inner.rsplit_once(',').expect("array<T, N>");
                    out.push_str(&format!("{indent}for (var i = 0u; i < {}; i++) {{\n", count.trim()));
                    self.write(&format!("{expr}[i]"), element.trim(), out, &format!("{indent}    "));
                    out.push_str(&format!("{indent}}}\n"));
                }
                Some((kind, scalar)) if kind.starts_with("vec") => {
                    let n: usize = kind[3..].parse().expect("vecN");
                    for c in &["x", "y", "z", "w"][..n] {
                        self.write(&format!("({expr}).{c}"), scalar, out, indent);
                    }
                }
                Some((kind, scalar)) if kind.starts_with("mat") => {
                    let (c, r) = kind[3..].split_once('x').expect("matCxR");
                    for column in 0..c.parse::<usize>().unwrap() {
                        self.write(&format!("({expr})[{column}]"), &format!("vec{r}<{scalar}>"), out, indent);
                    }
                }
                _ => {
                    self.want(ty);
                    out.push_str(&format!("{indent}lw_{ty}({expr});\n"));
                }
            },
        }
    }

    /// Statements reading a value of type `ty` from the lane's words into
    /// the place `target`.
    fn read(&mut self, target: &str, ty: &str, out: &mut String, indent: &str) {
        match ty {
            "f32" => out.push_str(&format!("{indent}{target} = bitcast<f32>(lr_u());\n")),
            "u32" => out.push_str(&format!("{indent}{target} = lr_u();\n")),
            "i32" => out.push_str(&format!("{indent}{target} = bitcast<i32>(lr_u());\n")),
            "bool" => out.push_str(&format!("{indent}{target} = lr_u() != 0u;\n")),
            _ => match generic(ty) {
                Some(("array", inner)) => {
                    let (element, count) = inner.rsplit_once(',').expect("array<T, N>");
                    out.push_str(&format!("{indent}for (var i = 0u; i < {}; i++) {{\n", count.trim()));
                    self.read(&format!("{target}[i]"), element.trim(), out, &format!("{indent}    "));
                    out.push_str(&format!("{indent}}}\n"));
                }
                Some((kind, scalar)) if kind.starts_with("vec") => {
                    let n: usize = kind[3..].parse().expect("vecN");
                    for c in &["x", "y", "z", "w"][..n] {
                        self.read(&format!("{target}.{c}"), scalar, out, indent);
                    }
                }
                Some((kind, scalar)) if kind.starts_with("mat") => {
                    let (c, r) = kind[3..].split_once('x').expect("matCxR");
                    for column in 0..c.parse::<usize>().unwrap() {
                        self.read(&format!("{target}[{column}]"), &format!("vec{r}<{scalar}>"), out, indent);
                    }
                }
                _ => {
                    self.want(ty);
                    out.push_str(&format!("{indent}{target} = lr_{ty}();\n"));
                }
            },
        }
    }

    fn want(&mut self, ty: &str) {
        if !self.wanted.iter().any(|w| w == ty) {
            self.wanted.push(ty.to_string());
        }
    }

    /// The codec functions of every struct asked for, and of the structs
    /// inside them.
    fn functions(&mut self) -> String {
        let mut out = String::new();
        let mut done = 0;
        while done < self.wanted.len() {
            let name = self.wanted[done].clone();
            done += 1;
            let members = self.members(&name);
            let optional: Vec<&(&str, &str, &str, &str)> = OPTIONAL.iter().filter(|(s, ..)| *s == name).collect();
            let mut write = format!("fn lw_{name}(v: {name}) {{\n");
            let mut read = format!("fn lr_{name}() -> {name} {{\n    var v: {name};\n");
            if !optional.is_empty() {
                // Which of the members only some values carry this one does.
                write.push_str("    var carried = 0u;\n");
                for (k, (_, member, condition, _)) in optional.iter().enumerate() {
                    assert!(members.iter().any(|(m, _)| m == member), "{name} has no member {member}");
                    write.push_str(&format!("    if ({condition}) {{ carried |= {}u; }}\n", 1u32 << k));
                }
                write.push_str("    lw_u(carried);\n");
                read.push_str("    let carried = lr_u();\n");
            }
            for (member, ty) in &members {
                match optional.iter().position(|(_, m, ..)| m == member) {
                    Some(k) => {
                        let bit = 1u32 << k;
                        write.push_str(&format!("    if ((carried & {bit}u) != 0u) {{\n"));
                        self.write(&format!("v.{member}"), ty, &mut write, "        ");
                        write.push_str("    }\n");
                        read.push_str(&format!("    if ((carried & {bit}u) != 0u) {{\n"));
                        self.read(&format!("v.{member}"), ty, &mut read, "        ");
                        read.push_str(&format!("    }} else {{\n        {}\n    }}\n", optional[k].3));
                    }
                    None => {
                        self.write(&format!("v.{member}"), ty, &mut write, "    ");
                        self.read(&format!("v.{member}"), ty, &mut read, "    ");
                    }
                }
            }
            write.push_str("}\n");
            read.push_str("    return v;\n}\n");
            out.push_str(&write);
            out.push_str(&read);
        }
        out
    }
}

/// The words a lane's kept variables can take at most: its flags and every
/// group.
pub fn state_words(source: &str) -> u32 {
    let structs = structs(source);
    let codecs = Codecs { structs: &structs, wanted: Vec::new() };
    1 + KEPT.iter().map(|(_, _, ty, _)| codecs.words(ty)).sum::<u32>()
}

/// The words a lane's mailbox takes: the request it leaves for the
/// programs, and the answer written over it.
pub fn mailbox_words(source: &str) -> u32 {
    let structs = structs(source);
    let codecs = Codecs { structs: &structs, wanted: Vec::new() };
    let request: u32 = REQUEST.iter().map(|(_, ty)| codecs.words(ty)).sum();
    request.max(codecs.words("ProgShaded"))
}

/// `source` with the lanes' placeholders written out: `//#lanes codecs`
/// (the module's codec functions and the sizes), `//#lanes save` (the kept
/// variables written, where a lane leaves), `//#lanes load path` and
/// `//#lanes load segment` (read back where a lane is taken up),
/// `//#lanes request` and `//#lanes take request` (the mailbox's request,
/// written where a lane leaves for the programs and read by them).
pub fn expand(source: &str) -> String {
    if !source.contains("//#lanes ") {
        return source.to_string();
    }
    let structs = structs(source);
    let mut codecs = Codecs { structs: &structs, wanted: Vec::new() };
    let indent_of = |line: &str| line[..line.len() - line.trim_start().len()].to_string();
    let mut out = String::with_capacity(source.len() * 2);
    let mut codec_at = None;
    for line in source.lines() {
        let trimmed = line.trim();
        let indent = indent_of(line);
        match trimmed {
            "//#lanes codecs" => {
                codec_at = Some(out.len());
            }
            "//#lanes save" | "//#lanes save path" | "//#lanes save vertex" => {
                // Leaving as a segment sets out, the segment's own variables
                // are not declared yet, and the next pipeline sets it out;
                // leaving at the vertex, only what the vertex reads of them.
                let sets_out = trimmed.ends_with(" path");
                let vertex = trimmed.ends_with(" vertex");
                out.push_str(&format!("{indent}var lane_flags = {}u;\n", if sets_out { SETS_OUT } else { 0 }));
                for (bit, condition, path_level) in GROUPS {
                    if *path_level || !sets_out {
                        out.push_str(&format!("{indent}if ({condition}) {{ lane_flags |= {bit}u; }}\n"));
                    }
                }
                out.push_str(&format!("{indent}lw_u(lane_flags);\n"));
                let scopes: &[Scope] = if sets_out {
                    &[Scope::Path, Scope::Private]
                } else if vertex {
                    &[Scope::Path, Scope::Private, Scope::Vertex]
                } else {
                    &[Scope::Path, Scope::Private, Scope::Segment, Scope::Vertex]
                };
                for scope in scopes {
                    write_group(&mut codecs, *scope, &mut out, &indent, true);
                }
            }
            "//#lanes load path" => {
                out.push_str(&format!("{indent}lane_flags = lr_u();\n"));
                write_group(&mut codecs, Scope::Path, &mut out, &indent, false);
                write_group(&mut codecs, Scope::Private, &mut out, &indent, false);
            }
            "//#lanes load segment" => {
                write_group(&mut codecs, Scope::Segment, &mut out, &indent, false);
                write_group(&mut codecs, Scope::Vertex, &mut out, &indent, false);
            }
            "//#lanes load vertex" => {
                write_group(&mut codecs, Scope::Vertex, &mut out, &indent, false);
            }
            "//#lanes request" => {
                for (expr, ty) in REQUEST {
                    codecs.write(expr, ty, &mut out, &indent);
                }
            }
            "//#lanes take request" => {
                for (expr, ty) in REQUEST {
                    codecs.read(&format!("rq_{}", expr.replace('.', "_")), ty, &mut out, &indent);
                }
            }
            _ => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    // The answer, written and read whole.
    codecs.want("ProgShaded");
    let mut functions = codecs.functions();
    functions.push_str(&format!("const LANE_STATE_WORDS: u32 = {}u;\n", state_words(source)));
    functions.push_str(&format!("const LANE_MAILBOX_WORDS: u32 = {}u;\n", mailbox_words(source)));
    functions.push_str(&format!("const LANE_SETS_OUT: u32 = {SETS_OUT}u;\n"));
    let at = codec_at.expect("the transport has a //#lanes codecs line");
    out.insert_str(at, &functions);
    out
}

/// Statements writing (or reading) the kept variables of `scope`, each
/// group's behind its bit.
fn write_group(codecs: &mut Codecs, scope: Scope, out: &mut String, indent: &str, writing: bool) {
    let mut open: Option<u32> = None;
    for (s, name, ty, group) in KEPT {
        if *s != scope {
            continue;
        }
        if open != Some(*group) {
            if open.is_some_and(|g| g != 0) {
                out.push_str(&format!("{indent}}}\n"));
            }
            if *group != 0 {
                out.push_str(&format!("{indent}if ((lane_flags & {group}u) != 0u) {{\n"));
            }
            open = Some(*group);
        }
        let inner = if *group != 0 { format!("{indent}    ") } else { indent.to_string() };
        if writing {
            codecs.write(name, ty, out, &inner);
        } else {
            codecs.read(name, ty, out, &inner);
        }
    }
    if open.is_some_and(|g| g != 0) {
        out.push_str(&format!("{indent}}}\n"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kept_struct_is_declared_and_its_codecs_are_written() {
        let source = crate::shader::split_source("transport");
        assert!(source.contains("fn lw_PathState(v: PathState)"), "the codecs are written into the transport");
        assert!(source.contains("fn lr_ProgShaded() -> ProgShaded"));
        assert!(!source.contains("//#lanes "), "no placeholder is left");
        let words = state_words(&source);
        assert!(words > 200 && words < 4096, "a lane keeps {words} words");
    }

    #[test]
    fn a_struct_is_read_from_its_declaration() {
        let s = structs("\nstruct A {\n    x: f32, // a comment\n    y: array<vec3<f32>, 2>,\n    b: bool,\n};\n");
        assert_eq!(s.len(), 1);
        let codecs = Codecs { structs: &s, wanted: Vec::new() };
        assert_eq!(codecs.words("A"), 1 + 6 + 1);
    }
}
