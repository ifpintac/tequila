//! `--device gpu` and what this computer keeps about its graphics card.
//!
//! A card of a kind Tequila has not been tried on draws a small picture first,
//! and the processor draws it too; whether the two agree is kept, and the
//! application reads it as well. A scene that asks for something the card
//! cannot draw yet is no test of the card: its picture is another one however
//! right the card is.
//!
//! The program itself is run, since the fault was between its parts. Where
//! there is no card it can use there is nothing to keep, and where the card is
//! of a kind already tried nothing is compared: both hold here too.

use std::path::{Path, PathBuf};
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("tequila-card-verdicts-{name}-{}", std::process::id()));
    std::fs::remove_dir_all(&folder).ok();
    std::fs::create_dir_all(&folder).unwrap();
    folder
}

/// Every verdict (`*.known`) kept anywhere under `folder`.
fn verdicts(folder: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(verdicts(&path));
        } else if path.extension().is_some_and(|e| e == "known") {
            found.push(format!("{}: {}", path.display(), std::fs::read_to_string(&path).unwrap_or_default()));
        }
    }
    found
}

/// A scene the card cannot draw as the processor does leaves no verdict on
/// the card, and a person who named the card is told what it cannot draw.
/// Kept as wrong, the card was turned away from ordinary scenes afterwards, in
/// the application too (2027-01-02, an M3 Max).
#[test]
fn what_the_card_cannot_draw_yet_is_not_held_against_it() {
    let home = scratch("manifold");
    let picture = home.join("picture.png");
    let out = Command::new(env!("CARGO_BIN_EXE_tequila"))
        // The caches of each system, all in the scratch folder.
        .env("HOME", &home)
        .env("LOCALAPPDATA", &home)
        .env("XDG_CACHE_HOME", &home)
        .current_dir(&home)
        .args(["-m", "metal", "-r", "0.05", "-l", "performance", "--engine", "tequila", "--device", "gpu", "--no-denoise"])
        .args(["-w", "48", "-h", "30", "-s", "1", "--caustics-method", "manifold", "-o"])
        .arg(&picture)
        .output()
        .expect("the renderer runs");
    let (said, error) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert_eq!(verdicts(&home), Vec::<String>::new(), "{said}{error}");
    if out.status.success() {
        // A card already tried draws it, and says what it left out.
        assert!(picture.is_file() && error.contains("no manifold caustics"), "{said}{error}");
    } else if error.contains("can't make this picture") {
        assert!(error.contains("no manifold caustics") && error.contains("--device cpu"), "{said}{error}");
        assert!(!picture.exists(), "no picture was made");
    } else {
        // No card here that Tequila's renderer can use.
        assert!(error.contains("--device gpu:"), "{said}{error}");
        eprintln!("skipped: {}", error.trim());
    }
    std::fs::remove_dir_all(&home).ok();
}
