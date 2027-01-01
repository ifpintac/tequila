//! Whole files, read as the application reads them. Every one is made here,
//! byte by byte or part by part, so that what it should say is known.

use super::*;
use std::io::Write;

/// A file with a name of its own, gone when the test is.
struct File(PathBuf);

impl File {
    fn new(name: &str, bytes: &[u8]) -> File {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let folder = std::env::temp_dir().join(format!("tequila-documents-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join(name);
        std::fs::write(&path, bytes).unwrap();
        File(path)
    }

    fn read(&self) -> Result<Document, Unread> {
        self.within(&Limits::default())
    }

    fn within(&self, limits: &Limits) -> Result<Document, Unread> {
        read(&self.0, limits, &AtomicBool::new(false))
    }
}

impl Drop for File {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
    }
}

fn text(document: &Document) -> String {
    document.pieces.iter().filter_map(|p| if let Piece::Text(t) = p { Some(t.as_str()) } else { None }).collect::<Vec<_>>().join("\n")
}

/// A PDF of pages this wide and high, in points, each with its drawing
/// instructions; `/F1` is Helvetica.
pub(crate) fn pdf(pages: &[(f32, f32, String)]) -> Vec<u8> {
    let mut objects = vec!["<< /Type /Catalog /Pages 2 0 R >>".to_string(), String::new(), "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into()];
    let mut kids = String::new();
    for (width, height, content) in pages {
        kids.push_str(&format!("{} 0 R ", objects.len() + 1));
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] /Contents {} 0 R /Resources << /Font << /F1 3 0 R >> >> >>",
            objects.len() + 2
        ));
        objects.push(format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()));
    }
    objects[1] = format!("<< /Type /Pages /Kids [{kids}] /Count {} >>", pages.len());
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut places = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        places.push(out.len());
        out.extend(format!("{} 0 obj\n{object}\nendobj\n", i + 1).bytes());
    }
    let xref = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
    for at in places {
        out.extend(format!("{at:010} 00000 n \n").bytes());
    }
    out.extend(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).bytes());
    out
}

fn line(words: &str, x: f32, y: f32, size: f32) -> String {
    format!("BT /F1 {size} Tf {x} {y} Td ({words}) Tj ET\n")
}

fn zipped(parts: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, bytes) in parts {
        zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn png(width: usize, height: usize, rgb: [u8; 3]) -> Vec<u8> {
    let rgba: Vec<u8> = (0..width * height).flat_map(|_| [rgb[0], rgb[1], rgb[2], 255]).collect();
    encode_picture(width, height, &rgba, 4096, usize::MAX).png
}

/// The colour in the middle of a picture.
fn middle(picture: &Picture) -> [u8; 3] {
    let mut reader = png::Decoder::new(picture.png.as_slice()).read_info().unwrap();
    let mut pixels = vec![0; reader.output_buffer_size()];
    reader.next_frame(&mut pixels).unwrap();
    let at = (picture.height / 2 * picture.width + picture.width / 2) * 3;
    pixels[at..at + 3].try_into().unwrap()
}

#[test]
fn a_pdf_gives_its_words_and_pictures_of_its_pages() {
    let file = File::new(
        "spec.pdf",
        &pdf(&[
            (595.0, 842.0, line("Finish spec", 60.0, 760.0, 24.0) + &line("Body: matt black, RAL 9005", 60.0, 700.0, 12.0) + "0.9 0 0 rg 200 371 200 100 re f"),
            (595.0, 842.0, line("Second page", 60.0, 760.0, 12.0)),
        ]),
    );
    let read = file.read().unwrap();
    assert_eq!((read.kind, read.what.as_str(), read.extent.as_str(), read.name.as_str()), (Kind::Pdf, "PDF", "2 pages", "spec.pdf"));
    assert!(read.notes.is_empty(), "{:?}", read.notes);
    let said = text(&read);
    assert!(said.contains("[Page 1]\nFinish spec\n\nBody: matt black, RAL 9005"), "{said}");
    assert!(said.contains("[Page 2]\nSecond page"), "{said}");
    let pictures: Vec<&Picture> = read.pictures().collect();
    assert_eq!(pictures.iter().map(|p| p.label.as_str()).collect::<Vec<_>>(), ["page 1", "page 2"]);
    assert_eq!(pictures[0].height, 1536);
    let [r, g, b] = middle(pictures[0]);
    assert!(r > 200 && g < 40 && b < 40, "the red panel in the middle of the page shows: {r} {g} {b}");
    assert_eq!(middle(pictures[1]), [255; 3], "on white paper");
    assert!(matches!(&read.pieces[..], [Piece::Text(_), Piece::Picture(_), Piece::Text(_), Piece::Picture(_)]), "each page's picture follows its words");
}

/// A sheet of drawings in one picture is too small to read, so it comes
/// with its four corners closer too.
#[test]
fn a_large_drawing_comes_with_close_ups() {
    let file = File::new("plan.pdf", &pdf(&[(2384.0, 1684.0, line("12.5", 1900.0, 200.0, 8.0) + "0 0.6 0 rg 1650 330 300 250 re f")]));
    let read = file.read().unwrap();
    let labels: Vec<&str> = read.pictures().map(|p| p.label.as_str()).collect();
    assert_eq!(labels.len(), 5);
    assert_eq!((labels[0], labels[4]), ("page 1", "page 1, bottom right, closer"));
    let corner = middle(read.pictures().last().unwrap());
    assert!(corner[1] > 120 && corner[0] < 40, "{corner:?}");
}

#[test]
fn a_long_pdf_gives_all_its_words_and_says_which_pages_it_pictured() {
    let mut pages: Vec<_> = (0..40).map(|i| (595.0, 842.0, line(&format!("Words of page {}", i + 1), 60.0, 700.0, 12.0))).collect();
    pages[29].2.push_str(&"60 100 40 40 re f\n".repeat(30));
    let read = File::new("manual.pdf", &pdf(&pages)).read().unwrap();
    assert!(text(&read).contains("Words of page 40"));
    let labels: Vec<&str> = read.pictures().map(|p| p.label.as_str()).collect();
    assert_eq!(labels.len(), 8);
    assert!(labels.contains(&"page 30"), "the page with a drawing on it is among them: {labels:?}");
    assert_eq!(read.notes, ["Pictures were made of 8 of the 40 pages: pages 1 to 7 and 30. The rest came through as text only."]);
    let read = File::new("manual.pdf", &pdf(&pages)).within(&Limits { pages: 10, ..Limits::default() }).unwrap();
    assert!(read.notes[0].contains("first 10 of 40"), "{:?}", read.notes);
}

#[test]
fn an_illustrator_file_is_read_by_the_pdf_in_it() {
    let read = File::new("label.ai", &pdf(&[(120.0, 60.0, line("LABEL", 10.0, 20.0, 12.0))])).read().unwrap();
    assert_eq!(read.what, "Illustrator");
    assert!(text(&read).contains("LABEL"));
    assert!(matches!(File::new("old.ai", b"%!PS-Adobe-3.0 binary \x00\x01\x02\x03").read(), Err(Unread::Unsupported(_))));
}

/// Made on a Mac with the password "sample"; everything else here is made
/// as the test runs, and this could not be without writing the encryption.
const LOCKED: &[u8] = include_bytes!("../tests/locked.pdf");

#[test]
fn a_locked_file_says_that_it_is_locked() {
    assert_eq!(File::new("locked.pdf", LOCKED).read(), Err(Unread::Locked));
    assert!(Unread::Locked.to_string().contains("password"));
    // A Word, Excel or PowerPoint file with a password is put whole into an
    // old-style container.
    for name in ["spec.docx", "colours.xlsx", "deck.pptx"] {
        let mut container = cfb::CompoundFile::create(std::io::Cursor::new(Vec::new())).unwrap();
        container.create_stream("/EncryptionInfo").unwrap().write_all(&[4, 0, 4, 0]).unwrap();
        container.create_stream("/EncryptedPackage").unwrap().write_all(&[7; 5000]).unwrap();
        container.flush().unwrap();
        assert_eq!(File::new(name, &container.into_inner().into_inner()).read(), Err(Unread::Locked), "{name}");
    }
    let open = zipped(&[
        ("mimetype", b"application/vnd.oasis.opendocument.text"),
        ("META-INF/manifest.xml", b"<manifest:manifest><manifest:encryption-data/></manifest:manifest>"),
        ("content.xml", b"\x01\x02"),
    ]);
    assert_eq!(File::new("spec.odt", &open).read(), Err(Unread::Locked));
}

#[test]
fn a_damaged_file_says_so_and_never_crashes() {
    let whole = pdf(&[(595.0, 842.0, line("Finish spec", 60.0, 760.0, 24.0))]);
    let docx = zipped(&[("word/document.xml", b"<w:document><w:body><w:p><w:r><w:t>Hello</w:t></w:r></w:p></w:body></w:document>")]);
    for (name, bytes) in [
        ("empty-inside.pdf", b"%PDF-1.7\nnothing here".to_vec()),
        ("not.pdf", b"just words".to_vec()),
        ("cut.docx", docx[..docx.len() / 2].to_vec()),
        ("words.docx", b"just words".to_vec()),
        ("words.xlsx", b"just words".to_vec()),
        ("words.pptx", b"just words".to_vec()),
        ("cut.png", png(40, 40, [9, 9, 9])[..60].to_vec()),
        ("words.jpg", b"just words".to_vec()),
        ("broken.svg", b"<svg><rect".to_vec()),
        ("old.xls", [&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1][..], &[0; 600]].concat()),
    ] {
        let error = File::new(name, &bytes).read().unwrap_err();
        assert!(matches!(error, Unread::Damaged(_)), "{name}: {error:?}");
        assert!(error.to_string().contains("may be damaged"), "{error}");
    }
    // Bytes knocked out here and there: whatever comes of it, an answer.
    for step in [7, 31, 101] {
        let mut bytes = whole.clone();
        for i in (step..bytes.len()).step_by(step) {
            bytes[i] ^= 0x55;
        }
        let _ = File::new("mangled.pdf", &bytes).read();
        let mut bytes = docx.clone();
        for i in (step..bytes.len()).step_by(step) {
            bytes[i] ^= 0x55;
        }
        let _ = File::new("mangled.docx", &bytes).read();
    }
    assert_eq!(File::new("nothing.pdf", b"").read(), Err(Unread::Empty));
    let gone = File::new("gone.pdf", b"x").0.clone();
    assert!(matches!(read(&gone, &Limits::default(), &AtomicBool::new(false)), Err(Unread::Missing(_))));
}

#[test]
fn a_file_over_the_limit_is_refused_with_both_sizes() {
    let limits = Limits { file_bytes: 2048, text_bytes: 1000, ..Limits::default() };
    let error = File::new("big.pdf", &[b"%PDF-1.4\n".as_slice(), &vec![b' '; 4096]].concat()).within(&limits).unwrap_err();
    assert_eq!(error, Unread::TooLarge { bytes: 4105, limit: 2048 });
    assert_eq!(error.to_string(), "It is 4 KB, and a file can be up to 2 KB.");
    // Plain text is cut instead: the beginning of a log is still of use.
    let read = File::new("big.log", "a line\n".repeat(1000).as_bytes()).within(&limits).unwrap();
    assert!(text(&read).len() <= 1000 && read.notes[0].contains("only the first"), "{:?}", read.notes);
}

#[test]
fn a_word_file_gives_its_words_tables_comments_and_pictures_in_order() {
    let body = r#"<?xml version="1.0"?><w:document xmlns:w="w" xmlns:r="r" xmlns:a="a" xmlns:mc="mc"><w:body>
        <w:p><w:pPr><w:pStyle w:val="Heading1"/><w:tabs><w:tab w:val="left" w:pos="720"/></w:tabs></w:pPr><w:r><w:t>Finishes</w:t></w:r></w:p>
        <w:p><w:r><w:t xml:space="preserve">Matt &amp; </w:t></w:r><w:r><w:t>gloss &#8364;5</w:t></w:r><w:del><w:r><w:delText>gone</w:delText></w:r></w:del></w:p>
        <w:p><w:pPr><w:numPr/></w:pPr><w:r><w:t>First point</w:t></w:r></w:p>
        <w:p><mc:AlternateContent><mc:Choice><w:r><a:blip r:embed="rId5"/></w:r></mc:Choice><mc:Fallback><w:r><w:t>twice</w:t></w:r></mc:Fallback></mc:AlternateContent></w:p>
        <w:tbl><w:tr><w:tc><w:p><w:r><w:t>Knob</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>RAL</w:t></w:r></w:p><w:p><w:r><w:t>9005</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
        <w:p><w:r><a:blip r:embed="rId6"/><a:blip r:embed="rId7"/><w:t>After</w:t></w:r></w:p>
        </w:body></w:document>"#;
    let rels = r#"<Relationships><Relationship Id="rId5" Target="media/image1.png"/><Relationship Id="rId6" Target="media/drawing.emf"/>
        <Relationship Id="rId7" Target="file:///etc/hosts" TargetMode="External"/></Relationships>"#;
    let comments = r#"<w:comments><w:comment w:author="Ana"><w:p><w:r><w:t>Warmer grey here</w:t></w:r></w:p></w:comment></w:comments>"#;
    let file = File::new(
        "brief.docx",
        &zipped(&[
            ("word/document.xml", body.as_bytes()),
            ("word/_rels/document.xml.rels", rels.as_bytes()),
            ("word/media/image1.png", &png(30, 20, [200, 30, 40])),
            ("word/media/drawing.emf", b"\x01\0\0\0"),
            ("word/comments.xml", comments.as_bytes()),
            ("word/header1.xml", b"<w:hdr><w:p><w:r><w:t>Draft 3</w:t></w:r></w:p></w:hdr>"),
            ("docProps/app.xml", b"<Properties><Pages>4</Pages></Properties>"),
        ]),
    );
    let read = file.read().unwrap();
    assert_eq!((read.kind, read.what.as_str(), read.extent.as_str()), (Kind::Word, "Word", "4 pages"));
    let [Piece::Text(before), Piece::Picture(picture), Piece::Text(after)] = &read.pieces[..] else { panic!("{:?}", read.pieces) };
    assert_eq!(before, "# Finishes\nMatt & gloss €5\n- First point");
    assert_eq!((picture.label.as_str(), middle(picture)), ("picture 1 in the document", [200, 30, 40]));
    assert!(after.starts_with("| Knob | RAL / 9005 |\n\nAfter"), "{after}");
    assert!(after.contains("[Comments]\nAna: Warmer grey here") && after.contains("[At the top of the pages]\nDraft 3"), "{after}");
    assert!(!after.contains("twice") && !before.contains("gone"));
    assert_eq!(read.notes, ["1 picture was left out, of a kind that cannot be read here."]);
}

#[test]
fn a_presentation_gives_its_slides_in_their_order_with_the_notes() {
    let slide = |words: &str, extra: &str| {
        format!(r#"<p:sld xmlns:p="p"{extra}><p:cSld><a:p><a:r><a:t>{words}</a:t></a:r></a:p><a:blip r:embed="rId2"/></p:cSld></p:sld>"#).into_bytes()
    };
    let rels = |target: &str, notes: &str| {
        format!(r#"<Relationships><Relationship Id="rId2" Target="{target}"/>{notes}</Relationships>"#).into_bytes()
    };
    let file = File::new(
        "deck.pptx",
        &zipped(&[
            ("ppt/presentation.xml", br#"<p:presentation xmlns:r="r"><p:sldIdLst><p:sldId id="256" r:id="rId9"/><p:sldId id="257" r:id="rId3"/></p:sldIdLst></p:presentation>"#),
            (
                "ppt/_rels/presentation.xml.rels",
                br#"<Relationships><Relationship Id="rId3" Target="slides/slide1.xml"/><Relationship Id="rId9" Target="slides/slide2.xml"/></Relationships>"#,
            ),
            ("ppt/slides/slide1.xml", &slide("Shown last", " show=\"0\"")),
            ("ppt/slides/slide2.xml", &slide("Shown first", "")),
            ("ppt/slides/_rels/slide1.xml.rels", &rels("../media/b.png", "")),
            ("ppt/slides/_rels/slide2.xml.rels", &rels("../media/a.png", r#"<Relationship Id="rId4" Target="../notesSlides/notesSlide1.xml"/>"#)),
            ("ppt/notesSlides/notesSlide1.xml", b"<p:notes><a:p><a:r><a:t>Say hello</a:t></a:r></a:p><a:p><a:fld><a:t>1</a:t></a:fld></a:p></p:notes>"),
            ("ppt/media/a.png", &png(8, 8, [10, 200, 10])),
            ("ppt/media/b.png", &png(8, 8, [10, 10, 200])),
        ]),
    );
    let read = file.read().unwrap();
    assert_eq!((read.kind, read.extent.as_str()), (Kind::Slides, "2 slides"));
    let said = text(&read);
    assert!(said.contains("[Slide 1]\nShown first") && said.contains("[Slide 2, hidden]\nShown last"), "{said}");
    assert!(said.contains("Speaker notes: Say hello") && !said.contains("hello\n1"), "{said}");
    let pictures: Vec<(&str, [u8; 3])> = read.pictures().map(|p| (p.label.as_str(), middle(p))).collect();
    assert_eq!(pictures, [("slide 1, picture 1", [10, 200, 10]), ("slide 2, picture 1", [10, 10, 200])]);
    assert!(read.notes.iter().any(|n| n.contains("attach a PDF")), "{:?}", read.notes);
}

fn workbook(sheet: &str) -> Vec<u8> {
    let two = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Secret</t></is></c></row></sheetData></worksheet>"#;
    zipped(&[
        (
            "[Content_Types].xml",
            br#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="xml" ContentType="application/xml"/></Types>"#,
        ),
        (
            "_rels/.rels",
            br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            br#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Colours" sheetId="1" r:id="rId1"/><sheet name="Old" sheetId="2" state="hidden" r:id="rId2"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/><Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/><Relationship Id="rId4" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/sharedStrings" Target="sharedStrings.xml"/></Relationships>"#,
        ),
        (
            "xl/styles.xml",
            br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><cellXfs count="2"><xf numFmtId="0"/><xf numFmtId="14" applyNumberFormat="1"/></cellXfs></styleSheet>"#,
        ),
        (
            "xl/sharedStrings.xml",
            br#"<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><si><t>Part</t></si><si><t>Colour</t></si><si><t>Knob</t></si></sst>"#,
        ),
        ("xl/worksheets/sheet1.xml", sheet.as_bytes()),
        ("xl/worksheets/sheet2.xml", two.as_bytes()),
        ("xl/media/image1.png", &png(8, 8, [1, 2, 3])),
    ])
}

#[test]
fn a_spreadsheet_gives_its_cells_where_they_stand() {
    let sheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>
        <row r="1"><c r="A1" t="s"><v>0</v></c><c r="C1" t="s"><v>1</v></c></row>
        <row r="4"><c r="A4" t="s"><v>2</v></c><c r="B4"><v>0.30000000000000004</v></c><c r="C4" s="1"><v>46086</v></c><c r="D4" t="b"><v>1</v></c></row>
        </sheetData></worksheet>"#;
    let read = File::new("colours.xlsx", &workbook(sheet)).read().unwrap();
    assert_eq!((read.kind, read.what.as_str(), read.extent.as_str()), (Kind::Sheet, "Excel", "2 sheets"));
    assert_eq!(
        text(&read),
        "[Sheet \"Colours\"]\n\tA\tB\tC\tD\n1\tPart\t\tColour\n4\tKnob\t0.3\t2026-03-05\tTRUE\n\n[Sheet \"Old\", hidden]\n\tA\n1\tSecret"
    );
    assert_eq!(read.pictures().map(|p| p.label.as_str()).collect::<Vec<_>>(), ["picture 1 in the workbook"]);
}

/// Two cells at opposite corners claim seventeen thousand million between
/// them; held whole they would take the computer down.
#[test]
fn a_sheet_with_a_cell_in_its_last_corner_is_read_all_the_same() {
    let sheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><dimension ref="A1:XFD1048576"/><sheetData>
        <row r="1"><c r="A1"><v>1</v></c></row><row r="1048576"><c r="B1048576"><v>2</v></c><c r="XFD1048576"><v>3</v></c></row></sheetData></worksheet>"#;
    let read = File::new("corners.xlsx", &workbook(sheet)).read().unwrap();
    assert!(text(&read).contains("1\t1\n1048576\t\t2\n"), "{}", text(&read));
    assert_eq!(read.notes, ["Only the first 200 columns are here."]);
}

#[test]
fn a_long_spreadsheet_stops_and_says_at_which_row() {
    let rows: String = (1..=5000).map(|r| format!(r#"<row r="{r}"><c r="A{r}"><v>{r}</v></c><c r="B{r}"><v>7</v></c></row>"#)).collect();
    let sheet = format!(r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>{rows}</sheetData></worksheet>"#);
    let read = File::new("long.xlsx", &workbook(&sheet)).within(&Limits { chars: 2000, ..Limits::default() }).unwrap();
    assert!(text(&read).len() < 2100);
    assert!(read.notes[0].starts_with("It is long: it stops at row ") && read.notes[0].ends_with("of the sheet \"Colours\"."), "{:?}", read.notes);
}

/// The Excel of 1997 to 2003, whose files are still about: its records
/// written one after another in the container Office used then.
#[test]
fn an_old_spreadsheet_is_read() {
    let record = |kind: u16, data: &[u8]| [&kind.to_le_bytes()[..], &(data.len() as u16).to_le_bytes(), data].concat();
    let begin = |what: u16| record(0x0809, &[&0x0600u16.to_le_bytes()[..], &what.to_le_bytes(), &[0; 12]].concat());
    let label = |row: u16, column: u16, words: &str| {
        let head = [row, column, 0, words.len() as u16].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>();
        record(0x0204, &[&head[..], &[0], words.as_bytes()].concat())
    };
    let bound = |at: u32| record(0x0085, &[&at.to_le_bytes()[..], &[0, 0, 6, 0], b"Colour"].concat());
    let head = begin(0x0005);
    let at = head.len() + bound(0).len() + 4;
    let number = record(0x0203, &[&[1, 0, 1, 0, 0, 0][..], &12.5f64.to_le_bytes()].concat());
    let book = [head, bound(at as u32), record(0x0A, &[]), begin(0x0010), label(0, 0, "Part"), label(1, 0, "Knob"), number, record(0x0A, &[])].concat();
    let mut container = cfb::CompoundFile::create_with_version(cfb::Version::V3, std::io::Cursor::new(Vec::new())).unwrap();
    container.create_stream("/Workbook").unwrap().write_all(&book).unwrap();
    container.flush().unwrap();
    let read = File::new("old.xls", &container.into_inner().into_inner()).read().unwrap();
    assert_eq!(text(&read), "[Sheet \"Colour\"]\n\tA\tB\n1\tPart\n2\tKnob\t12.5");
}

#[test]
fn open_document_files_are_read_too() {
    let letter = zipped(&[
        ("mimetype", b"application/vnd.oasis.opendocument.text"),
        (
            "content.xml",
            r#"<office:document-content><office:body><office:text><text:h text:outline-level="2">Finish</text:h><text:p>Matt<text:s text:c="2"/>black<text:line-break/><text:span>soft</text:span></text:p>
            <table:table><table:table-row><table:table-cell><text:p>a</text:p></table:table-cell><table:table-cell><text:p>b</text:p></table:table-cell></table:table-row></table:table>
            <text:p><draw:frame><draw:image xlink:href="Pictures/1.png"/></draw:frame></text:p></office:text></office:body></office:document-content>"#
                .as_bytes(),
        ),
        ("Pictures/1.png", &png(8, 8, [4, 5, 6])),
    ]);
    let read = File::new("letter.odt", &letter).read().unwrap();
    assert_eq!(text(&read), "## Finish\nMatt  black\nsoft\n| a | b |");
    assert_eq!(read.pictures().count(), 1);
    let sheet = zipped(&[
        ("mimetype", b"application/vnd.oasis.opendocument.spreadsheet"),
        (
            "content.xml",
            br#"<office:document-content><table:table table:name="One"><table:table-row><table:table-cell><text:p>Part</text:p></table:table-cell><table:table-cell table:number-columns-repeated="2"/><table:table-cell><text:p>4 mm</text:p></table:table-cell></table:table-row>
            <table:table-row table:number-rows-repeated="1000000"><table:table-cell table:number-columns-repeated="16384"/></table:table-row><table:table-row><table:table-cell><text:p>last</text:p></table:table-cell></table:table-row></table:table></office:document-content>"#,
        ),
    ]);
    let read = File::new("sizes.ods", &sheet).read().unwrap();
    assert_eq!(text(&read), "[Sheet \"One\"]\n\tA\tB\tC\tD\n1\tPart\t\t\t4 mm\n1000002\tlast");
}

/// A megabyte of noughts packs into a kilobyte, and so on without end.
#[test]
fn an_archive_that_unfolds_without_end_is_stopped() {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file("word/document.xml", zip::write::SimpleFileOptions::default()).unwrap();
    let block = vec![b' '; 1 << 20];
    for _ in 0..120 {
        zip.write_all(&block).unwrap();
    }
    let bytes = zip.finish().unwrap().into_inner();
    assert!(bytes.len() < 1 << 20);
    assert!(File::new("bomb.docx", &bytes).read().is_err());
}

#[test]
fn text_files_are_known_by_what_is_in_them() {
    let read = |name: &str, bytes: &[u8]| File::new(name, bytes).read();
    let csv = read("colours.csv", "Part;Farbe\nKnopf;Größe\n".as_bytes()).unwrap();
    assert_eq!((csv.what.as_str(), csv.extent.as_str(), text(&csv).as_str()), ("CSV", "2 rows", "Part;Farbe\nKnopf;Größe\n"));
    assert_eq!(read("notes.md", b"# Notes").unwrap().what, "Markdown");
    assert_eq!(read("a.json", b"{\"a\":1}").unwrap().what, "JSON");
    assert_eq!(read("shader.osl", b"shader x() {}").unwrap().what, "text", "an unknown name with text in it");
    assert_eq!(read("LICENSE", b"words").unwrap().kind, Kind::Text);
    assert_eq!(text(&read("letter.rtf", br"{\rtf1 Dear \b you\b0}").unwrap()), "Dear you");
    assert_eq!(read("blank.txt", b"  \n\n").unwrap_err(), Unread::Empty);
}

#[test]
fn a_kind_it_cannot_read_says_what_to_do_instead() {
    let says = |name: &str| File::new(name, b"\x00\x01\x02\x03\x04 binary \x00\x00").read().unwrap_err().to_string();
    assert!(says("deck.key").contains("Export it as a PDF"));
    assert!(says("clip.mp4").contains("video"));
    assert!(says("plan.dwg").contains("CAD"));
    assert!(says("thing.xyz").contains(".xyz"));
    let zip = File::new("files.zip", &zipped(&[("a.txt", b"a")])).read().unwrap_err().to_string();
    assert!(zip.contains("Unpack it"), "{zip}");
}

#[test]
fn pictures_of_every_common_kind_come_through() {
    let red = File::new("red.png", &png(3000, 1500, [220, 20, 30])).read().unwrap();
    assert_eq!((red.kind, red.what.as_str(), red.extent.as_str()), (Kind::Picture, "PNG picture", "3000 × 1500"));
    let picture = red.pictures().next().unwrap();
    assert_eq!((picture.width, picture.height, middle(picture)), (1536, 768, [220, 20, 30]));
    let svg = File::new("logo.svg", br##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"><rect width="40" height="20" fill="#E4002B"/><text y="9">ACME &amp; Co</text><image href="other.png" width="4" height="4"/></svg>"##)
        .read()
        .unwrap();
    assert_eq!(svg.kind, Kind::Drawing);
    assert_eq!(text(&svg), "Words in it: ACME & Co\nColours it uses: #E4002B");
    assert_eq!(svg.pictures().next().unwrap().width, 1536, "a drawing has no size of its own");
    assert_eq!(svg.notes, ["It names pictures in other files, which were left out."]);
}

/// An iPhone's photographs, and an old Word file, through the Mac's own
/// readers; elsewhere the file says what to do.
#[test]
fn what_the_system_reads_is_read_on_a_mac_and_explained_elsewhere() {
    let source = File::new("photo.png", &png(400, 300, [30, 140, 60]));
    let heic = source.0.with_file_name("photo.heic");
    let made = cfg!(target_os = "macos")
        && std::process::Command::new("/usr/bin/sips")
            .args(["-s", "format", "heic"])
            .arg(&source.0)
            .arg("--out")
            .arg(&heic)
            .output()
            .is_ok_and(|o| o.status.success())
        && heic.exists();
    if made {
        let read = read(&heic, &Limits::default(), &AtomicBool::new(false)).unwrap();
        assert_eq!((read.what.as_str(), read.extent.as_str()), ("HEIC picture", "400 × 300"));
        let [r, g, b] = middle(read.pictures().next().unwrap());
        assert!(r.abs_diff(30) < 12 && g.abs_diff(140) < 12 && b.abs_diff(60) < 12, "{r} {g} {b}");
    }
    if !cfg!(target_os = "macos") {
        let error = File::new("photo.heic", b"\0\0\0\x18ftypheic\0\0\0\0").read().unwrap_err().to_string();
        assert!(error.contains("Save it as a JPEG"), "{error}");
        assert!(!reads(Path::new("photo.heic")));
    }
}

#[test]
fn reading_goes_on_apart_and_stops_when_it_is_dropped() {
    let file = File::new("spec.pdf", &pdf(&[(595.0, 842.0, line("Hello", 60.0, 760.0, 24.0))]));
    let (woke, wake) = std::sync::mpsc::channel();
    let reading = Reading::start(file.0.clone(), Limits::default(), move || woke.send(()).unwrap());
    wake.recv_timeout(Duration::from_secs(60)).unwrap();
    assert_eq!(reading.poll().unwrap().unwrap().extent, "1 page");
    let stop = AtomicBool::new(true);
    assert_eq!(read(&file.0, &Limits::default(), &stop), Err(Unread::Stopped));
}

#[test]
fn sizes_read_as_a_person_says_them() {
    assert_eq!([12, 2048, 860_000, 2_500_000, 104_857_600].map(size), ["12 bytes", "2 KB", "840 KB", "2.4 MB", "100 MB"]);
}
