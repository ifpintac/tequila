//! A scene as the card takes it up (`crate::scene`): one whose parts carry
//! no UVs, and so no tangents, renders. Every parity scene has both, so none
//! of them showed that the empty tangents were bound as 12 bytes where the
//! kernel reads a `vec4` - wgpu refused the first dispatch (the demo scene's
//! render on the card in the application, `docs/07` R4.2).

use tequila_core::math::{vec3, Vec3};
use tequila_render_core::camera::Camera;
use tequila_render_core::framebuffer::Framebuffer;
use tequila_render_core::settings::IntegratorConfig;
use tequila_render_gpu::device::{self, Needs};
use tequila_render_gpu::transport::{FrameSettings, GpuRenderer};

#[test]
fn a_scene_without_uvs_renders() {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let scene = tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2);
    assert!(scene.meshes.iter().all(|m| m.tangents.is_empty()), "the demo scene's parts came to carry tangents: find another without");
    let renderer = GpuRenderer::new(gpu, &scene);
    let settings = FrameSettings {
        camera: Camera::look_at(vec3(2.0, 1.5, 3.0), vec3(0.0, 0.5, 0.0), Vec3::Y),
        config: IntegratorConfig::performance(),
        scene_seed: 0,
        reject_fireflies: true,
        clamp_direct: None,
        clamp_indirect: None,
    };
    let mut frame = Framebuffer::new(32, 24);
    renderer.render_pass(&mut frame, &settings, 2);
    assert_eq!(frame.min_samples(), 2);
    let lit = frame.pixels().iter().filter(|p| p.mean().max_component() > 0.0).count();
    assert!(lit > frame.pixels().len() / 2, "{lit} of {} pixels lit", frame.pixels().len());
}
