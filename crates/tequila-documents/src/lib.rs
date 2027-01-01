//! Files somebody hands to the Assistant, read into text and pictures.
//!
//! A language model takes text, and most take pictures. Some services take a
//! PDF as it is, others do not, and none take a Word file, so every file is
//! turned into those two here, on this computer, and the same thing reaches
//! whichever AI is chosen: a service, a subscription's agent or a model
//! running locally. What a person drops is mostly a specification or a
//! drawing, where the look of the page is half of what it says, so a PDF
//! gives both its words and pictures of its pages.
//!
//! Nothing here sends anything, and nothing here reads a file nobody handed
//! over: a document that names another file (a linked picture, an outside
//! reference) is read without it.
//!
//! Every file is untrusted. Sizes are capped before anything is set aside
//! ([`Limits`]), an archive is never inflated past a fixed total, a reader
//! that panics is a damaged file rather than a crash, and [`Reading`] does
//! it all on a thread of its own that can be told to stop. What is left out
//! is always said, in [`Document::notes`], and never silently dropped.

mod layout;
mod office;
mod pdf;
mod picture;
mod sheet;
mod text;

pub mod folder;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

pub use picture::{encode as encode_picture, Picture};

/// What a file turned out to be.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Pdf,
    Word,
    Sheet,
    Slides,
    Text,
    Picture,
    /// An SVG: a picture, with its colours and words read out as well.
    Drawing,
}

/// A piece of a document, in the order it comes in the file.
#[derive(Clone, Debug, PartialEq)]
pub enum Piece {
    Text(String),
    Picture(Picture),
}

/// A file as the Assistant is given it.
#[derive(Clone, Debug, PartialEq)]
pub struct Document {
    /// The file's own name, without its folder.
    pub name: String,
    pub kind: Kind,
    /// What to call it: "PDF", "Excel", "PNG picture".
    pub what: String,
    /// How much of it there is: "12 pages", "3 sheets", "1200 × 800".
    /// Empty when there is nothing useful to say.
    pub extent: String,
    /// The file's size on disk.
    pub bytes: u64,
    pub pieces: Vec<Piece>,
    /// What was left out and why, each a sentence for the person and the
    /// model alike.
    pub notes: Vec<String>,
}

impl Document {
    pub fn pictures(&self) -> impl Iterator<Item = &Picture> {
        self.pieces.iter().filter_map(|p| match p {
            Piece::Picture(picture) => Some(picture),
            Piece::Text(_) => None,
        })
    }

    /// How many characters of text there are.
    pub fn chars(&self) -> usize {
        self.pieces.iter().map(|p| if let Piece::Text(text) = p { text.chars().count() } else { 0 }).sum()
    }
}

/// Why a file could not be read. Shown to the person as it is, after the
/// file's name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unread {
    /// Behind a password.
    Locked,
    /// Not what its name says, or broken.
    Damaged(&'static str),
    TooLarge { bytes: u64, limit: u64 },
    /// A kind there is no reader for, with what to do about it.
    Unsupported(String),
    Empty,
    /// The disk said no.
    Missing(String),
    /// Told to stop, or took too long.
    Stopped,
}

impl std::fmt::Display for Unread {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unread::Locked => write!(f, "It is locked with a password. Save a copy without the password and attach that."),
            Unread::Damaged(what) => write!(f, "It could not be read as {what}. The file may be damaged; try saving it again."),
            Unread::TooLarge { bytes, limit } => {
                write!(f, "It is {}, and a file can be up to {}.", size(*bytes), size(*limit))
            }
            Unread::Unsupported(why) => write!(f, "{why}"),
            Unread::Empty => write!(f, "There is nothing in it."),
            Unread::Missing(why) => write!(f, "It could not be opened: {why}."),
            Unread::Stopped => write!(f, "Reading it took too long and was stopped."),
        }
    }
}

impl std::error::Error for Unread {}

/// How much of a file is read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    /// The largest file opened at all.
    pub file_bytes: u64,
    /// The most of a plain text file read; the rest is left out, not refused.
    pub text_bytes: u64,
    /// The most characters kept from one file.
    pub chars: usize,
    /// The most pages, slides or sheets gone through.
    pub pages: usize,
    /// The most pages of a PDF pictured.
    pub page_pictures: usize,
    /// The most pictures taken out of an office document.
    pub pictures: usize,
    /// A picture's long side, in pixels.
    pub side: usize,
    /// The most bytes one picture may take as a PNG; it is made smaller
    /// until it fits.
    pub picture_bytes: usize,
    /// How long one file may take.
    pub time: Duration,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            file_bytes: 100 << 20,
            text_bytes: 10 << 20,
            chars: 400_000,
            pages: 300,
            page_pictures: 8,
            pictures: 12,
            side: 1536,
            picture_bytes: 2 << 20,
            time: Duration::from_secs(45),
        }
    }
}

/// Whether to go on: asked between pages, sheets and pictures.
pub(crate) struct Watch<'a> {
    stop: &'a AtomicBool,
    until: Instant,
}

impl Watch<'_> {
    pub(crate) fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    pub(crate) fn late(&self) -> bool {
        self.stopped() || Instant::now() > self.until
    }
}

/// What a reader hands back, before it is given its file's name and size.
pub(crate) struct Contents {
    pub what: String,
    pub extent: String,
    pub pieces: Vec<Piece>,
    pub notes: Vec<String>,
}

/// The extensions read, by what they are, for a file dialog and for picking
/// through a folder. A file with another name can still be read when what is
/// in it turns out to be text.
pub const EXTENSIONS: &[(&str, &[&str])] = &[
    ("Documents", &["pdf", "docx", "docm", "dotx", "odt", "rtf", "pptx", "pptm", "ppsx", "potx", "odp", "ai"]),
    ("Spreadsheets", &["xlsx", "xlsm", "xltx", "xlsb", "xls", "ods", "csv", "tsv"]),
    ("Text", &["txt", "md", "markdown", "json", "xml", "yaml", "yml", "toml", "ini", "log", "html", "htm"]),
    (
        "Pictures",
        &["png", "jpg", "jpeg", "webp", "gif", "bmp", "tif", "tiff", "tga", "svg", "svgz", "psd", "psb", "hdr", "exr", "jxl", "dds"],
    ),
];

/// Whether files of this name are read, going by the extension alone.
pub fn reads(path: &Path) -> bool {
    let extension = extension(path);
    EXTENSIONS.iter().any(|(_, list)| list.contains(&extension.as_str())) || system_reads(&extension)
}

/// Kinds only the system itself can turn into something readable: on a Mac,
/// an iPhone's photographs, camera raw files and the old Word format.
pub fn system_extensions() -> &'static [&'static str] {
    if cfg!(target_os = "macos") {
        &["heic", "heif", "avif", "jp2", "dng", "cr2", "cr3", "nef", "arw", "raf", "orf", "rw2", "doc"]
    } else {
        &[]
    }
}

fn system_reads(extension: &str) -> bool {
    system_extensions().contains(&extension)
}

pub(crate) fn extension(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

/// A size as a person reads one: "840 KB", "2.4 MB".
pub fn size(bytes: u64) -> String {
    let (kb, mb) = (bytes as f64 / 1024.0, bytes as f64 / (1024.0 * 1024.0));
    if bytes < 1024 {
        format!("{bytes} bytes")
    } else if kb < 1000.0 {
        format!("{kb:.0} KB")
    } else if mb < 10.0 {
        format!("{mb:.1} MB")
    } else {
        format!("{mb:.0} MB")
    }
}

/// "1 page", "12 pages".
pub(crate) fn count(n: usize, one: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {one}s")
    }
}

/// Read one file. Slow for a large one, so an application calls
/// [`Reading::start`] instead.
pub fn read(path: &Path, limits: &Limits, stop: &AtomicBool) -> Result<Document, Unread> {
    let watch = Watch { stop, until: Instant::now() + limits.time };
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let meta = std::fs::metadata(path).map_err(missing)?;
    if meta.is_dir() {
        return Err(Unread::Unsupported("It is a folder.".into()));
    }
    let bytes = meta.len();
    if bytes == 0 {
        return Err(Unread::Empty);
    }
    let result = tequila_core::guard::catching(|| contents(path, bytes, limits, &watch));
    let (kind, contents) = result.unwrap_or(Err(Unread::Damaged("a file of its kind")))?;
    if watch.stopped() {
        return Err(Unread::Stopped);
    }
    let Contents { what, extent, pieces, notes } = contents;
    if pieces.is_empty() {
        return Err(if watch.late() { Unread::Stopped } else { Unread::Empty });
    }
    Ok(Document { name, kind, what, extent, bytes, pieces, notes })
}

fn missing(e: std::io::Error) -> Unread {
    Unread::Missing(match e.kind() {
        std::io::ErrorKind::NotFound => "it is no longer there".into(),
        std::io::ErrorKind::PermissionDenied => "this computer does not let Tequila read it".into(),
        _ => e.to_string(),
    })
}

fn contents(path: &Path, bytes: u64, limits: &Limits, watch: &Watch) -> Result<(Kind, Contents), Unread> {
    let extension = extension(path);
    let kept = |kind: Kind| move |contents: Contents| (kind, contents);
    let head = head(path)?;
    let whole = || {
        if bytes > limits.file_bytes {
            return Err(Unread::TooLarge { bytes, limit: limits.file_bytes });
        }
        std::fs::read(path).map_err(missing)
    };
    // What the file is counts before what it is called: a PDF that lost its
    // extension, or an Illustrator file, which holds one.
    if head.windows(5).take(1024).any(|w| w == b"%PDF-") {
        return pdf::read(whole()?, &extension, limits, watch).map(kept(Kind::Pdf));
    }
    if head.starts_with(&[0xD0, 0xCF, 0x11, 0xE0]) {
        // The container old Office files are, and the one a new Office file
        // is put in when it is given a password.
        let bytes = whole()?;
        if office::is_encrypted(&bytes) {
            return Err(Unread::Locked);
        }
        return match extension.as_str() {
            "doc" => text::old_word(path, limits).map(kept(Kind::Word)),
            "ppt" | "pps" | "pot" => Err(Unread::Unsupported("It is an older PowerPoint file. Save it as .pptx or as a PDF and attach that.".into())),
            "xls" | "xlt" | "xla" | "" => sheet::read(bytes, limits, watch).map(kept(Kind::Sheet)),
            _ => Err(unsupported(&extension)),
        };
    }
    if head.starts_with(b"PK\x03\x04") {
        if let Some((kind, open)) = office::kind(path) {
            let bytes = whole()?;
            return match kind {
                Kind::Sheet if open => office::read_open_sheets(bytes, limits, watch),
                Kind::Sheet => sheet::read(bytes, limits, watch),
                _ => office::read(bytes, limits, watch),
            }
            .map(kept(kind));
        }
        if !EXTENSIONS[..2].iter().any(|(_, list)| list.contains(&extension.as_str())) {
            return Err(unsupported(if extension.is_empty() { "zip" } else { &extension }));
        }
    }
    match extension.as_str() {
        "svg" | "svgz" => return picture::read_svg(&whole()?, limits).map(kept(Kind::Drawing)),
        "pdf" => return Err(Unread::Damaged("a PDF")),
        "docx" | "docm" | "dotx" | "odt" | "doc" => return Err(Unread::Damaged("a Word document")),
        "pptx" | "pptm" | "ppsx" | "potx" | "odp" | "ppt" => return Err(Unread::Damaged("a presentation")),
        "xlsx" | "xlsm" | "xltx" | "xlsb" | "ods" => return Err(Unread::Damaged("a spreadsheet")),
        _ => {}
    }
    if tequila_texture::Image::is_decodable(path) || picture::system_picture(&extension) {
        if bytes > limits.file_bytes {
            return Err(Unread::TooLarge { bytes, limit: limits.file_bytes });
        }
        return picture::read(path, &extension, limits).map(kept(Kind::Picture));
    }
    if head.starts_with(b"{\\rtf") {
        return text::read_rtf(&whole()?, limits).map(kept(Kind::Text));
    }
    if known_unreadable(&extension).is_some() {
        return Err(unsupported(&extension));
    }
    text::read(path, &extension, limits).map(kept(Kind::Text))
}

fn head(path: &Path) -> Result<Vec<u8>, Unread> {
    use std::io::Read;
    let mut head = Vec::new();
    std::fs::File::open(path).map_err(missing)?.take(4096).read_to_end(&mut head).map_err(missing)?;
    Ok(head)
}

/// What to say about a kind there is no reader for.
pub(crate) fn unsupported(extension: &str) -> Unread {
    Unread::Unsupported(known_unreadable(extension).map(str::to_string).unwrap_or_else(|| {
        if extension.is_empty() {
            "It is not a kind of file the Assistant can read.".into()
        } else {
            format!("The Assistant cannot read .{extension} files. If it can be saved as a PDF, attach that.")
        }
    }))
}

fn known_unreadable(extension: &str) -> Option<&'static str> {
    Some(match extension {
        "doc" => "It is an older Word file. Save it as .docx or as a PDF and attach that.",
        "pages" | "numbers" | "key" => "It is an Apple iWork file. Export it as a PDF and attach that.",
        "zip" | "7z" | "rar" | "tar" | "gz" | "tgz" => "It is an archive. Unpack it and attach what is inside.",
        "heic" | "heif" | "avif" => "This computer has no reader for this kind of photograph. Save it as a JPEG and attach that.",
        "mp4" | "mov" | "avi" | "mkv" | "webm" | "m4v" => "It is a video, which the Assistant cannot watch. Attach a picture from it.",
        "mp3" | "wav" | "m4a" | "aac" | "flac" | "ogg" => "It is a sound file, which the Assistant cannot listen to.",
        "dwg" | "dxf" => "It is a CAD drawing. Export it as a PDF and attach that.",
        "eps" | "indd" | "idml" | "sketch" | "fig" | "afdesign" | "afphoto" | "afpub" | "xd" | "cdr" => {
            "It is a design program's own file. Export it as a PDF or a picture and attach that."
        }
        "exe" | "dll" | "app" | "dmg" | "msi" | "pkg" | "so" | "dylib" | "bin" => "It is a program, not a document.",
        _ => return None,
    })
}

/// A file being read on a thread of its own.
pub struct Reading {
    answer: mpsc::Receiver<Result<Document, Unread>>,
    stop: Arc<AtomicBool>,
}

impl Reading {
    /// Begin reading. `done` is called on that thread once there is an
    /// answer, to wake whoever shows it.
    pub fn start(path: PathBuf, limits: Limits, done: impl FnOnce() + Send + 'static) -> Reading {
        let (send, answer) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let spare = send.clone();
        let started = std::thread::Builder::new()
            .name("read attachment".into())
            // Drawings nest forms in forms; the main thread's own allowance
            // rather than a spawned thread's smaller one.
            .stack_size(16 << 20)
            .spawn(move || {
                let _ = send.send(read(&path, &limits, &stopped));
                done();
            });
        if let Err(e) = started {
            let _ = spare.send(Err(Unread::Missing(e.to_string())));
        }
        Reading { answer, stop }
    }

    /// The answer, once.
    pub fn poll(&self) -> Option<Result<Document, Unread>> {
        match self.answer.try_recv() {
            Ok(answer) => Some(answer),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err(Unread::Stopped)),
        }
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests;
