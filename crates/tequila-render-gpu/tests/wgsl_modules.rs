//! Every WGSL module compiles, for Vulkan and for Metal, on any machine
//! (`docs/07` R2.1): naga validates it and writes it out as SPIR-V and as
//! Metal's shading language, so a shader that does not compile fails CI on
//! a machine with no graphics card. The translations are left in the
//! system's temporary folder, `tequila-wgsl`, to read.

use tequila_render_gpu::shader;
use tequila_render_gpu::variants::KernelFeatures;

#[test]
fn every_module_compiles_for_vulkan_and_metal() {
    for (name, _) in shader::MODULES {
        // The walk of a tree is only ever part of a scene's kernel, and a
        // render's passes, the kernel's own maths and the floor's light
        // gathered, of the transport's, as what reads and traces caustic
        // photons is.
        let source = match *name {
            "tree" => shader::walked_by_tree(&shader::source("scene")),
            "passes" => shader::passes_source("transport"),
            "maths" => shader::with_own_maths(&shader::source("transport")),
            "gather" => shader::gathered_source("transport"),
            "photon_map" | "photons" => shader::photons_source("transport", false),
            name => shader::source(name),
        };
        translate(name, &source, None);
    }
}

/// The transport kernel as a card without ray queries runs it (`docs/07`
/// R5.1), whole and split, with every part and with none: it asks for no ray
/// queries, and binds as many buffers as the other.
#[test]
fn the_walk_of_a_tree_compiles_for_vulkan_and_metal() {
    let (whole, split) = (shader::source("transport"), shader::split_source("transport"));
    let walked = [shader::walked_by_tree(&whole), shader::walked_by_tree(&split)];
    for (walked, queries) in walked.iter().zip([&whole, &split]) {
        assert!(!walked.contains("rayQuery") && !walked.contains("ray_query;") && !walked.contains("RAY_QUERY") && !walked.contains("RAY_FLAG"), "a ray query is left in the walk's kernel");
        assert_eq!(shader::bound_buffers(walked), shader::bound_buffers(queries));
    }
    for (label, kernel) in [("all", KernelFeatures::ALL), ("none", KernelFeatures::NONE)] {
        translate(&format!("transport-tree-{label}"), &walked[0], Some((kernel, 0, "transport_main")));
        for (stage, entry) in [(1, "stage_main"), (2, "program_main"), (3, "stage_main")] {
            translate(&format!("transport-tree-{label}-split{stage}"), &walked[1], Some((kernel, stage, entry)));
        }
    }
}

/// The kernel with its own sines, arcs and powers, for a card whose own are
/// loose, its path's flags as numbers and its turns counted: whole, split and with a render's passes, by a tree and not.
#[test]
fn the_kernel_with_its_own_maths_compiles_for_vulkan_and_metal() {
    let sources = [("whole", shader::source("transport"), 0, "transport_main"), ("shade", shader::split_source("transport"), 3, "stage_main"), ("passes", shader::passes_source("transport"), 0, "transport_main")];
    for (label, source, stage, entry) in sources {
        for (rays, source) in [("queries", source.clone()), ("tree", shader::walked_by_tree(&source))] {
            translate(&format!("transport-own-maths-{label}-{rays}"), &shader::made_over(&source), Some((KernelFeatures::ALL, stage, entry)));
        }
    }
}

/// The transport kernel with every part and with none (`docs/07` R3's
/// variants, `features.wgsl`): its pipeline constants applied as wgpu
/// applies them, it still validates and translates for both.
#[test]
fn the_kernels_variants_compile_for_vulkan_and_metal() {
    let source = shader::source("transport");
    for (label, kernel) in [("all", KernelFeatures::ALL), ("none", KernelFeatures::NONE)] {
        translate(&format!("transport-{label}"), &source, Some((kernel, 0, "transport_main")));
    }
}

/// The kernel that gathers the light the product sends onto the floor, with
/// ray queries and by a tree, with every part and with none, and with its
/// own maths.
#[test]
fn the_gathering_kernel_compiles_for_vulkan_and_metal() {
    let source = shader::gathered_source("transport");
    let walked = shader::walked_by_tree(&source);
    for (label, kernel) in [("all", KernelFeatures::ALL), ("none", KernelFeatures::NONE)] {
        translate(&format!("transport-gather-{label}"), &source, Some((kernel, 0, "gather_main")));
        translate(&format!("transport-gather-tree-{label}"), &walked, Some((kernel, 0, "gather_main")));
        translate(&format!("transport-gather-own-maths-{label}"), &shader::made_over(&walked), Some((kernel, 0, "gather_main")));
    }
}

/// The kernel that keeps a render's passes, with ray queries and by a tree,
/// with every part and with none.
#[test]
fn the_passes_kernel_compiles_for_vulkan_and_metal() {
    let source = shader::passes_source("transport");
    let walked = shader::walked_by_tree(&source);
    assert!(!walked.contains("rayQuery") && !walked.contains("ray_query;") && !walked.contains("RAY_QUERY") && !walked.contains("RAY_FLAG"), "a ray query is left in the walk's kernel");
    for (label, kernel) in [("all", KernelFeatures::ALL), ("none", KernelFeatures::NONE)] {
        translate(&format!("transport-passes-{label}"), &source, Some((kernel, 0, "transport_main")));
        translate(&format!("transport-passes-tree-{label}"), &walked, Some((kernel, 0, "transport_main")));
    }
}

/// The kernels that read caustic photons, with a render's passes and
/// without, and the one that traces them, with ray queries and by a tree,
/// with every part and with none, and with their own maths.
#[test]
fn the_photon_kernels_compile_for_vulkan_and_metal() {
    for (passes, entries) in [(false, &["transport_main", "photon_main"][..]), (true, &["transport_main"])] {
        let source = shader::photons_source("transport", passes);
        let walked = shader::walked_by_tree(&source);
        let which = if passes { "-passes" } else { "" };
        for entry in entries {
            for (label, kernel) in [("all", KernelFeatures::ALL), ("none", KernelFeatures::NONE)] {
                translate(&format!("transport-photons{which}-{entry}-{label}"), &source, Some((kernel, 0, entry)));
                translate(&format!("transport-photons{which}-{entry}-tree-{label}"), &walked, Some((kernel, 0, entry)));
                translate(&format!("transport-photons{which}-{entry}-own-maths-{label}"), &shader::made_over(&walked), Some((kernel, 0, entry)));
            }
        }
    }
}

/// The split's pipelines (`docs/07` D5): the trace, the programs and the
/// shade, each its entry point with its SPLIT_STAGE, with every part and
/// with none.
#[test]
fn the_split_compiles_for_vulkan_and_metal() {
    let source = shader::split_source("transport");
    for (label, kernel) in [("all", KernelFeatures::ALL), ("none", KernelFeatures::NONE)] {
        for (stage, entry) in [(1, "stage_main"), (2, "program_main"), (3, "stage_main")] {
            translate(&format!("transport-{label}-split{stage}"), &source, Some((kernel, stage, entry)));
        }
    }
}

/// The transport kernel fits in Metal's argument table. A Metal kernel has
/// 31 buffer slots, a ray-tracing scene taking one like any buffer, and
/// wgpu keeps two of them for itself (`wgpu-hal`'s `MAX_BUFFERS - 2`), so a
/// pipeline with more than 29 is refused on every Mac with a card - while
/// Vulkan takes it, and so does GitHub's Mac, which has no ray tracing and
/// skips the pictures. Counted here from the WGSL on any machine, so the
/// kernel cannot outgrow the Mac unseen (`docs/07` §2.6).
#[test]
fn the_transport_kernel_fits_metals_buffer_slots() {
    const METAL_USABLE: usize = 31 - 2;
    // The kernel as one pipeline, and split: the split's lanes are a buffer
    // more (`docs/07` D5), as a render's passes are.
    for (label, source) in [
        ("the transport kernel", shader::source("transport")),
        ("the transport kernel split", shader::split_source("transport")),
        ("the transport kernel with passes", shader::passes_source("transport")),
        ("the transport kernel gathering", shader::gathered_source("transport")),
        ("the transport kernel with photons", shader::photons_source("transport", false)),
        ("the transport kernel with photons and passes", shader::photons_source("transport", true)),
    ] {
        let module = naga::front::wgsl::parse_str(&source).expect("transport.wgsl parses");
        let buffers: Vec<String> = module
            .global_variables
            .iter()
            .filter(|(_, g)| g.binding.is_some())
            .filter(|(_, g)| match g.space {
                naga::AddressSpace::Storage { .. } | naga::AddressSpace::Uniform => true,
                naga::AddressSpace::Handle => matches!(module.types[g.ty].inner, naga::TypeInner::AccelerationStructure { .. }),
                _ => false,
            })
            .map(|(_, g)| g.name.clone().unwrap_or_default())
            .collect();
        eprintln!("{label} binds {} buffers of Metal's {METAL_USABLE}", buffers.len());
        assert!(buffers.len() <= METAL_USABLE, "{label} binds {} buffers, more than the {METAL_USABLE} a Mac gives it: {buffers:?}", buffers.len());
        assert_eq!(buffers.len(), shader::bound_buffers(&source), "{label}: shader::bound_buffers counts otherwise");
    }
}

/// Parse, validate, apply the pipeline constants (each its default where
/// `kernel` is none, as a kernel built with no constants has them; with the
/// split's pipeline and its entry point where it is given) and write
/// `source` out as SPIR-V and Metal.
fn translate(name: &str, source: &str, kernel: Option<(KernelFeatures, u32, &str)>) {
    let out = std::env::temp_dir().join("tequila-wgsl");
    std::fs::create_dir_all(&out).expect("a folder for the translations");
    let module = naga::front::wgsl::parse_str(source).unwrap_or_else(|e| panic!("{name}.wgsl does not parse:\n{}", e.emit_to_string(source)));
    let mut capabilities = naga::valid::Capabilities::all();
    if !source.contains("ray_query") {
        capabilities.remove(naga::valid::Capabilities::RAY_QUERY);
    }
    let info = naga::valid::Validator::new(naga::valid::ValidationFlags::all(), capabilities)
        .validate(&module)
        .unwrap_or_else(|e| panic!("{name}.wgsl does not validate:\n{}", e.emit_to_string(source)));
    let mut constants: naga::back::PipelineConstants = kernel.map(|(k, _, _)| k.constants()).unwrap_or_default().into_iter().map(|(n, v)| (n.to_string(), v)).collect();
    if let Some((_, stage @ 1.., _)) = kernel {
        constants.insert("SPLIT_STAGE".to_string(), stage as f64);
    }
    let entry = kernel.map(|(_, _, entry)| (naga::ShaderStage::Compute, entry));
    let (module, info) = naga::back::pipeline_constants::process_overrides(&module, &info, entry, &constants)
        .unwrap_or_else(|e| panic!("{name}.wgsl does not take its pipeline constants: {e}"));
    let spirv = naga::back::spv::write_vec(&module, &info, &naga::back::spv::Options::default(), None).unwrap_or_else(|e| panic!("{name}.wgsl has no SPIR-V: {e}"));
    std::fs::write(out.join(format!("{name}.spv")), bytemuck::cast_slice::<u32, u8>(&spirv)).expect("writes");
    let options = naga::back::msl::Options { lang_version: (2, 4), ..Default::default() };
    let (metal, _) = naga::back::msl::write_string(&module, &info, &options, &naga::back::msl::PipelineOptions::default())
        .unwrap_or_else(|e| panic!("{name}.wgsl has no Metal: {e}"));
    std::fs::write(out.join(format!("{name}.metal")), metal).expect("writes");
}
