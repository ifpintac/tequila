//! `--frames` renders a project's turntable a numbered image a frame, and
//! leaves out a frame already rendered, so a run stopped halfway is
//! finished by running it again.
//!
//! The binary itself, as `headless_lighting.rs` runs it: the numbering and
//! the skipping are in the glue between the flags and the files.

use std::path::PathBuf;
use std::process::Command;

fn scratch() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tequila-frames-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a scratch directory");
    dir
}

/// A demo project turning all the way round in four frames.
fn turntable(dir: &std::path::Path) -> PathBuf {
    let mut document = tequila_scene::demo::demo_document(tequila_scene::demo::DemoMaterial::Plastic, 0.3);
    document.animation = Some(tequila_scene::animation::Animation::turntable(4, 24.0, 360.0));
    let path = dir.join("turntable.tequila");
    tequila_format::save(&path, &document, &Default::default()).expect("the project saves");
    path
}

fn run(project: &std::path::Path, output: &std::path::Path, frames: &str) -> String {
    let result = Command::new(env!("CARGO_BIN_EXE_tequila"))
        .arg("-i")
        .arg(project)
        .arg("-o")
        .arg(output)
        .args(["-w", "32", "-h", "24", "-s", "2", "--no-denoise", "--frames", frames])
        .output()
        .expect("the renderer runs");
    assert!(result.status.success(), "the renderer failed: {}", String::from_utf8_lossy(&result.stderr));
    String::from_utf8_lossy(&result.stdout).into_owned()
}

#[test]
fn frames_are_numbered_and_a_rendered_one_is_skipped() {
    let dir = scratch();
    let project = turntable(&dir);
    let output = dir.join("turn.png");
    run(&project, &output, "0-3");
    let frame = |n: u32| dir.join(format!("turn_{n:04}.png"));
    for n in 0..4 {
        assert!(frame(n).is_file(), "frame {n} was not written as {}", frame(n).display());
    }
    assert!(!frame(4).exists(), "a frame past the turntable's last");

    // One taken away, and the same run again: only it is rendered.
    std::fs::remove_file(frame(2)).unwrap();
    let said = run(&project, &output, "0-3");
    assert!(frame(2).is_file(), "the missing frame was not rendered again");
    assert_eq!(said.matches("is already there").count(), 3, "{said}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// An assembly coming apart over five frames and back together, as the
/// Snapshots tab makes it: rendered with `--frames`, the first and last
/// frames are the assembly together, pixel for pixel, the middle one is
/// apart; and a frame rendered by itself, in a run of its own, is the same
/// image as when it was rendered among the others - each frame is posed
/// from the project, not from the frame before it.
#[test]
fn an_exploded_view_renders_the_same_frame_whichever_frames_come_with_it() {
    use tequila_scene::animation::{parts_to_explode, plan_moves, Animation, Direction};
    // A folder of its own: `scratch` empties the one the turntable's test
    // is using, and the two run at once.
    let dir = std::env::temp_dir().join(format!("tequila-exploded-frames-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut document = tequila_scene::demo::small_assembly();
    let moves = plan_moves(&document, &parts_to_explode(&document, &[]), Direction::Outward, 0.5);
    assert_eq!(moves.len(), 3);
    document.animation = Some(Animation::exploded(5, 24.0, moves, true));
    let project = dir.join("exploded.tequila");
    tequila_format::save(&project, &document, &Default::default()).expect("the project saves");

    let output = dir.join("apart.png");
    run(&project, &output, "0-4");
    // The pixels, not the file: a file may say when it was made.
    let frame = |n: u32| {
        let file = std::fs::File::open(dir.join(format!("apart_{n:04}.png"))).unwrap_or_else(|_| panic!("frame {n} was not written"));
        let mut reader = png::Decoder::new(std::io::BufReader::new(file)).read_info().expect("a PNG");
        let mut pixels = vec![0; reader.output_buffer_size()];
        reader.next_frame(&mut pixels).expect("its pixels");
        pixels
    };
    assert!(frame(0) == frame(4), "together at the first and the last, yet the pictures differ");
    assert!(frame(0) != frame(2), "the middle frame is not apart");
    let middle = frame(2);
    std::fs::remove_file(dir.join("apart_0002.png")).unwrap();
    run(&project, &output, "2");
    assert!(frame(2) == middle, "frame 2 rendered alone differs from frame 2 rendered after 0 and 1");
    let _ = std::fs::remove_dir_all(&dir);
}
