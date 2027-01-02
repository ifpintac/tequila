//! Where the tests of a picture have Cycles draw it: on the processor, or on
//! the device `TEQUILA_TEST_CYCLES_DEVICE` names ("METAL", "OPTIX", "CUDA").
//! GitHub's computers have no Cycles, so what a graphics card makes of it is
//! seen only where somebody runs these on one.

pub fn device() -> String {
    std::env::var("TEQUILA_TEST_CYCLES_DEVICE").unwrap_or_else(|_| "CPU".to_string())
}
