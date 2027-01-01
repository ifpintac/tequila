//! Spreadsheets as text: every sheet's cells in rows, numbered as the
//! program numbers them, so that "what is in C7" has an answer.

use crate::office::{workbook_pictures, Archive};
use crate::{count, Contents, Limits, Piece, Unread, Watch};
use calamine::{Data, ExcelDateTime, Reader, SheetType, SheetVisible};
use std::io::Cursor;

/// The most columns of a sheet kept; past this it is a data dump.
const MOST_COLUMNS: u32 = 200;

/// Sheets being written down, cell by cell, in order.
pub(crate) struct Table {
    most_chars: usize,
    chars: usize,
    text: String,
    body: String,
    name: String,
    hidden: bool,
    row: Option<u32>,
    written: u32,
    widest: u32,
    sheets: usize,
    wide: bool,
    cut: Option<String>,
}

impl Table {
    pub(crate) fn new(limits: &Limits) -> Table {
        Table {
            most_chars: limits.chars,
            chars: 0,
            text: String::new(),
            body: String::new(),
            name: String::new(),
            hidden: false,
            row: None,
            written: 0,
            widest: 0,
            sheets: 0,
            wide: false,
            cut: None,
        }
    }

    /// Whether there is no room for more.
    pub(crate) fn full(&self) -> bool {
        self.cut.is_some()
    }

    pub(crate) fn start(&mut self, name: &str, hidden: bool) {
        self.end();
        self.sheets += 1;
        self.name = name.to_string();
        self.hidden = hidden;
    }

    /// The next filled cell, counted from nought. Cells come along the row
    /// and down.
    pub(crate) fn cell(&mut self, row: u32, column: u32, value: &str) {
        let value = value.trim();
        if value.is_empty() || self.full() {
            return;
        }
        if column >= MOST_COLUMNS {
            self.wide = true;
            return;
        }
        if self.row != Some(row) {
            if self.chars + self.body.len() > self.most_chars {
                self.cut = Some(format!("It is long: it stops at row {} of the sheet \"{}\".", row, self.name));
                return;
            }
            if self.row.is_some() {
                self.body.push('\n');
            }
            self.body.push_str(&(row + 1).to_string());
            self.row = Some(row);
            self.written = 0;
        }
        while self.written <= column {
            self.body.push('\t');
            self.written += 1;
        }
        self.widest = self.widest.max(column + 1);
        // One cell, one line.
        for (i, line) in value.lines().map(str::trim).filter(|l| !l.is_empty()).enumerate() {
            if i > 0 {
                self.body.push_str(" / ");
            }
            self.body.push_str(&line.replace('\t', " "));
        }
    }

    pub(crate) fn end(&mut self) {
        if self.body.is_empty() {
            return;
        }
        if !self.text.is_empty() {
            self.text.push_str("\n\n");
        }
        self.text.push_str(&format!("[Sheet \"{}\"{}]\n", self.name, if self.hidden { ", hidden" } else { "" }));
        for column in 0..self.widest {
            self.text.push('\t');
            self.text.push_str(&letters(column));
        }
        self.text.push('\n');
        self.chars += self.body.len();
        self.text.push_str(&std::mem::take(&mut self.body));
        (self.row, self.widest) = (None, 0);
    }

    pub(crate) fn finish(self, what: &str, mut notes: Vec<String>, watch: &Watch) -> Contents {
        if self.wide {
            notes.push(format!("Only the first {MOST_COLUMNS} columns are here."));
        }
        if let Some(cut) = self.cut {
            notes.push(cut);
        } else if watch.late() {
            notes.push("It took too long to read, so the end of it is missing.".into());
        }
        let pieces = if self.text.is_empty() { Vec::new() } else { vec![Piece::Text(self.text)] };
        Contents { what: what.into(), extent: count(self.sheets, "sheet"), pieces, notes }
    }
}

/// A column's letters: A to Z, AA and on.
fn letters(mut column: u32) -> String {
    let mut out = String::new();
    loop {
        out.insert(0, (b'A' + (column % 26) as u8) as char);
        if column < 26 {
            return out;
        }
        column = column / 26 - 1;
    }
}

pub(crate) fn read(bytes: Vec<u8>, limits: &Limits, watch: &Watch) -> Result<Contents, Unread> {
    let mut table = Table::new(limits);
    if !bytes.starts_with(b"PK") {
        let mut book = calamine::Xls::new(Cursor::new(bytes)).map_err(|e| match e {
            calamine::XlsError::Password => Unread::Locked,
            _ => Unread::Damaged("a spreadsheet"),
        })?;
        for (name, hidden) in worksheets(book.sheets_metadata()) {
            if table.full() || watch.late() {
                break;
            }
            table.start(&name, hidden);
            // An old sheet has at most 65,536 rows of 256, so it is safe to
            // hold whole.
            let Ok(range) = book.worksheet_range(&name) else { continue };
            let (top, left) = range.start().unwrap_or((0, 0));
            for (row, column, value) in range.used_cells() {
                table.cell(top + row as u32, left + column as u32, &shown(value));
            }
        }
        table.end();
        return Ok(table.finish("Excel", Vec::new(), watch));
    }
    let mut archive = Archive::open(bytes.clone()).ok_or(Unread::Damaged("a spreadsheet"))?;
    if !archive.unpacks_within_reason() {
        return Err(Unread::Unsupported("It unpacks to more than can be read. Save the part that matters as its own file and attach that.".into()));
    }
    // Cell by cell, never a whole sheet at once: a sheet with one cell in
    // its first corner and one in its last claims seventeen thousand million.
    macro_rules! cells {
        ($book:expr) => {{
            let mut book = $book;
            for (name, hidden) in worksheets(book.sheets_metadata()) {
                if table.full() || watch.late() {
                    break;
                }
                table.start(&name, hidden);
                let Ok(mut cells) = book.worksheet_cells_reader(&name) else { continue };
                let mut n = 0usize;
                while let Ok(Some(cell)) = cells.next_cell() {
                    let (row, column) = cell.get_position();
                    table.cell(row, column, &shown(&Data::from(cell.get_value().clone())));
                    n += 1;
                    if table.full() || (n % 4096 == 0 && watch.late()) {
                        break;
                    }
                }
            }
        }};
    }
    if archive.names().iter().any(|n| n == "xl/workbook.bin") {
        cells!(calamine::Xlsb::new(Cursor::new(bytes)).map_err(|_| Unread::Damaged("a spreadsheet"))?);
    } else {
        cells!(calamine::Xlsx::new(Cursor::new(bytes)).map_err(|e| match e {
            calamine::XlsxError::Password => Unread::Locked,
            _ => Unread::Damaged("a spreadsheet"),
        })?);
    }
    table.end();
    let mut notes = Vec::new();
    let pictures = workbook_pictures(&mut archive, limits, &mut notes);
    let mut contents = table.finish("Excel", notes, watch);
    contents.pieces.extend(pictures);
    Ok(contents)
}

/// The sheets with cells in them, and whether each is hidden.
fn worksheets(sheets: &[calamine::Sheet]) -> Vec<(String, bool)> {
    sheets.iter().filter(|s| s.typ == SheetType::WorkSheet).map(|s| (s.name.clone(), s.visible != SheetVisible::Visible)).collect()
}

fn shown(value: &Data) -> String {
    match value {
        Data::Empty => String::new(),
        Data::String(s) | Data::DateTimeIso(s) | Data::DurationIso(s) => s.clone(),
        Data::Int(n) => n.to_string(),
        Data::Float(n) => number(*n),
        Data::Bool(b) => if *b { "TRUE" } else { "FALSE" }.into(),
        Data::DateTime(at) => moment(at),
        Data::Error(e) => e.to_string(),
        #[allow(unreachable_patterns)]
        other => other.to_string(),
    }
}

/// A number without the noise in its last digits: 0.3 rather than
/// 0.30000000000000004.
fn number(n: f64) -> String {
    let rounded: f64 = format!("{n:.12e}").parse().unwrap_or(n);
    rounded.to_string()
}

fn moment(at: &ExcelDateTime) -> String {
    let (year, month, day, hour, minute, second, _) = at.to_ymd_hms_milli();
    let clock = if second == 0 { format!("{hour:02}:{minute:02}") } else { format!("{hour:02}:{minute:02}:{second:02}") };
    if at.is_duration() {
        let whole = (at.as_f64() * 86_400.0).round() as i64;
        return format!("{}:{:02}:{:02}", whole / 3600, whole / 60 % 60, whole % 60);
    }
    if at.as_f64() < 1.0 {
        return clock;
    }
    let day = format!("{year:04}-{month:02}-{day:02}");
    if at.as_f64().fract() == 0.0 { day } else { format!("{day} {clock}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_are_lettered_as_the_program_letters_them() {
        assert_eq!([0, 25, 26, 27, 701, 702].map(letters), ["A", "Z", "AA", "AB", "ZZ", "AAA"]);
    }

    #[test]
    fn numbers_come_without_their_rounding_noise() {
        assert_eq!(number(0.1 + 0.2), "0.3");
        assert_eq!(number(1_234_567.0), "1234567");
        assert_eq!(number(-2.5), "-2.5");
    }
}
