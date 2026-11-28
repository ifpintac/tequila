// The read-only tables every kernel shares, in one buffer at @group(1)
// @binding(0) (tables.rs): the Sobol' sampler's byte tables, then the GGX
// energy tables, then the sheen's, each as 32-bit words. One buffer and not
// three, because Metal gives a kernel 31 buffers and wgpu keeps two of them
// (the transport kernel's bindings are counted in wgsl_modules.rs).

@group(1) @binding(0) var<storage, read> shared_tables: array<u32>;

// Where each part starts, in words (tables.rs checks).
const TABLES_SOBOL: u32 = 0u;
const TABLES_ENERGY: u32 = 4096u;
const TABLES_SHEEN: u32 = 55904u;

fn energy_table(i: u32) -> f32 {
    return bitcast<f32>(shared_tables[TABLES_ENERGY + i]);
}

fn sheen_table(i: u32) -> f32 {
    return bitcast<f32>(shared_tables[TABLES_SHEEN + i]);
}
