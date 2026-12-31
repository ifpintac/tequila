//! Plain text in whatever encoding it was saved, and rich text's words.

use crate::picture::{run, Scratch};
use crate::{Contents, Limits, Piece, Unread};
use std::io::Read;
use std::path::Path;

/// `text` with at most `most` characters, cut at the end of a line, and
/// what to say if anything was cut.
pub(crate) fn capped(mut text: String, most: usize) -> (String, Option<String>) {
    let Some((at, _)) = text.char_indices().nth(most) else { return (text, None) };
    let all = text.chars().count();
    let at = text[..at].rfind('\n').filter(|&line| line > at / 2).unwrap_or(at);
    text.truncate(at);
    let kept = text.chars().count();
    (text, Some(format!("It is long: the first {} of {} characters are here.", grouped(kept), grouped(all))))
}

/// 1234567 as "1,234,567".
pub(crate) fn grouped(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Text from bytes: by its byte-order mark, as UTF-8, or as the Western
/// European encoding Windows programs still save. `None` when it is no text
/// at all.
pub(crate) fn decode(bytes: &[u8]) -> Option<String> {
    let marked = encoding_rs::Encoding::for_bom(bytes).is_some();
    if !marked {
        let sample = &bytes[..bytes.len().min(16 << 10)];
        // Unmarked UTF-16 is every other byte nought in Latin text.
        let zeros = |odd: usize| sample.iter().skip(odd).step_by(2).filter(|&&b| b == 0).count();
        let half = sample.len() / 2;
        if half > 8 && zeros(1) * 10 > half * 7 && zeros(0) * 20 < half {
            return Some(encoding_rs::UTF_16LE.decode(bytes).0.into_owned());
        }
        if half > 8 && zeros(0) * 10 > half * 7 && zeros(1) * 20 < half {
            return Some(encoding_rs::UTF_16BE.decode(bytes).0.into_owned());
        }
        let odd = sample.iter().filter(|&&b| b < 9 || (14..32).contains(&b) && b != 27).count();
        if odd * 200 > sample.len() || sample.contains(&0) {
            return None;
        }
        // Cut anywhere, so the last letter may be missing half its bytes.
        let whole = match std::str::from_utf8(bytes) {
            Ok(text) => return Some(text.to_string()),
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            Err(_) => return Some(encoding_rs::WINDOWS_1252.decode(bytes).0.into_owned()),
        };
        return std::str::from_utf8(&bytes[..whole]).ok().map(str::to_string);
    }
    let (text, _, _) = encoding_rs::UTF_8.decode(bytes);
    Some(text.into_owned())
}

pub(crate) fn read(path: &Path, extension: &str, limits: &Limits) -> Result<Contents, Unread> {
    let file = std::fs::File::open(path).map_err(crate::missing)?;
    let whole = file.metadata().map_or(0, |m| m.len());
    let mut bytes = Vec::new();
    file.take(limits.text_bytes).read_to_end(&mut bytes).map_err(crate::missing)?;
    let Some(text) = decode(&bytes) else { return Err(crate::unsupported(extension)) };
    let what = match extension {
        "md" | "markdown" => "Markdown",
        "csv" => "CSV",
        "tsv" => "TSV",
        "json" => "JSON",
        "xml" => "XML",
        "html" | "htm" => "web page",
        "yaml" | "yml" => "YAML",
        _ => "text",
    };
    if text.trim().is_empty() {
        return Err(Unread::Empty);
    }
    let lines = text.lines().count();
    let (text, cut) = capped(text.replace("\r\n", "\n"), limits.chars);
    let cut = if whole > limits.text_bytes {
        Some(format!("It is very long: only the first {} characters are here.", grouped(text.chars().count())))
    } else {
        cut
    };
    let extent = match extension {
        _ if whole > limits.text_bytes => String::new(),
        "csv" | "tsv" => crate::count(lines, "row"),
        _ => crate::count(lines, "line"),
    };
    Ok(Contents { what: what.into(), extent, pieces: vec![Piece::Text(text)], notes: cut.into_iter().collect() })
}

/// An old .doc, through the Mac's own reader for it.
pub(crate) fn old_word(path: &Path, limits: &Limits) -> Result<Contents, Unread> {
    let folder = cfg!(target_os = "macos").then(Scratch::new).flatten().ok_or_else(|| crate::unsupported("doc"))?;
    let out = folder.0.join("words.txt");
    let done = run(
        std::process::Command::new("/usr/bin/textutil").args(["-convert", "txt", "-encoding", "UTF-8", "-output"]).arg(&out).arg(path),
        limits,
    );
    let text = done.then(|| std::fs::read(&out).ok()).flatten().and_then(|b| decode(&b)).ok_or(Unread::Damaged("a Word document"))?;
    if text.trim().is_empty() {
        return Err(Unread::Empty);
    }
    let (text, cut) = capped(text, limits.chars);
    let mut notes = vec!["It is an older Word file: its words came through, but not its pictures.".to_string()];
    notes.extend(cut);
    Ok(Contents { what: "Word".into(), extent: String::new(), pieces: vec![Piece::Text(text)], notes })
}

pub(crate) fn read_rtf(bytes: &[u8], limits: &Limits) -> Result<Contents, Unread> {
    let (text, pictures) = rtf(bytes);
    if text.trim().is_empty() {
        return Err(Unread::Empty);
    }
    let (text, cut) = capped(text, limits.chars);
    let mut notes: Vec<String> = cut.into_iter().collect();
    if pictures > 0 {
        notes.push(format!("{} in it left out.", if pictures == 1 { "1 picture was".to_string() } else { format!("{pictures} pictures were") }));
    }
    Ok(Contents { what: "rich text".into(), extent: String::new(), pieces: vec![Piece::Text(text.trim().to_string())], notes })
}

/// The words of a rich text file, and how many pictures it holds. Groups
/// that are not the text - fonts, colours, styles, pictures, anything marked
/// as skippable - are passed over.
fn rtf(bytes: &[u8]) -> (String, usize) {
    let mut out = String::new();
    let mut pictures = 0;
    // Whether each open group is passed over, and how many bytes stand in
    // for a Unicode letter in it.
    let mut groups: Vec<(bool, usize)> = vec![(false, 1)];
    let mut skip_bytes = 0;
    let mut at = 0;
    let mut high: Option<u16> = None;
    while at < bytes.len() {
        let (hidden, stand_in) = groups.last().copied().unwrap_or((false, 1));
        match bytes[at] {
            b'{' => {
                groups.push((hidden, stand_in));
                skip_bytes = 0;
                at += 1;
            }
            b'}' => {
                if groups.len() > 1 {
                    groups.pop();
                }
                skip_bytes = 0;
                at += 1;
            }
            b'\\' => {
                let Some(&next) = bytes.get(at + 1) else { break };
                if next == b'\'' {
                    let hex = bytes.get(at + 2..at + 4).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
                    at += 4;
                    if skip_bytes > 0 {
                        skip_bytes -= 1;
                    } else if let Some(byte) = hex.filter(|_| !hidden) {
                        out.push_str(&encoding_rs::WINDOWS_1252.decode_without_bom_handling(&[byte]).0);
                    }
                    continue;
                }
                if !next.is_ascii_alphabetic() {
                    at += 2;
                    match next {
                        b'\\' | b'{' | b'}' if !hidden => out.push(next as char),
                        b'~' if !hidden => out.push(' '),
                        b'\n' | b'\r' if !hidden => out.push('\n'),
                        b'*' => {
                            if let Some(group) = groups.last_mut() {
                                group.0 = true;
                            }
                        }
                        _ => {}
                    }
                    continue;
                }
                let start = at + 1;
                let mut end = start;
                while bytes.get(end).is_some_and(u8::is_ascii_alphabetic) {
                    end += 1;
                }
                let word = std::str::from_utf8(&bytes[start..end]).unwrap_or("");
                let digits = end;
                if bytes.get(end) == Some(&b'-') {
                    end += 1;
                }
                while bytes.get(end).is_some_and(u8::is_ascii_digit) {
                    end += 1;
                }
                let number: Option<i64> = std::str::from_utf8(&bytes[digits..end]).ok().and_then(|n| n.parse().ok());
                at = if bytes.get(end) == Some(&b' ') { end + 1 } else { end };
                match word {
                    "fonttbl" | "colortbl" | "stylesheet" | "info" | "header" | "footer" | "pict" | "object" | "themedata" | "datastore" => {
                        if word == "pict" && !hidden {
                            pictures += 1;
                        }
                        if let Some(group) = groups.last_mut() {
                            group.0 = true;
                        }
                    }
                    "uc" => {
                        if let Some(group) = groups.last_mut() {
                            group.1 = number.unwrap_or(1).clamp(0, 8) as usize;
                        }
                    }
                    "u" => {
                        let unit = number.unwrap_or(0).rem_euclid(65536) as u16;
                        if !hidden {
                            match (high.take(), unit) {
                                (Some(first), _) => out.extend(char::decode_utf16([first, unit]).flatten()),
                                (None, 0xD800..=0xDBFF) => high = Some(unit),
                                (None, _) => out.extend(char::decode_utf16([unit]).flatten()),
                            }
                        }
                        skip_bytes = stand_in;
                    }
                    "bin" => at = at.saturating_add(number.unwrap_or(0).max(0) as usize),
                    _ if hidden => {}
                    "par" | "line" | "row" | "sect" | "page" => out.push('\n'),
                    "tab" => out.push('\t'),
                    "cell" => out.push_str(" | "),
                    "emdash" => out.push('—'),
                    "endash" => out.push('–'),
                    "bullet" => out.push('•'),
                    "lquote" => out.push('‘'),
                    "rquote" => out.push('’'),
                    "ldblquote" => out.push('“'),
                    "rdblquote" => out.push('”'),
                    _ => {}
                }
            }
            b'\r' | b'\n' => at += 1,
            byte => {
                at += 1;
                if skip_bytes > 0 {
                    skip_bytes -= 1;
                } else if !hidden {
                    out.push_str(&encoding_rs::WINDOWS_1252.decode_without_bom_handling(&[byte]).0);
                }
            }
        }
    }
    (out, pictures)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_read_in_the_encoding_it_was_saved() {
        assert_eq!(decode("Größe 5 µm".as_bytes()).unwrap(), "Größe 5 µm");
        assert_eq!(decode(b"Gr\xF6\xDFe 5 \xB5m").unwrap(), "Größe 5 µm", "as Windows programs save it");
        let little: Vec<u8> = [0xFF, 0xFE].into_iter().chain("Größe".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        assert_eq!(decode(&little).unwrap(), "Größe");
        let bare: Vec<u8> = "a longer line of text".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(decode(&bare).unwrap(), "a longer line of text");
        assert_eq!(decode(b"\xEF\xBB\xBFok").unwrap(), "ok");
        assert_eq!(decode(&[0, 1, 2, 3, 200, 0, 0, 9]), None, "a program is not text");
        assert_eq!(decode(&"ab\u{20AC}".as_bytes()[..4]).unwrap(), "ab", "cut in the middle of a letter");
    }

    #[test]
    fn rich_text_gives_its_words_and_nothing_else() {
        let source = br"{\rtf1\ansi{\fonttbl{\f0 Helvetica;}}{\colortbl;\red0\green0\blue0;}{\*\generator Riched20;}\f0\fs24 Colour: \b matt\b0  black\par Gr\'f6\'dfe \u8364?5 \{net\}{\pict\pngblip 89504e47}\par}";
        let (text, pictures) = rtf(source);
        assert_eq!(text.trim(), "Colour: matt black\nGröße €5 {net}");
        assert_eq!(pictures, 1);
    }

    #[test]
    fn long_text_is_cut_at_a_line_and_says_so() {
        let text = "a line of text\n".repeat(100);
        let (cut, said) = capped(text, 200);
        assert!(cut.ends_with("a line of text") && cut.chars().count() <= 200);
        assert_eq!(said.unwrap(), "It is long: the first 194 of 1,500 characters are here.");
        assert_eq!(capped("short".into(), 200), ("short".into(), None));
    }
}
