//! The read-only tables every kernel shares, bound at `@group(1)`.
//!
//! A kernel's own data is `@group(0)`; the tables are the same for every
//! kernel and every frame, uploaded once per device: the Sobol′ sampler's
//! byte tables (`tequila_core::sobol::byte_tables`), the GGX energy tables
//! (`tequila_materials::energy::GgxEnergyTable::raw`) and the sheen's
//! (`tequila_materials::lobes::sheen::raw_tables`), the very numbers the
//! processor reads, so the two draw the same samples and compensate and
//! fuzz their lobes alike.

use wgpu::util::DeviceExt;

/// `@group(1) @binding(0)`: every table, end to end, as 32-bit words
/// (`tables.wgsl`). One buffer rather than one a table: Metal gives a
/// kernel 31 buffers and wgpu keeps two, which the transport kernel had
/// outgrown (`docs/07` §2.6).
pub const TABLES_BINDING: u32 = 0;
/// Where `tables.wgsl` expects the Sobol′ tables (`[dimension][byte][value]`,
/// flattened), the energy tables and the sheen's to start, in words.
pub const TABLES_SOBOL: usize = 0;
pub const TABLES_ENERGY: usize = 4096;
pub const TABLES_SHEEN: usize = 55904;

/// Where `energy.wgsl` expects each energy table to start, from
/// `TABLES_ENERGY`.
pub const ENERGY_OFFSETS: [usize; 8] = [0, 1024, 2048, 2080, 2112, 2144, 18528, 19040];
/// Where `sheen.wgsl` expects the fitted tables and the averages to start,
/// and where the averages end, from `TABLES_SHEEN`.
pub const SHEEN_OFFSETS: [usize; 3] = [0, 3072, 3104];

/// The tables, on one device.
#[derive(Clone)]
pub struct Tables {
    pub words: wgpu::Buffer,
    pub layout: wgpu::BindGroupLayout,
    pub bind_group: wgpu::BindGroup,
}

/// The tables' words, in `tables.wgsl`'s order.
pub fn words() -> Vec<u32> {
    let mut words: Vec<u32> = Vec::new();
    assert_eq!(words.len(), TABLES_SOBOL);
    words.extend(
        tequila_core::sobol::byte_tables()
            .iter()
            .flat_map(|dimension| dimension.iter().flat_map(|byte| byte.iter().copied())),
    );
    assert_eq!(words.len(), TABLES_ENERGY, "tables.wgsl expects the energy tables elsewhere");
    let raw = tequila_materials::energy::table().raw();
    for (i, ((name, length), values)) in tequila_materials::energy::ENERGY_TABLE_LAYOUT.iter().zip(raw).enumerate() {
        assert_eq!(words.len() - TABLES_ENERGY, ENERGY_OFFSETS[i], "energy.wgsl expects {name} elsewhere");
        assert_eq!(values.len(), *length, "{name} is not the length its layout says");
        words.extend(values.iter().map(|v| v.to_bits()));
    }
    assert_eq!(words.len(), TABLES_SHEEN, "tables.wgsl expects the sheen's tables elsewhere");
    let (fitted, averages) = tequila_materials::lobes::sheen::raw_tables();
    for (i, (name, values)) in [("the fitted tables", fitted), ("the average albedos", averages)].into_iter().enumerate() {
        assert_eq!(words.len() - TABLES_SHEEN, SHEEN_OFFSETS[i], "sheen.wgsl expects {name} elsewhere");
        assert_eq!(values.len(), SHEEN_OFFSETS[i + 1] - SHEEN_OFFSETS[i], "sheen.wgsl expects {name} to be another length");
        words.extend(values.iter().map(|v| v.to_bits()));
    }
    words
}

impl Tables {
    pub fn new(device: &wgpu::Device) -> Tables {
        let words = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("tables"),
            contents: bytemuck::cast_slice(&words()),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("tables"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: TABLES_BINDING,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("tables"),
            layout: &layout,
            entries: &[wgpu::BindGroupEntry { binding: TABLES_BINDING, resource: words.as_entire_binding() }],
        });
        Tables { words, layout, bind_group }
    }
}

#[cfg(test)]
mod tests {
    /// The tables are where `tables.wgsl` says, without a card.
    #[test]
    fn the_tables_are_where_the_kernel_reads_them() {
        let words = super::words();
        assert_eq!(words.len(), super::TABLES_SHEEN + super::SHEEN_OFFSETS[2]);
        let wgsl = include_str!("wgsl/tables.wgsl");
        for (name, at) in [("TABLES_SOBOL", super::TABLES_SOBOL), ("TABLES_ENERGY", super::TABLES_ENERGY), ("TABLES_SHEEN", super::TABLES_SHEEN)] {
            assert!(wgsl.contains(&format!("const {name}: u32 = {at}u;")), "tables.wgsl puts {name} elsewhere than {at}");
        }
    }
}
