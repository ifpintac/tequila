//! What a person meets first at a terminal: the version, a project given on
//! its own, and an error they can read.

use std::process::{Command, Output};

fn tequila(folder: &std::path::Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tequila")).current_dir(folder).args(args).output().expect("the renderer runs")
}

fn scratch(name: &str) -> std::path::PathBuf {
    let folder = std::env::temp_dir().join(format!("tequila-command-line-{name}-{}", std::process::id()));
    std::fs::remove_dir_all(&folder).ok();
    std::fs::create_dir_all(&folder).unwrap();
    folder
}

#[test]
fn it_says_its_version() {
    let out = tequila(&std::env::temp_dir(), &["--version"]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("tequila "), "{out:?}");
}

#[test]
fn a_project_needs_no_flag() {
    let folder = scratch("bare");
    let mut document = tequila_scene::demo::demo_document(tequila_scene::demo::DemoMaterial::Plastic, 0.3);
    (document.render.width, document.render.height) = (40, 24);
    tequila_format::save(&folder.join("my shoe.tequila"), &document, &Default::default()).unwrap();
    let out = tequila(&folder, &["my shoe.tequila", "-o", "shoe.png", "-s", "2"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    // The project's own size: the file was opened, not the demo scene.
    let bytes = std::fs::read(folder.join("shoe.png")).unwrap();
    assert_eq!((&bytes[16..20], &bytes[20..24]), (&40u32.to_be_bytes()[..], &24u32.to_be_bytes()[..]));
    std::fs::remove_dir_all(&folder).ok();
}

#[test]
fn a_mistake_is_answered_in_two_lines() {
    let folder = scratch("mistakes");
    for (args, says) in [
        (&["--colour", "red"][..], "unknown option \"--colour\""),
        (&["my", "shoe.tequila"][..], "quotes"),
        (&["-o", "shoe.exr"][..], ".png or .jpg"),
    ] {
        let out = tequila(&folder, args);
        let error = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{error}");
        assert!(error.contains(says) && error.contains("--help"), "{error}");
        assert!(error.lines().count() <= 2, "{error}");
    }
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0, "nothing was written");
    std::fs::remove_dir_all(&folder).ok();
}

/// `tequila`, as the installer and the Render window set it up, renders: on
/// Windows through its batch file, elsewhere through a shell script, with
/// spaces in the names it is given and in the folder it is in.
#[test]
fn the_short_command_renders() {
    use tequila_format::short_command::{install, remove};
    let folder = scratch("short name");
    let mut document = tequila_scene::demo::demo_document(tequila_scene::demo::DemoMaterial::Plastic, 0.3);
    (document.render.width, document.render.height) = (24, 40);
    tequila_format::save(&folder.join("my shoe.tequila"), &document, &Default::default()).unwrap();
    let program = std::path::Path::new(env!("CARGO_BIN_EXE_tequila"));
    let place = folder.join("bin").join(if cfg!(windows) { "tequila.cmd" } else { "tequila" });
    install(&place, program).unwrap();
    let out = Command::new(&place).current_dir(&folder).args(["my shoe.tequila", "-o", "my picture.png", "-s", "2"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(folder.join("my picture.png").is_file());
    // A mistake's exit code comes back through it, for a script to see.
    assert_eq!(Command::new(&place).arg("--colour").output().unwrap().status.code(), Some(2));
    assert_eq!(remove(&place, program), Ok(true));
    std::fs::remove_dir_all(&folder).ok();
}
