//! Pictures, brought to a size worth sending and written as PNGs.

use crate::{Contents, Limits, Piece, Unread};
use std::path::Path;

/// A picture ready to be sent.
#[derive(Clone, PartialEq, Eq)]
pub struct Picture {
    /// What it is of, within its file: "page 3", or empty for a file that is
    /// a picture itself.
    pub label: String,
    pub width: usize,
    pub height: usize,
    /// 8-bit RGB, as a PNG.
    pub png: Vec<u8>,
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Picture({:?}, {}x{}, {} bytes)", self.label, self.width, self.height, self.png.len())
    }
}

/// `rgba` with its long side at most `side`, as a PNG of at most `bytes`:
/// a noisy photograph is made smaller until it fits.
pub fn encode(width: usize, height: usize, rgba: &[u8], side: usize, bytes: usize) -> Picture {
    let mut side = side.max(64);
    loop {
        let (w, h, small) = shrink(width, height, rgba, side);
        let png = write(w, h, &small);
        if png.len() <= bytes || side <= 256 {
            return Picture { label: String::new(), width: w, height: h, png };
        }
        // The size of a PNG goes roughly with its area.
        let by = (bytes as f64 / png.len() as f64).sqrt().clamp(0.5, 0.92);
        side = ((w.max(h) as f64 * by) as usize).max(256);
    }
}

fn write(width: usize, height: usize, rgba: &[u8]) -> Vec<u8> {
    let rgb: Vec<u8> = rgba.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width as u32, height as u32);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_adaptive_filter(png::AdaptiveFilterType::Adaptive);
    // Writing to memory only fails when it runs out.
    if let Ok(mut writer) = encoder.write_header() {
        let _ = writer.write_image_data(&rgb);
    }
    out
}

/// Averaged down so its long side is at most `side`, on an opaque ground.
fn shrink(width: usize, height: usize, rgba: &[u8], side: usize) -> (usize, usize, Vec<u8>) {
    let long = width.max(height);
    if long <= side {
        return (width, height, rgba.to_vec());
    }
    let (w, h) = ((width * side / long).max(1), (height * side / long).max(1));
    let mut out = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        let rows = y * height / h..((y + 1) * height / h).max(y * height / h + 1);
        for x in 0..w {
            let columns = x * width / w..((x + 1) * width / w).max(x * width / w + 1);
            let mut sum = [0u32; 4];
            for row in rows.clone() {
                for p in rgba[(row * width + columns.start) * 4..(row * width + columns.end) * 4].chunks_exact(4) {
                    for c in 0..4 {
                        sum[c] += u32::from(p[c]);
                    }
                }
            }
            let n = (rows.len() * columns.len()) as u32;
            out.extend(sum.map(|s| ((s + n / 2) / n) as u8));
        }
    }
    (w, h, out)
}

/// Put what is see-through on a plain ground: white, or dark grey behind
/// artwork that is itself nearly white and would vanish. Services each do
/// something of their own with transparency, black among them. Says which
/// ground, when there was any need for one.
pub(crate) fn ground(rgba: &mut [u8]) -> Option<&'static str> {
    let (mut light, mut solid, mut clear) = (0u64, 0u64, 0u64);
    for p in rgba.chunks_exact(4) {
        let alpha = u64::from(p[3]);
        light += alpha * (u64::from(p[0]) * 3 + u64::from(p[1]) * 6 + u64::from(p[2])) / 10;
        solid += alpha;
        clear += 255 - alpha;
    }
    if clear == 0 {
        return None;
    }
    let pale = solid > 0 && light / solid.max(1) > 200;
    let back = if pale { 56u32 } else { 255 };
    for p in rgba.chunks_exact_mut(4) {
        let alpha = u32::from(p[3]);
        for v in &mut p[..3] {
            *v = ((u32::from(*v) * alpha + back * (255 - alpha) + 127) / 255) as u8;
        }
        p[3] = 255;
    }
    // A soft edge or a stray corner is no background.
    (clear * 500 >= solid + clear).then_some(if pale { "dark grey" } else { "white" })
}

fn finished(mut decoded: (usize, usize, Vec<u8>), what: String, limits: &Limits) -> Result<Contents, Unread> {
    let (width, height) = (decoded.0, decoded.1);
    if width == 0 || height == 0 || decoded.2.len() < width * height * 4 {
        return Err(Unread::Damaged("a picture"));
    }
    // For the one that is shown it, which would take the ground for part of
    // the picture; the person knows their own.
    let mut pieces = Vec::new();
    if let Some(colour) = ground(&mut decoded.2) {
        pieces.push(Piece::Text(format!("The picture's background is see-through; here it is shown as {colour}.")));
    }
    pieces.push(Piece::Picture(encode(width, height, &decoded.2, limits.side, limits.picture_bytes)));
    Ok(Contents { what, extent: format!("{width} × {height}"), pieces, notes: Vec::new() })
}

pub(crate) fn read(path: &Path, extension: &str, limits: &Limits) -> Result<Contents, Unread> {
    let what = match extension {
        "jpg" | "jpeg" => "JPEG picture".to_string(),
        "tif" | "tiff" => "TIFF picture".into(),
        "psd" | "psb" => "Photoshop picture".into(),
        "dng" | "cr2" | "cr3" | "nef" | "arw" | "raf" | "orf" | "rw2" => "camera raw picture".into(),
        other => format!("{} picture", other.to_ascii_uppercase()),
    };
    if !system_picture(extension) {
        match tequila_texture::Image::load_shown(path) {
            Ok(decoded) => return finished(decoded, what, limits),
            Err(e) => {
                // A photograph stored for print is whole, and a Mac opens it
                // all the same. A damaged one it opens too, as far as it
                // goes, and that is not to be passed off as the picture.
                let why = e.to_string();
                let decoded = why.contains("re-save").then(|| by_the_system(path, limits)).flatten();
                return decoded.map_or_else(|| Err(refused(&why)), |decoded| finished(decoded, what, limits));
            }
        }
    }
    match by_the_system(path, limits) {
        Some(decoded) => finished(decoded, what, limits),
        None => Err(Unread::Damaged("a picture")),
    }
}

/// What a decoder said, when it says something to act on.
fn refused(why: &str) -> Unread {
    if why.contains("CMYK") {
        Unread::Unsupported("Its colours are stored for print (CMYK). Save it as RGB and attach that.".into())
    } else if why.contains("too large") {
        Unread::Unsupported("The picture has too many pixels to open. Save a smaller copy and attach that.".into())
    } else {
        Unread::Damaged("a picture")
    }
}

/// Pictures only the system can decode.
pub(crate) fn system_picture(extension: &str) -> bool {
    extension != "doc" && crate::system_extensions().contains(&extension)
}

/// A picture through macOS's own `sips`: an iPhone's HEIC, a camera's raw
/// file, a CMYK JPEG.
fn by_the_system(path: &Path, limits: &Limits) -> Option<(usize, usize, Vec<u8>)> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let folder = Scratch::new()?;
    let out = folder.0.join("picture.jpg");
    let done = run(
        std::process::Command::new("/usr/bin/sips")
            .args(["-s", "format", "jpeg", "-s", "formatOptions", "95", "-m", "/System/Library/ColorSync/Profiles/sRGB Profile.icc"])
            .arg(path)
            .arg("--out")
            .arg(&out),
        limits,
    );
    done.then(|| tequila_texture::Image::load_shown(&out).ok()).flatten()
}

/// A folder of our own to have the system write in, gone afterwards.
pub(crate) struct Scratch(pub std::path::PathBuf);

impl Scratch {
    pub(crate) fn new() -> Option<Scratch> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let folder = std::env::temp_dir().join(format!("tequila-attach-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&folder).ok()?;
        Some(Scratch(folder))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Run one of the system's own tools to its end, or until the time is up.
/// The file is an argument of its own, never part of a line a shell reads.
pub(crate) fn run(command: &mut std::process::Command, limits: &Limits) -> bool {
    use std::process::Stdio;
    let Ok(mut child) = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() else { return false };
    let until = std::time::Instant::now() + limits.time;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if std::time::Instant::now() < until => std::thread::sleep(std::time::Duration::from_millis(15)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// An SVG: drawn from nothing but itself, with the colours it names, which
/// are what somebody matching a logo is after.
pub(crate) fn read_svg(bytes: &[u8], limits: &Limits) -> Result<Contents, Unread> {
    let drawn = tequila_texture::svg::rasterize_alone(bytes, limits.side as u32).map_err(|_| Unread::Damaged("an SVG drawing"))?;
    let mut contents = finished(drawn, "SVG drawing".into(), limits)?;
    contents.extent = String::new();
    if let Ok(source) = std::str::from_utf8(bytes) {
        let mut said = Vec::new();
        let words = words(source);
        if !words.is_empty() {
            said.push(format!("Words in it: {words}"));
        }
        let colours = colours(source);
        if !colours.is_empty() {
            said.push(format!("Colours it uses: {}", colours.join(", ")));
        }
        if !said.is_empty() {
            contents.pieces.insert(0, Piece::Text(said.join("\n")));
        }
        if source.contains("<image") && links_out(source) {
            contents.notes.push("It names pictures in other files, which were left out.".into());
        }
    }
    Ok(contents)
}

fn links_out(source: &str) -> bool {
    source.split("<image").skip(1).any(|rest| {
        let tag = rest.split('>').next().unwrap_or("");
        tag.contains("href=") && !tag.contains("data:")
    })
}

/// The colours named in a drawing, as they are written there, most used
/// first.
fn colours(source: &str) -> Vec<String> {
    let bytes = source.as_bytes();
    let mut found: Vec<(String, usize)> = Vec::new();
    for (at, _) in source.match_indices('#') {
        // A colour follows a quote, a colon or a space; `url(#id)` and
        // `href="#id"` are references.
        let before = source[..at].trim_end_matches([' ', '"', '\'']);
        if before.ends_with("href=") || before.ends_with('(') {
            continue;
        }
        let digits = bytes[at + 1..].iter().take_while(|b| b.is_ascii_hexdigit()).count();
        if digits != 6 && digits != 3 || bytes.get(at + 1 + digits).is_some_and(|b| b.is_ascii_alphanumeric()) {
            continue;
        }
        let hex = &source[at + 1..at + 1 + digits];
        let hex = if digits == 3 { hex.chars().flat_map(|c| [c, c]).collect() } else { hex.to_string() };
        let colour = format!("#{}", hex.to_ascii_uppercase());
        match found.iter_mut().find(|(c, _)| *c == colour) {
            Some((_, n)) => *n += 1,
            None => found.push((colour, 1)),
        }
    }
    found.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
    found.into_iter().take(24).map(|(c, _)| c).collect()
}

/// What an SVG's text elements say.
fn words(source: &str) -> String {
    let mut reader = quick_xml::Reader::from_str(source);
    let mut depth = 0usize;
    let mut out = String::new();
    loop {
        match reader.read_event() {
            Ok(quick_xml::events::Event::Start(e)) if e.local_name().as_ref() == "text" => {
                depth += 1;
                if !out.is_empty() {
                    out.push_str("; ");
                }
            }
            Ok(quick_xml::events::Event::End(e)) if e.local_name().as_ref() == "text" => depth = depth.saturating_sub(1),
            Ok(quick_xml::events::Event::Text(t)) if depth > 0 => out.push_str(t.xml10_content().trim_matches('\n')),
            Ok(quick_xml::events::Event::GeneralRef(r)) if depth > 0 => out.push_str(&crate::office::entity(&r)),
            Ok(quick_xml::events::Event::Eof) | Err(_) => return out.split_whitespace().collect::<Vec<_>>().join(" "),
            _ => {}
        }
        if out.len() > 4000 {
            return out;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_brought_to_size_and_under_its_bytes() {
        let mut seed = 7u32;
        let noise: Vec<u8> = (0..900 * 600 * 4)
            .map(|i| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                if i % 4 == 3 { 255 } else { (seed >> 24) as u8 }
            })
            .collect();
        let fits = encode(900, 600, &noise, 600, usize::MAX);
        assert_eq!((fits.width, fits.height), (600, 400));
        let small = encode(900, 600, &noise, 600, 200_000);
        assert!(small.png.len() <= 200_000 && small.width < 600, "{small:?}");
        assert_eq!(encode(40, 20, &noise[..40 * 20 * 4], 600, usize::MAX).width, 40, "a small one is not blown up");
    }

    #[test]
    fn see_through_artwork_gets_a_ground_it_shows_on() {
        let mut black = [0, 0, 0, 255, 0, 0, 0, 0];
        assert_eq!(ground(&mut black), Some("white"));
        assert_eq!(black, [0, 0, 0, 255, 255, 255, 255, 255]);
        let mut white = [255, 255, 255, 255, 0, 0, 0, 0];
        assert_eq!(ground(&mut white), Some("dark grey"));
        assert_eq!(white[4..], [56, 56, 56, 255]);
        assert_eq!(ground(&mut [9, 9, 9, 255]), None);
        // One stray corner is put on the ground, and not called one.
        let mut photo = [9, 9, 9, 255].repeat(999);
        photo.extend([0, 0, 0, 0]);
        assert_eq!(ground(&mut photo), None);
        assert_eq!(photo[999 * 4..], [255; 4]);
    }

    #[test]
    fn a_drawing_tells_its_colours_but_not_its_references() {
        let source = r##"<svg><use href="#abc123"/><path fill="#E4002B" stroke="url(#def456)"/><path fill="#fff"/><path style="fill:#e4002b"/></svg>"##;
        assert_eq!(colours(source), ["#E4002B", "#FFFFFF"]);
    }
}
