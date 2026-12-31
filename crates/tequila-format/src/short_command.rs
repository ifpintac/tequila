//! `tequila`, typed in any terminal.
//!
//! The command-line renderer sits inside the application - on a Mac at
//! `/Applications/Tequila.app/Contents/MacOS/tequila-cli` - and nobody types
//! that twice. This puts a two-line script named `tequila` in a folder every
//! terminal already looks in, which starts it.
//!
//! A script, not a link: the renderer finds its libraries, materials and
//! Cycles beside the program it runs as, and through a link it would look
//! beside the link. And a folder already on the PATH, not a new entry in it:
//! nothing of the person's own - a shell profile, the registry - is edited,
//! and removing the command is deleting one file.
//!
//! | System | Where | Asks for a password |
//! |---|---|---|
//! | Windows | `%LOCALAPPDATA%\Microsoft\WindowsApps`, on every user's PATH | no |
//! | macOS | `/usr/local/bin`, in `/etc/paths` | when the folder is the system's |
//! | Linux | `~/.local/bin` | no |
//!
//! Another program's `tequila` is never replaced: only a file carrying
//! [`MARK`] is Tequila's own.

use std::path::{Path, PathBuf};

/// The line that makes a script Tequila's own, to be updated or removed.
const MARK: &str = "Tequila's command line, set up by Tequila";

/// What typing `tequila` does on this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// Nothing yet.
    Missing,
    /// Starts the program asked about.
    Ready,
    /// Starts another copy of Tequila: an older one, or one since moved.
    Another,
    /// Belongs to another program, and is left alone.
    Taken,
}

/// The file `tequila` is, or would be. `None` without a home folder.
pub fn place() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("Microsoft").join("WindowsApps").join("tequila.cmd"))
    } else if cfg!(target_os = "macos") {
        Some(PathBuf::from("/usr/local/bin/tequila"))
    } else {
        std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".local").join("bin").join("tequila"))
    }
}

/// What the file at `place` does, for `program`.
pub fn status(place: &Path, program: &Path) -> Status {
    // Not `exists`: a link to a program since deleted is still in the way.
    if std::fs::symlink_metadata(place).is_err() {
        return Status::Missing;
    }
    let Ok(text) = std::fs::read(place) else { return Status::Taken };
    let text = String::from_utf8_lossy(&text);
    if !text.contains(MARK) {
        return Status::Taken;
    }
    match script(program) {
        Ok(wanted) if wanted == text => Status::Ready,
        _ => Status::Another,
    }
}

/// Make `tequila` start `program`. Asks nothing of the person except, on a
/// Mac whose `/usr/local/bin` is the system's, macOS's own password dialog -
/// so call it away from the thread that draws.
pub fn install(place: &Path, program: &Path) -> Result<(), String> {
    if let Some(why) = passing(program) {
        return Err(why.into());
    }
    let text = script(program)?;
    match status(place, program) {
        Status::Ready => return Ok(()),
        Status::Taken => return Err(format!("{} belongs to another program, so it was left alone", place.display())),
        Status::Missing | Status::Another => {}
    }
    match write(place, &text) {
        Err(e) if cfg!(target_os = "macos") && e.kind() == std::io::ErrorKind::PermissionDenied => as_administrator(&write_line(place, &text)),
        other => other.map_err(|e| format!("{}: {e}", place.display())),
    }
}

/// Take the command away again, when it starts `program`; whether it did.
/// Uninstalling one copy leaves the command of another, a portable one say.
pub fn remove(place: &Path, program: &Path) -> Result<bool, String> {
    if status(place, program) != Status::Ready {
        return Ok(false);
    }
    match std::fs::remove_file(place) {
        Err(e) if cfg!(target_os = "macos") && e.kind() == std::io::ErrorKind::PermissionDenied => {
            as_administrator(&format!("rm -f {}", quoted(&place.to_string_lossy())))?;
        }
        other => other.map_err(|e| format!("{}: {e}", place.display()))?,
    }
    Ok(true)
}

/// A program that will not be where it is tomorrow: run from the disk image
/// it came on, or from the hidden folder macOS runs a downloaded copy in.
fn passing(program: &Path) -> Option<&'static str> {
    let text = program.to_string_lossy();
    (cfg!(target_os = "macos") && (text.starts_with("/Volumes/") || text.contains("/AppTranslocation/")))
        .then_some("move Tequila to the Applications folder and open it from there first")
}

fn write(place: &Path, text: &str) -> std::io::Result<()> {
    if let Some(folder) = place.parent() {
        std::fs::create_dir_all(folder)?;
    }
    std::fs::write(place, text)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(place, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

/// The same writing as a line of shell, for the administrator to run. The
/// text goes in the line itself rather than through a file on the way, which
/// something else could change between the two.
fn write_line(place: &Path, text: &str) -> String {
    let folder = place.parent().unwrap_or(Path::new("/"));
    let (folder, place) = (quoted(&folder.to_string_lossy()), quoted(&place.to_string_lossy()));
    format!("mkdir -p {folder} && printf %s {} > {place} && chmod 755 {place}", quoted(text))
}

/// Run a line of shell once the person has given macOS an administrator's
/// password. Tequila sees neither the dialog nor the password.
fn as_administrator(line: &str) -> Result<(), String> {
    let out = std::process::Command::new("/usr/bin/osascript").arg("-e").arg(administrator_script(line)).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(());
    }
    let error = String::from_utf8_lossy(&out.stderr);
    // -128 is macOS's "User canceled".
    Err(if error.contains("-128") { "cancelled, so nothing was changed".into() } else { error.trim().to_string() })
}

fn administrator_script(line: &str) -> String {
    let line = line.replace('\\', "\\\\").replace('"', "\\\"");
    format!("do shell script \"{line}\" with prompt \"Tequila wants to add the short command, tequila.\" with administrator privileges")
}

/// The script itself.
fn script(program: &Path) -> Result<String, String> {
    let program = program.to_str().ok_or("Tequila's own folder has a name the script cannot hold")?;
    if cfg!(windows) {
        windows_script(program, std::env::var("LOCALAPPDATA").ok().as_deref())
    } else {
        Ok(format!("#!/bin/sh\n# {MARK}: safe to delete.\nexec {} \"$@\"\n", quoted(program)))
    }
}

/// A batch file is read in the console's own code page, where a name in
/// another alphabet comes out as something else. The folder most likely to
/// hold one is the person's own, so it is named by its variable.
fn windows_script(program: &str, local: Option<&str>) -> Result<String, String> {
    let inside = local.filter(|l| !l.is_empty()).and_then(|local| {
        let start = program.get(..local.len())?;
        let rest = &program[local.len()..];
        (start.eq_ignore_ascii_case(local) && rest.starts_with('\\')).then_some(rest)
    });
    let escaped = |text: &str| text.replace('%', "%%");
    let named = match inside {
        Some(rest) => format!("%LOCALAPPDATA%{}", escaped(rest)),
        None => escaped(program),
    };
    if !named.is_ascii() {
        return Err("Tequila's folder has letters a Windows command file cannot hold: use the full path instead".into());
    }
    Ok(format!("@echo off\r\nrem {MARK}: safe to delete.\r\n\"{named}\" %*\r\n"))
}

/// `text` as one word of a POSIX shell.
pub fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("tequila-short-command-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&folder).ok();
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn the_command_is_made_kept_up_to_date_and_taken_away() {
        let folder = scratch("round");
        let place = folder.join("bin").join("tequila");
        let (old, new) = (folder.join("old").join("tequila-cli"), folder.join("new").join("tequila-cli"));
        assert_eq!(status(&place, &old), Status::Missing);
        install(&place, &old).unwrap();
        assert_eq!(status(&place, &old), Status::Ready);
        // Tequila moved, or a second copy asks.
        assert_eq!(status(&place, &new), Status::Another);
        install(&place, &new).unwrap();
        assert_eq!(status(&place, &new), Status::Ready);
        assert_eq!(remove(&place, &old), Ok(false));
        assert_eq!(remove(&place, &new), Ok(true));
        assert_eq!(status(&place, &new), Status::Missing);
        assert_eq!(remove(&place, &new), Ok(false));
        std::fs::remove_dir_all(&folder).ok();
    }

    #[test]
    fn another_programs_tequila_is_left_alone() {
        let folder = scratch("taken");
        let place = folder.join("tequila");
        std::fs::write(&place, "#!/bin/sh\necho a drink\n").unwrap();
        assert_eq!(status(&place, Path::new("/x/tequila-cli")), Status::Taken);
        assert!(install(&place, Path::new("/x/tequila-cli")).unwrap_err().contains("another program"));
        assert_eq!(remove(&place, Path::new("/x/tequila-cli")), Ok(false));
        assert_eq!(std::fs::read_to_string(&place).unwrap(), "#!/bin/sh\necho a drink\n");
        std::fs::remove_dir_all(&folder).ok();
    }

    /// Run for real: spaces, quotes and braces reach the program as typed,
    /// and so does its answer.
    #[cfg(unix)]
    #[test]
    fn what_is_typed_reaches_the_program_whole() {
        use std::os::unix::fs::PermissionsExt;
        let folder = scratch("typed");
        let program = folder.join("it's $HOME").join("tequila-cli");
        std::fs::create_dir_all(program.parent().unwrap()).unwrap();
        std::fs::write(&program, "#!/bin/sh\nfor a in \"$@\"; do echo \"[$a]\"; done\nexit 3\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let typed = ["-i", "my shoe's.tequila", "-o", "{view} $x.png"];
        let answer = "[-i]\n[my shoe's.tequila]\n[-o]\n[{view} $x.png]\n";

        let place = folder.join("tequila");
        install(&place, &program).unwrap();
        let out = std::process::Command::new(&place).args(typed).output().unwrap();
        assert_eq!((String::from_utf8_lossy(&out.stdout).as_ref(), out.status.code()), (answer, Some(3)));

        // The administrator's way writes the same file.
        let other = folder.join("a folder").join("tequila");
        let line = write_line(&other, &script(&program).unwrap());
        assert!(std::process::Command::new("/bin/sh").arg("-c").arg(line).status().unwrap().success());
        assert_eq!(status(&other, &program), Status::Ready);
        let out = std::process::Command::new(&other).args(typed).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), answer);
        std::fs::remove_dir_all(&folder).ok();
    }

    /// AppleScript reads the line back as it was, without asking anyone for
    /// a password: the same script, minus the administrator.
    #[cfg(target_os = "macos")]
    #[test]
    fn applescript_carries_the_line_unchanged() {
        let folder = scratch("applescript");
        let place = folder.join("it's \"here\"").join("tequila");
        let program = Path::new("/Applications/Tequila \"2\".app/Contents/MacOS/tequila-cli");
        let whole = administrator_script(&write_line(&place, &script(program).unwrap()));
        let plain = whole.split(" with prompt ").next().unwrap();
        let out = std::process::Command::new("/usr/bin/osascript").arg("-e").arg(plain).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(status(&place, program), Status::Ready);
        std::fs::remove_dir_all(&folder).ok();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_copy_on_its_disk_image_is_asked_to_move_first() {
        let folder = scratch("passing");
        for program in ["/Volumes/Tequila/Tequila.app/Contents/MacOS/tequila-cli", "/private/var/folders/x/AppTranslocation/y/d/Tequila.app/Contents/MacOS/tequila-cli"] {
            assert!(install(&folder.join("tequila"), Path::new(program)).unwrap_err().contains("Applications"));
        }
        assert!(!folder.join("tequila").exists());
        std::fs::remove_dir_all(&folder).ok();
    }

    /// Checked everywhere, though only Windows runs it.
    #[test]
    fn a_windows_script_names_the_persons_folder_by_its_variable() {
        let local = r"C:\Users\Zoë\AppData\Local";
        let text = windows_script(r"C:\Users\Zoë\AppData\Local\Programs\Tequila\tequila-cli.exe", Some(local)).unwrap();
        assert!(text.contains("\"%LOCALAPPDATA%\\Programs\\Tequila\\tequila-cli.exe\" %*\r\n"), "{text}");
        let text = windows_script(r"D:\100% renders\tequila-cli.exe", Some(local)).unwrap();
        assert!(text.contains("\"D:\\100%% renders\\tequila-cli.exe\" %*\r\n"), "{text}");
        // A neighbour's folder that starts the same is not inside it.
        let text = windows_script(r"C:\Users\Zo\AppData\Local2\tequila-cli.exe", Some(r"C:\Users\Zo\AppData\Local")).unwrap();
        assert!(!text.contains("LOCALAPPDATA"), "{text}");
        assert!(windows_script(r"D:\Tëquila\tequila-cli.exe", Some(local)).is_err());
    }
}
