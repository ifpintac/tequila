//! What a dropped folder holds for the Assistant, and what it does not.
//!
//! A folder somebody drops is a folder they mean, but seldom every file in
//! it: programs leave hidden files about, and a project folder may run to
//! thousands. So the walk is bounded, takes only the kinds that are read
//! ([`crate::reads`]), follows no links out of the folder, and gives an
//! account of the rest for the person to see before anything is sent.

use std::path::{Path, PathBuf};

/// How far a folder is gone through.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reach {
    /// The most files taken.
    pub files: usize,
    /// How many folders deep.
    pub depth: usize,
    /// The most entries looked at, whatever they are.
    pub entries: usize,
    /// The largest file taken, and the most of them together.
    pub file_bytes: u64,
    pub total_bytes: u64,
}

impl Default for Reach {
    fn default() -> Reach {
        Reach { files: 20, depth: 5, entries: 5_000, file_bytes: 100 << 20, total_bytes: 300 << 20 }
    }
}

/// A file found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub path: PathBuf,
    /// Its name within the folder: "Finishes/knob.pdf".
    pub name: String,
    pub bytes: u64,
}

/// A file passed over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeftOut {
    pub name: String,
    pub why: Why,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Why {
    /// Not a kind that is read. `Some` says what to do with it instead.
    Kind(Option<String>),
    TooLarge(u64),
    /// Over the count or the size of a message.
    TooMany,
    /// It could not be looked at.
    Closed,
}

impl std::fmt::Display for Why {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Why::Kind(None) => write!(f, "not a kind it reads"),
            Why::Kind(Some(instead)) => write!(f, "{instead}"),
            Why::TooLarge(bytes) => write!(f, "too large ({})", crate::size(*bytes)),
            Why::TooMany => write!(f, "over the limit"),
            Why::Closed => write!(f, "could not be opened"),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Folder {
    pub name: String,
    pub files: Vec<Found>,
    pub left_out: Vec<LeftOut>,
    /// The walk stopped before the end: there is more that was not looked at.
    pub unfinished: bool,
}

/// Go through `folder`. `instead` says, for a file that is not to be read,
/// what it is for: a model is imported, a project opened.
pub fn look(folder: &Path, reach: &Reach, instead: &dyn Fn(&Path) -> Option<String>) -> Folder {
    let mut out = Folder {
        name: folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| folder.display().to_string()),
        ..Default::default()
    };
    let (mut seen, mut total) = (0, 0u64);
    walk(folder, "", 0, reach, instead, &mut seen, &mut total, &mut out);
    out
}

#[allow(clippy::too_many_arguments)]
fn walk(
    folder: &Path,
    within: &str,
    depth: usize,
    reach: &Reach,
    instead: &dyn Fn(&Path) -> Option<String>,
    seen: &mut usize,
    total: &mut u64,
    out: &mut Folder,
) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        out.left_out.push(LeftOut { name: if within.is_empty() { out.name.clone() } else { within.trim_end_matches('/').into() }, why: Why::Closed });
        return;
    };
    let mut files = Vec::new();
    let mut folders = Vec::new();
    for entry in entries.flatten() {
        *seen += 1;
        if *seen > reach.entries {
            out.unfinished = true;
            break;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        // `file_type` does not follow a link, so one pointing out of the
        // folder is neither a file nor a folder here.
        let Ok(kind) = entry.file_type() else { continue };
        if is_hidden(&name, &entry) || kind.is_symlink() {
            continue;
        }
        if kind.is_dir() && !is_package(&name) {
            folders.push((name, entry.path()));
        } else if kind.is_file() || kind.is_dir() {
            files.push((name, entry.path(), kind.is_dir()));
        }
    }
    // As a file window lists them, whatever order the disk gives: the files
    // of a folder first, then what is in the folders in it.
    let by_name = |a: &String, b: &String| natural(a).cmp(&natural(b));
    files.sort_by(|a, b| by_name(&a.0, &b.0));
    folders.sort_by(|a, b| by_name(&a.0, &b.0));
    for (name, path, package) in files {
        let name = format!("{within}{name}");
        let bytes = std::fs::metadata(&path).map_or(0, |m| m.len());
        let why = if let Some(instead) = instead(&path) {
            Why::Kind(Some(instead))
        } else if package || !crate::reads(&path) {
            Why::Kind(None)
        } else if bytes > reach.file_bytes {
            Why::TooLarge(bytes)
        } else if out.files.len() >= reach.files || *total + bytes > reach.total_bytes {
            Why::TooMany
        } else {
            *total += bytes;
            out.files.push(Found { path, name, bytes });
            continue;
        };
        out.left_out.push(LeftOut { name, why });
    }
    for (name, path) in folders {
        if out.unfinished {
            return;
        }
        if depth + 1 >= reach.depth {
            out.unfinished = true;
            continue;
        }
        walk(&path, &format!("{within}{name}/"), depth + 1, reach, instead, seen, total, out);
    }
}

/// A folder a Mac shows as one file: an application, a bundle.
fn is_package(name: &str) -> bool {
    let extension = crate::extension(Path::new(name));
    matches!(extension.as_str(), "app" | "bundle" | "framework" | "photoslibrary" | "pages" | "numbers" | "key" | "rtfd" | "plugin")
}

#[cfg(windows)]
fn is_hidden(name: &str, entry: &std::fs::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN: u32 = 0x2;
    const SYSTEM: u32 = 0x4;
    name.starts_with('.') || entry.metadata().is_ok_and(|m| m.file_attributes() & (HIDDEN | SYSTEM) != 0) || is_litter(name)
}

#[cfg(not(windows))]
fn is_hidden(name: &str, _: &std::fs::DirEntry) -> bool {
    name.starts_with('.') || is_litter(name)
}

/// Files a system or a program leaves about: a window's settings, Office's
/// note that a document is open.
fn is_litter(name: &str) -> bool {
    name.eq_ignore_ascii_case("thumbs.db") || name.eq_ignore_ascii_case("desktop.ini") || name.starts_with("~$") || name == "Icon\r"
}

/// A name to sort by with its numbers as numbers, so "page 10" follows
/// "page 9".
fn natural(name: &str) -> Vec<(u64, String)> {
    let mut out = Vec::new();
    let mut words = String::new();
    let mut digits = String::new();
    for c in name.to_lowercase().chars().chain(['\0']) {
        if c.is_ascii_digit() && digits.len() < 18 {
            if digits.is_empty() && !words.is_empty() {
                out.push((u64::MAX, std::mem::take(&mut words)));
            }
            digits.push(c);
        } else {
            if !digits.is_empty() {
                out.push((digits.parse().unwrap_or(0), String::new()));
                digits.clear();
            }
            words.push(c);
        }
    }
    out.push((u64::MAX, words));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("tequila-folder-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn a_folder_gives_what_is_read_and_accounts_for_the_rest() {
        let at = folder("account");
        std::fs::create_dir_all(at.join("Finishes/deep")).unwrap();
        for (name, bytes) in [
            ("page 10.txt", 5),
            ("page 9.txt", 5),
            ("body.step", 5),
            ("tool.exe", 5),
            ("huge.pdf", 4000),
            (".env", 5),
            ("~$notes.docx", 5),
            ("Finishes/knob.pdf", 5),
            ("Finishes/deep/last.csv", 5),
        ] {
            std::fs::write(at.join(name), vec![b'x'; bytes]).unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/hosts", at.join("link.txt")).unwrap();
        let reach = Reach { file_bytes: 1000, ..Reach::default() };
        let found = look(&at, &reach, &|p| (crate::extension(p) == "step").then(|| "a 3D model".to_string()));
        let names: Vec<&str> = found.files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["page 9.txt", "page 10.txt", "Finishes/knob.pdf", "Finishes/deep/last.csv"]);
        let left: Vec<(&str, String)> = found.left_out.iter().map(|l| (l.name.as_str(), l.why.to_string())).collect();
        assert_eq!(
            left,
            [("body.step", "a 3D model".to_string()), ("huge.pdf", "too large (4 KB)".into()), ("tool.exe", "not a kind it reads".into())],
            "and nothing of hidden files or links"
        );
        assert!(!found.unfinished);
        let _ = std::fs::remove_dir_all(&at);
    }

    #[test]
    fn a_large_folder_stops_at_its_limits_and_says_so() {
        let at = folder("limits");
        for i in 0..30 {
            std::fs::write(at.join(format!("{i}.txt")), b"words").unwrap();
        }
        let found = look(&at, &Reach { files: 4, ..Reach::default() }, &|_| None);
        assert_eq!((found.files.len(), found.left_out.len()), (4, 26));
        assert!(found.left_out.iter().all(|l| l.why == Why::TooMany));
        let found = look(&at, &Reach { total_bytes: 12, ..Reach::default() }, &|_| None);
        assert_eq!(found.files.len(), 2);
        let found = look(&at, &Reach { entries: 10, ..Reach::default() }, &|_| None);
        assert!(found.unfinished && found.files.len() == 10);
        let mut deep = at.clone();
        for _ in 0..8 {
            deep = deep.join("in");
        }
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("far.txt"), b"words").unwrap();
        let found = look(&at, &Reach { files: 100, ..Reach::default() }, &|_| None);
        assert!(found.unfinished && !found.files.iter().any(|f| f.name.contains("far")));
        let _ = std::fs::remove_dir_all(&at);
    }
}
