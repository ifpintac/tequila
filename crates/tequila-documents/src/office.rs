//! Word and PowerPoint files, and their OpenDocument counterparts: ZIP
//! archives of XML, read here for their words, tables, notes and pictures in
//! the order they come.
//!
//! How a page or slide looks is not in them, only what it is made of; that
//! takes the program that wrote it. A person who needs the look saves a PDF,
//! and a presentation says so.

use crate::picture::{encode, Picture, Scratch};
use crate::text::capped;
use crate::{count, Contents, Kind, Limits, Piece, Unread, Watch};
use quick_xml::events::{BytesRef, BytesStart, Event};
use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::path::Path;

/// The most one archive may unpack to: a few kilobytes can be made to
/// inflate without end.
const MOST_UNPACKED: u64 = 512 << 20;
/// The most one part of it may be.
const MOST_PART: u64 = 96 << 20;

/// Marks a picture's place in text while it is put together: private-use
/// letters, which are taken out of the file's own words.
const PICTURE_START: char = '\u{F8FE}';
const PICTURE_END: char = '\u{F8FF}';

/// Whether an old-style container is a new-style file behind a password:
/// that is the one thing Office puts in it under these names.
pub(crate) fn is_encrypted(bytes: &[u8]) -> bool {
    let name: Vec<u8> = "EncryptedPackage".encode_utf16().flat_map(u16::to_le_bytes).collect();
    bytes.windows(name.len()).any(|w| w == name)
}

pub(crate) struct Archive {
    zip: zip::ZipArchive<Cursor<Vec<u8>>>,
    left: u64,
}

impl Archive {
    pub(crate) fn open(bytes: Vec<u8>) -> Option<Archive> {
        Some(Archive { zip: zip::ZipArchive::new(Cursor::new(bytes)).ok()?, left: MOST_UNPACKED })
    }

    pub(crate) fn names(&self) -> Vec<String> {
        self.zip.file_names().filter_map(|n| n.ok().map(|n| n.into_owned())).collect()
    }

    pub(crate) fn part(&mut self, name: &str) -> Option<Vec<u8>> {
        let most = MOST_PART.min(self.left);
        let mut out = Vec::new();
        self.zip.by_name(name).ok()?.take(most + 1).read_to_end(&mut out).ok()?;
        if out.len() as u64 > most {
            return None;
        }
        self.left -= out.len() as u64;
        Some(out)
    }

    fn xml(&mut self, name: &str) -> Option<String> {
        crate::text::decode(&self.part(name)?)
    }

    /// Whether everything in it unpacks to no more than it should: asked
    /// before handing the archive to a reader with no such limit.
    pub(crate) fn unpacks_within_reason(&mut self) -> bool {
        let mut left = MOST_UNPACKED;
        for i in 0..self.zip.len() {
            let Ok(file) = self.zip.by_index(i) else { continue };
            match std::io::copy(&mut file.take(left + 1), &mut std::io::sink()) {
                Ok(n) if n <= left => left -= n,
                Ok(_) => return false,
                Err(_) => {}
            }
        }
        true
    }
}

/// What a ZIP archive holds, by what is in it, and whether it is an
/// OpenDocument one.
pub(crate) fn kind(path: &Path) -> Option<(Kind, bool)> {
    let file = std::fs::File::open(path).ok()?;
    let mut zip = zip::ZipArchive::new(std::io::BufReader::new(file)).ok()?;
    let has = |zip: &zip::ZipArchive<_>, name: &str| zip.index_for_name(name).is_some();
    if has(&zip, "word/document.xml") {
        return Some((Kind::Word, false));
    }
    if has(&zip, "ppt/presentation.xml") {
        return Some((Kind::Slides, false));
    }
    if has(&zip, "xl/workbook.xml") || has(&zip, "xl/workbook.bin") {
        return Some((Kind::Sheet, false));
    }
    let mut says = String::new();
    zip.by_name("mimetype").ok()?.take(200).read_to_string(&mut says).ok()?;
    match says.trim().strip_prefix("application/vnd.oasis.opendocument.")? {
        "text" => Some((Kind::Word, true)),
        "spreadsheet" => Some((Kind::Sheet, true)),
        "presentation" => Some((Kind::Slides, true)),
        _ => None,
    }
}

pub(crate) fn read(bytes: Vec<u8>, limits: &Limits, watch: &Watch) -> Result<Contents, Unread> {
    let mut archive = Archive::open(bytes).ok_or(Unread::Damaged("an Office file"))?;
    let mut contents = if let Some(body) = archive.xml("word/document.xml") {
        word(&mut archive, &body, limits, watch)?
    } else if let Some(deck) = archive.xml("ppt/presentation.xml") {
        slides(&mut archive, &deck, limits, watch)?
    } else {
        open_document(&mut archive, limits, watch)?
    };
    cap(&mut contents, limits.chars);
    Ok(contents)
}

/// Hold a document to `most` characters, dropping what comes after.
fn cap(contents: &mut Contents, most: usize) {
    let mut left = most;
    let mut cut = false;
    for piece in &mut contents.pieces {
        if let Piece::Text(text) = piece {
            let (kept, said) = capped(std::mem::take(text), left);
            left -= kept.chars().count().min(left);
            cut |= said.is_some();
            *text = kept;
        }
    }
    contents.pieces.retain(|p| !matches!(p, Piece::Text(t) if t.trim().is_empty()));
    if cut {
        contents.notes.push(format!("It is long: only the first {} characters are here.", crate::text::grouped(most)));
    }
}

/// An attribute by its name without the prefix, which writers choose freely.
fn attribute(e: &BytesStart, name: &str) -> Option<String> {
    e.attributes().flatten().find(|a| a.key.local_name().as_ref() == name).and_then(|a| a.normalized_value(quick_xml::XmlVersion::Explicit1_0).ok().map(|v| v.into_owned()))
}

/// What `&amp;` and its like stand for. Entities a file defines itself are
/// not followed: they are how a small file is made to unfold into a huge one.
pub(crate) fn entity(r: &BytesRef) -> String {
    if let Ok(Some(c)) = r.resolve_char_ref() {
        return c.to_string();
    }
    match r.xml10_content().as_ref() {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        _ => "",
    }
    .to_string()
}

fn relations(archive: &mut Archive, part: &str) -> HashMap<String, String> {
    let (folder, file) = part.rsplit_once('/').unwrap_or(("", part));
    let mut out = HashMap::new();
    let Some(xml) = archive.xml(&format!("{folder}/_rels/{file}.rels")) else { return out };
    let mut reader = quick_xml::Reader::from_str(&xml);
    loop {
        match reader.read_event() {
            Ok(Event::Start(e) | Event::Empty(e)) if e.local_name().as_ref() == "Relationship" => {
                // One pointing outside the file is somebody else's address,
                // or another file on this computer: never followed.
                if attribute(&e, "TargetMode").is_some_and(|m| m.eq_ignore_ascii_case("external")) {
                    continue;
                }
                if let (Some(id), Some(target)) = (attribute(&e, "Id"), attribute(&e, "Target")) {
                    out.insert(id, resolve(folder, &target));
                }
            }
            Ok(Event::Eof) | Err(_) => return out,
            _ => {}
        }
    }
}

/// A part's full name from one written relative to `folder`.
fn resolve(folder: &str, target: &str) -> String {
    if let Some(whole) = target.strip_prefix('/') {
        return whole.to_string();
    }
    let mut parts: Vec<&str> = folder.split('/').filter(|p| !p.is_empty()).collect();
    for part in target.split('/') {
        match part {
            ".." => {
                parts.pop();
            }
            "." | "" => {}
            _ => parts.push(part),
        }
    }
    parts.join("/")
}

/// Text put together from a stream of tags, with tables' cells gathered
/// aside until their row is whole.
#[derive(Default)]
struct Flow {
    base: String,
    cells: Vec<String>,
    rows: Vec<Vec<String>>,
    /// The archive names of the pictures whose places are marked.
    pictures: Vec<String>,
    /// Charts and diagrams, which are drawn by the program and not here.
    drawn: usize,
}

impl Flow {
    fn text(&mut self) -> &mut String {
        self.cells.last_mut().unwrap_or(&mut self.base)
    }

    fn say(&mut self, words: &str) {
        let out = self.text();
        out.extend(words.chars().filter(|c| !matches!(*c, PICTURE_START | PICTURE_END)));
    }

    fn end_line(&mut self) {
        let out = self.text();
        while out.ends_with(' ') {
            out.pop();
        }
        // One empty line is a paragraph's space; more is layout.
        if !out.ends_with("\n\n") && !out.is_empty() {
            out.push('\n');
        }
    }

    fn picture(&mut self, name: Option<&String>) {
        let Some(name) = name else { return };
        if !self.pictures.contains(name) {
            self.pictures.push(name.clone());
            let mark = format!("{PICTURE_START}{}{PICTURE_END}", self.pictures.len() - 1);
            self.text().push_str(&mark);
        }
    }

    fn start_cell(&mut self) {
        self.cells.push(String::new());
    }

    fn end_cell(&mut self) {
        let Some(cell) = self.cells.pop() else { return };
        let cell = cell.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" / ");
        match self.rows.last_mut() {
            Some(row) => row.push(cell),
            None => self.say(&cell),
        }
    }

    fn end_row(&mut self) {
        let Some(row) = self.rows.pop() else { return };
        if row.iter().any(|c| !c.is_empty()) {
            let out = self.text();
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&format!("| {} |\n", row.join(" | ")));
        }
    }
}

/// The words of a WordprocessingML or DrawingML part, whose paragraphs, runs
/// and tables go by the same names.
fn flow(xml: &str, relations: &HashMap<String, String>, flow: &mut Flow) {
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut in_text = false;
    loop {
        let event = match reader.read_event() {
            Ok(event) => event,
            Err(_) => return,
        };
        let empty = matches!(event, Event::Empty(_));
        match &event {
            Event::Start(e) | Event::Empty(e) => {
                let name = e.local_name();
                match name.as_ref() {
                    // The same thing again for programs that cannot read the
                    // first way it was written.
                    "Fallback" if !empty => {
                        let end = e.to_end().into_owned();
                        if reader.read_to_end(end.name()).is_err() {
                            return;
                        }
                    }
                    "t" => in_text = !empty,
                    "tab" if attribute(e, "pos").is_none() => flow.say("\t"),
                    "br" | "cr" => flow.say("\n"),
                    "noBreakHyphen" => flow.say("-"),
                    "p" if empty => flow.end_line(),
                    "pStyle" => {
                        let style = attribute(e, "val").unwrap_or_default().to_ascii_lowercase();
                        if style == "title" {
                            flow.say("# ");
                        } else if let Some(level) = style.strip_prefix("heading").and_then(|n| n.parse::<usize>().ok()) {
                            flow.say(&format!("{} ", "#".repeat(level.clamp(1, 6))));
                        }
                    }
                    "numPr" => flow.say("- "),
                    "comment" => {
                        if let Some(author) = attribute(e, "author") {
                            flow.say(&format!("{author}: "));
                        }
                    }
                    "tr" if !empty => flow.rows.push(Vec::new()),
                    "tc" if !empty => flow.start_cell(),
                    "blip" => flow.picture(attribute(e, "embed").and_then(|id| relations.get(&id))),
                    "imagedata" => flow.picture(attribute(e, "id").and_then(|id| relations.get(&id))),
                    "chart" | "relIds" if attribute(e, "id").or_else(|| attribute(e, "dm")).is_some() => flow.drawn += 1,
                    _ => {}
                }
            }
            Event::End(e) => match e.local_name().as_ref() {
                "t" => in_text = false,
                "p" => flow.end_line(),
                "tc" => flow.end_cell(),
                "tr" => flow.end_row(),
                "tbl" => flow.say("\n"),
                _ => {}
            },
            Event::Text(t) if in_text => flow.say(&t.xml10_content()),
            Event::CData(t) if in_text => flow.say(&t.xml10_content()),
            Event::GeneralRef(r) if in_text => flow.say(&entity(r)),
            Event::Eof => return,
            _ => {}
        }
    }
}

/// Pictures taken out of an archive, up to a limit, with a count of the
/// rest.
struct Taker<'a> {
    limits: &'a Limits,
    scratch: Option<Scratch>,
    taken: usize,
    over: usize,
    unread: usize,
}

impl Taker<'_> {
    fn new(limits: &Limits) -> Taker<'_> {
        Taker { limits, scratch: Scratch::new(), taken: 0, over: 0, unread: 0 }
    }

    fn take(&mut self, archive: &mut Archive, name: &str, label: String) -> Option<Picture> {
        if self.taken >= self.limits.pictures {
            self.over += 1;
            return None;
        }
        let extension = crate::extension(Path::new(name));
        let picture = (|| {
            let bytes = archive.part(name)?;
            let (width, height, rgba) = if extension == "svg" {
                tequila_texture::svg::rasterize_alone(&bytes, self.limits.side as u32).ok()?
            } else {
                // Named by us, not by the archive.
                let file = self.scratch.as_ref()?.0.join(format!("{}.{extension}", self.taken + self.unread));
                std::fs::write(&file, &bytes).ok()?;
                let shown = tequila_texture::Image::load_shown(&file).ok();
                let _ = std::fs::remove_file(&file);
                shown?
            };
            let mut rgba = rgba;
            crate::picture::ground(&mut rgba);
            Some(Picture { label, ..encode(width, height, &rgba, self.limits.side, self.limits.picture_bytes) })
        })();
        match picture {
            Some(_) => self.taken += 1,
            None => self.unread += 1,
        }
        picture
    }

    fn say(&self, drawn: usize, notes: &mut Vec<String>) {
        let were = |n: usize, one: &str| if n == 1 { format!("1 {one} was") } else { format!("{n} {one}s were") };
        if self.over > 0 {
            notes.push(format!("{} left out: at most {} pictures are taken from one file.", were(self.over, "more picture"), self.limits.pictures));
        }
        if self.unread > 0 {
            notes.push(format!("{} left out, of a kind that cannot be read here.", were(self.unread, "picture")));
        }
        if drawn > 0 {
            notes.push(format!("{} left out. A PDF of the file shows them.", were(drawn, "chart or diagram")));
        }
    }
}

/// `flow`'s text with each picture put in at its place.
fn settle(flow: &Flow, archive: &mut Archive, taker: &mut Taker, label: impl Fn(usize) -> String, watch: &Watch, pieces: &mut Vec<Piece>) {
    let mut out: Vec<Piece> = Vec::new();
    let mut rest = flow.base.as_str();
    let mut text = String::new();
    while let Some((before, after)) = rest.split_once(PICTURE_START) {
        text.push_str(before);
        let (number, after) = after.split_once(PICTURE_END).unwrap_or(("", after));
        rest = after;
        let Some(name) = number.parse::<usize>().ok().and_then(|n| flow.pictures.get(n)) else { continue };
        if watch.late() {
            taker.over += 1;
            continue;
        }
        if let Some(picture) = taker.take(archive, name, label(taker.taken + 1)) {
            out.push(Piece::Text(std::mem::take(&mut text)));
            out.push(Piece::Picture(picture));
        }
    }
    text.push_str(rest);
    out.push(Piece::Text(text));
    for piece in out {
        match piece {
            Piece::Text(t) if t.trim().is_empty() => {}
            Piece::Text(t) => pieces.push(Piece::Text(t.trim_matches('\n').to_string())),
            picture => pieces.push(picture),
        }
    }
}

fn word(archive: &mut Archive, body: &str, limits: &Limits, watch: &Watch) -> Result<Contents, Unread> {
    let mut main = Flow::default();
    let related = relations(archive, "word/document.xml");
    flow(body, &related, &mut main);
    let mut names = archive.names();
    names.sort();
    let mut extras: Vec<(&str, String)> = Vec::new();
    for name in &names {
        let Some(file) = name.strip_prefix("word/").filter(|f| f.ends_with(".xml") && !f.contains('/')) else { continue };
        let what = match file {
            _ if file.starts_with("header") => "At the top of the pages",
            _ if file.starts_with("footer") => "At the foot of the pages",
            "footnotes.xml" | "endnotes.xml" => "Notes",
            "comments.xml" => "Comments",
            _ => continue,
        };
        let Some(xml) = archive.xml(name) else { continue };
        let mut part = Flow::default();
        flow(&xml, &HashMap::new(), &mut part);
        let text = part.base.trim().to_string();
        if !text.is_empty() && !extras.iter().any(|(_, seen)| *seen == text) {
            extras.push((what, text));
        }
    }
    for (what, text) in extras {
        main.base.push_str(&format!("\n\n[{what}]\n{text}\n"));
    }
    let mut pieces = Vec::new();
    let mut taker = Taker::new(limits);
    settle(&main, archive, &mut taker, |n| format!("picture {n} in the document"), watch, &mut pieces);
    let mut notes = Vec::new();
    taker.say(main.drawn, &mut notes);
    // Word writes down how many pages it came to when it last laid it out.
    let pages = archive
        .xml("docProps/app.xml")
        .and_then(|xml| xml.split_once("<Pages>").and_then(|(_, rest)| rest.split_once('<')).and_then(|(n, _)| n.trim().parse::<usize>().ok()));
    Ok(Contents { what: "Word".into(), extent: pages.filter(|&n| n > 0).map(|n| count(n, "page")).unwrap_or_default(), pieces, notes })
}

fn slides(archive: &mut Archive, deck: &str, limits: &Limits, watch: &Watch) -> Result<Contents, Unread> {
    let related = relations(archive, "ppt/presentation.xml");
    let mut order = Vec::new();
    let mut reader = quick_xml::Reader::from_str(deck);
    loop {
        match reader.read_event() {
            Ok(Event::Start(e) | Event::Empty(e)) if e.local_name().as_ref() == "sldId" => {
                // Its own number is an `id` too; the relation's has a prefix.
                let id = e.attributes().flatten().find(|a| a.key.local_name().as_ref() == "id" && a.key.prefix().is_some());
                if let Some(name) = id.and_then(|a| related.get(a.normalized_value(quick_xml::XmlVersion::Explicit1_0).ok()?.as_ref()).cloned()) {
                    order.push(name);
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    let mut pieces = Vec::new();
    let mut taker = Taker::new(limits);
    let mut drawn = 0;
    let total = order.len();
    let mut done = 0;
    for (i, name) in order.iter().take(limits.pages).enumerate() {
        if watch.late() {
            break;
        }
        done = i + 1;
        let Some(xml) = archive.xml(name) else { continue };
        let related = relations(archive, name);
        let mut slide = Flow::default();
        flow(&xml, &related, &mut slide);
        if let Some(notes) = related.values().find(|t| t.contains("notesSlide")).and_then(|n| archive.xml(n)) {
            let mut said = Flow::default();
            flow(&notes, &HashMap::new(), &mut said);
            // The slide's number stands in the notes as a line of its own.
            let said: Vec<&str> = said.base.lines().map(str::trim).filter(|l| !l.is_empty() && l.parse::<usize>().is_err()).collect();
            if !said.is_empty() {
                slide.base.push_str(&format!("\nSpeaker notes: {}\n", said.join("\n")));
            }
        }
        let hidden = xml.split_once("<p:sld").is_some_and(|(_, rest)| rest.split('>').next().unwrap_or("").contains("show=\"0\""));
        pieces.push(Piece::Text(format!("[Slide {}{}]", i + 1, if hidden { ", hidden" } else { "" })));
        drawn += slide.drawn;
        let before = taker.taken;
        settle(&slide, archive, &mut taker, |n| format!("slide {}, picture {}", i + 1, n - before), watch, &mut pieces);
    }
    let mut notes = Vec::new();
    if done < total {
        notes.push(format!("Only the first {done} of {total} slides were read."));
    }
    taker.say(drawn, &mut notes);
    if total > 0 {
        notes.push("Slides come through as their words and pictures, not as they look. For the look of them, attach a PDF.".into());
    }
    Ok(Contents { what: "PowerPoint".into(), extent: count(total, "slide"), pieces: joined(pieces), notes })
}

/// Neighbouring stretches of text made one.
fn joined(pieces: Vec<Piece>) -> Vec<Piece> {
    let mut out: Vec<Piece> = Vec::new();
    for piece in pieces {
        match (out.last_mut(), piece) {
            (Some(Piece::Text(before)), Piece::Text(text)) => {
                before.push_str(if text.starts_with("[Slide") { "\n\n" } else { "\n" });
                before.push_str(&text);
            }
            (_, piece) => out.push(piece),
        }
    }
    out
}

fn open_document(archive: &mut Archive, limits: &Limits, watch: &Watch) -> Result<Contents, Unread> {
    if archive.xml("META-INF/manifest.xml").is_some_and(|m| m.contains("encryption-data")) {
        return Err(Unread::Locked);
    }
    let xml = archive.xml("content.xml").ok_or(Unread::Damaged("an OpenDocument file"))?;
    let mut main = Flow::default();
    let mut slide = 0;
    let mut reader = quick_xml::Reader::from_str(&xml);
    let mut paragraphs = 0usize;
    loop {
        let Ok(event) = reader.read_event() else { break };
        let empty = matches!(event, Event::Empty(_));
        match &event {
            Event::Start(e) | Event::Empty(e) => match e.local_name().as_ref() {
                "p" if !empty => paragraphs += 1,
                "h" if !empty => {
                    paragraphs += 1;
                    let level = attribute(e, "outline-level").and_then(|n| n.parse::<usize>().ok()).unwrap_or(1);
                    main.say(&format!("{} ", "#".repeat(level.clamp(1, 6))));
                }
                "s" if paragraphs > 0 => {
                    let n = attribute(e, "c").and_then(|n| n.parse::<usize>().ok()).unwrap_or(1);
                    main.say(&" ".repeat(n.min(80)));
                }
                "tab" if paragraphs > 0 => main.say("\t"),
                "line-break" if paragraphs > 0 => main.say("\n"),
                "list-item" if !empty => main.say("- "),
                "page" if !empty => {
                    slide += 1;
                    main.say(&format!("\n[Slide {slide}]\n"));
                }
                "notes" if !empty => main.say("Speaker notes: "),
                "table-row" if !empty => main.rows.push(Vec::new()),
                "table-cell" if !empty => main.start_cell(),
                "image" => {
                    let name = attribute(e, "href").filter(|h| h.starts_with("Pictures/"));
                    main.picture(name.as_ref());
                }
                _ => {}
            },
            Event::End(e) => match e.local_name().as_ref() {
                "p" | "h" => {
                    paragraphs = paragraphs.saturating_sub(1);
                    main.end_line();
                }
                "table-cell" => main.end_cell(),
                "table-row" => main.end_row(),
                _ => {}
            },
            Event::Text(t) if paragraphs > 0 => main.say(&t.xml10_content()),
            Event::GeneralRef(r) if paragraphs > 0 => main.say(&entity(r)),
            Event::Eof => break,
            _ => {}
        }
    }
    let mut pieces = Vec::new();
    let mut taker = Taker::new(limits);
    settle(&main, archive, &mut taker, |n| format!("picture {n} in the file"), watch, &mut pieces);
    let mut notes = Vec::new();
    taker.say(0, &mut notes);
    Ok(Contents {
        what: if slide > 0 { "presentation".into() } else { "document".into() },
        extent: if slide > 0 { count(slide, "slide") } else { String::new() },
        pieces,
        notes,
    })
}

/// An OpenDocument spreadsheet: its cells as they are shown there.
pub(crate) fn read_open_sheets(bytes: Vec<u8>, limits: &Limits, watch: &Watch) -> Result<Contents, Unread> {
    let mut archive = Archive::open(bytes).ok_or(Unread::Damaged("a spreadsheet"))?;
    if archive.xml("META-INF/manifest.xml").is_some_and(|m| m.contains("encryption-data")) {
        return Err(Unread::Locked);
    }
    let xml = archive.xml("content.xml").ok_or(Unread::Damaged("a spreadsheet"))?;
    let mut table = crate::sheet::Table::new(limits);
    let mut reader = quick_xml::Reader::from_str(&xml);
    let (mut row, mut column) = (0u32, 0u32);
    let (mut rows_repeated, mut columns_repeated) = (1u32, 1u32);
    let mut cell = String::new();
    let mut in_words = false;
    let mut shapes = 0usize;
    let times = |e: &BytesStart, name: &str| attribute(e, name).and_then(|n| n.parse::<u32>().ok()).unwrap_or(1).max(1);
    while !table.full() && !watch.late() {
        let Ok(event) = reader.read_event() else { break };
        let empty = matches!(event, Event::Empty(_));
        match &event {
            Event::Start(e) | Event::Empty(e) => match e.local_name().as_ref() {
                "table" if !empty => {
                    table.start(&attribute(e, "name").unwrap_or_default(), false);
                    row = 0;
                }
                "table-row" => {
                    (column, rows_repeated) = (0, times(e, "number-rows-repeated"));
                    if empty {
                        row = row.saturating_add(rows_repeated);
                    }
                }
                "table-cell" | "covered-table-cell" => {
                    columns_repeated = times(e, "number-columns-repeated");
                    cell.clear();
                    if empty {
                        column = column.saturating_add(columns_repeated);
                    }
                }
                "shapes" if !empty => shapes += 1,
                "p" if !empty && shapes == 0 => {
                    in_words = true;
                    if !cell.is_empty() {
                        cell.push('\n');
                    }
                }
                _ => {}
            },
            Event::End(e) => match e.local_name().as_ref() {
                "p" => in_words = false,
                "shapes" => shapes = shapes.saturating_sub(1),
                "table-cell" | "covered-table-cell" => {
                    // The same value over and over is written once with a
                    // count, which can be a whole column's worth.
                    for i in 0..columns_repeated.min(64) {
                        table.cell(row, column.saturating_add(i), &cell);
                    }
                    column = column.saturating_add(columns_repeated);
                }
                "table-row" => row = row.saturating_add(rows_repeated),
                "table" => table.end(),
                _ => {}
            },
            Event::Text(t) if in_words => cell.push_str(&t.xml10_content()),
            Event::GeneralRef(r) if in_words => cell.push_str(&entity(r)),
            Event::Eof => break,
            _ => {}
        }
    }
    table.end();
    Ok(table.finish("spreadsheet", Vec::new(), watch))
}

/// The pictures laid on a workbook's sheets.
pub(crate) fn workbook_pictures(archive: &mut Archive, limits: &Limits, notes: &mut Vec<String>) -> Vec<Piece> {
    let mut names: Vec<String> = archive.names().into_iter().filter(|n| n.starts_with("xl/media/")).collect();
    names.sort_by_key(|n| (n.len(), n.clone()));
    let mut taker = Taker::new(limits);
    let mut pieces = Vec::new();
    for name in &names {
        if let Some(picture) = taker.take(archive, name, format!("picture {} in the workbook", taker.taken + 1)) {
            pieces.push(Piece::Picture(picture));
        }
    }
    let charts = archive.names().iter().filter(|n| n.starts_with("xl/charts/chart")).count();
    taker.say(charts, notes);
    pieces
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_part_is_found_from_where_it_is_named() {
        assert_eq!(resolve("ppt/slides", "../media/image1.png"), "ppt/media/image1.png");
        assert_eq!(resolve("word", "media/image1.png"), "word/media/image1.png");
        assert_eq!(resolve("word", "/word/media/image1.png"), "word/media/image1.png");
        assert_eq!(resolve("word", "../../../etc/passwd"), "etc/passwd", "still a name in the archive");
    }
}
