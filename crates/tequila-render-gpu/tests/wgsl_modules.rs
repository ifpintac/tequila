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
        translate(name, &shader::source(name), None);
    }
}

/// The transport kernel with every part and with none (`docs/07` R3's
/// variants, `features.wgsl`): its pipeline constants applied as wgpu
/// applies them, it still validates and translates for both.
#[test]
fn the_kernels_variants_compile_for_vulkan_and_metal() {
    let source = shader::source("transport");
    for (label, kernel) in [("all", KernelFeatures::ALL), ("none", KernelFeatures::NONE)] {
        translate(&format!("transport-{label}"), &source, Some(kernel));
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
    let source = shader::source("transport");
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
    eprintln!("the transport kernel binds {} buffers of Metal's {METAL_USABLE}", buffers.len());
    assert!(buffers.len() <= METAL_USABLE, "the transport kernel binds {} buffers, more than the {METAL_USABLE} a Mac gives it: {buffers:?}", buffers.len());
}

/// Parse, validate, apply the pipeline constants (each its default where
/// `kernel` is none, as a kernel built with no constants has them) and
/// write `source` out as SPIR-V and Metal.
fn translate(name: &str, source: &str, kernel: Option<KernelFeatures>) {
    let out = std::env::temp_dir().join("tequila-wgsl");
    std::fs::create_dir_all(&out).expect("a folder for the translations");
    let module = naga::front::wgsl::parse_str(source).unwrap_or_else(|e| panic!("{name}.wgsl does not parse:\n{}", e.emit_to_string(source)));
    let info = naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all())
        .validate(&module)
        .unwrap_or_else(|e| panic!("{name}.wgsl does not validate:\n{}", e.emit_to_string(source)));
    let constants: naga::back::PipelineConstants = kernel.map(|k| k.constants()).unwrap_or_default().into_iter().map(|(n, v)| (n.to_string(), v)).collect();
    let entry = kernel.map(|_| (naga::ShaderStage::Compute, "transport_main"));
    let (module, info) = naga::back::pipeline_constants::process_overrides(&module, &info, entry, &constants)
        .unwrap_or_else(|e| panic!("{name}.wgsl does not take its pipeline constants: {e}"));
    let spirv = naga::back::spv::write_vec(&module, &info, &naga::back::spv::Options::default(), None).unwrap_or_else(|e| panic!("{name}.wgsl has no SPIR-V: {e}"));
    std::fs::write(out.join(format!("{name}.spv")), bytemuck::cast_slice::<u32, u8>(&spirv)).expect("writes");
    let options = naga::back::msl::Options { lang_version: (2, 4), ..Default::default() };
    let (metal, _) = naga::back::msl::write_string(&module, &info, &options, &naga::back::msl::PipelineOptions::default())
        .unwrap_or_else(|e| panic!("{name}.wgsl has no Metal: {e}"));
    std::fs::write(out.join(format!("{name}.metal")), metal).expect("writes");
}
