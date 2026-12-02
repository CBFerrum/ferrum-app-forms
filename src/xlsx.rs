//! Results as a spreadsheet. Every cell is written as what it is: a number as a number, everything else as text, never
//! as a formula (a respondent's answer that starts with `=` stays text a spreadsheet will not run).

use ferrum_kernel::{Error, Result};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use rust_xlsxwriter::{Color, Format, FormatBorder, Workbook, XlsxError};
use std::str::FromStr;

/// Longest text a spreadsheet cell holds.
const CELL_CHARS: usize = 32_000;

fn built(e: XlsxError) -> Error {
    Error::internal(format!("building a spreadsheet: {e}"))
}

/// What one cell is written as.
#[derive(Debug, PartialEq)]
enum Cell {
    Number(f64),
    Text(String),
}

/// A cell of a column that holds numbers is one when it reads as one; everything else is text.
fn cell(numeric: bool, v: &str) -> Cell {
    match numeric.then(|| Decimal::from_str(v).ok().and_then(|d| d.to_f64())).flatten() {
        Some(n) => Cell::Number(n),
        None => Cell::Text(v.chars().take(CELL_CHARS).collect()),
    }
}

/// A sheet named `name` with a header row (bold, in view) and `rows`; `numeric[i]` says column `i` holds numbers. Cells
/// are written only as numbers (`write_number`) or text (`write_string`), never by `write`, which would run text that
/// starts with `=` as a formula.
pub fn workbook(name: &str, header: &[String], numeric: &[bool], rows: &[Vec<String>]) -> Result<Vec<u8>> {
    let mut book = Workbook::new();
    let sheet = book.add_worksheet();
    // Sheet names are short and take no [ ] : * ? / \
    let title: String = name.chars().filter(|c| !"[]:*?/\\".contains(*c)).take(31).collect();
    sheet.set_name(if title.trim().is_empty() { "Responses" } else { title.trim() }).map_err(built)?;
    let head = Format::new().set_bold().set_background_color(Color::RGB(0xE8EEF7)).set_border_bottom(FormatBorder::Thin);
    for (c, h) in header.iter().enumerate() {
        sheet.write_string_with_format(0, c as u16, h, &head).map_err(built)?;
    }
    sheet.set_freeze_panes(1, 0).map_err(built)?;
    for (r, row) in rows.iter().enumerate() {
        for (c, v) in row.iter().enumerate().filter(|(_, v)| !v.is_empty()) {
            match cell(numeric.get(c).copied().unwrap_or(false), v) {
                Cell::Number(n) => sheet.write_number(r as u32 + 1, c as u16, n).map_err(built)?,
                Cell::Text(t) => sheet.write_string(r as u32 + 1, c as u16, t).map_err(built)?,
            };
        }
    }
    book.save_to_buffer().map_err(built)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_are_typed_not_formulas() {
        assert_eq!(cell(false, "=1+1"), Cell::Text("=1+1".into()), "a formula in a text column is text");
        assert_eq!(cell(true, "12.50"), Cell::Number(12.5));
        assert_eq!(cell(true, "=2"), Cell::Text("=2".into()), "a number column's cell that is no number is text, never a formula");
        assert_eq!(cell(true, "x"), Cell::Text("x".into()));
        assert_eq!(cell(false, "12.50"), Cell::Text("12.50".into()), "a text answer stays as typed");
    }

    #[test]
    fn a_workbook_is_made_whatever_the_title_and_cells() {
        let rows = vec![vec!["=1+1".to_string(), "12.50".to_string(), "@SUM(A1)".to_string(), "x".repeat(40_000)]];
        let bytes = workbook("Order: results/2026 [a]", &["a".into(), "b".into(), "c".into(), "d".into()], &[false, true, false, false], &rows).unwrap();
        assert!(bytes.starts_with(b"PK"), "a zip");
        assert!(workbook("???", &[], &[], &[]).is_ok(), "a title that is nothing but forbidden characters");
    }
}
