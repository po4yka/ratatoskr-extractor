//! Reads a data table into a plain grid, and refuses a table that only arranges a page.

use crate::convert::{collapse, inline_text, is_limited};
use crate::dom::{Child, Element};

/// Cells of the largest grid that is built. A span can ask for far more cells than the input has
/// bytes, so the grid needs its own limit.
const MAX_GRID_CELLS: usize = 65_536;

/// A rectangular grid of cell texts. It is empty when the source table has no text.
#[derive(Debug)]
pub(crate) struct DataTable {
    pub(crate) caption: Option<String>,
    pub(crate) header: Vec<String>,
    pub(crate) rows: Vec<Vec<String>>,
}

/// Reads `table`, or returns `None` when it is a layout table and its content stands for itself.
///
/// A layout table declares `role="presentation"`, has one column, holds a block that a cell cannot
/// keep (a table, code, a quote, a heading, or two paragraphs in one cell), or asks for a grid above
/// the limit.
pub(crate) fn read(table: Element<'_>) -> Option<DataTable> {
    if matches!(table.attr("role"), Some("presentation" | "none")) || holds_blocks(table) {
        return None;
    }
    let source_rows = table
        .elements()
        .filter(|element| element.name() == "tr")
        .collect::<Vec<_>>();
    let mut rows = grid(&source_rows)?;
    let width = rows
        .iter()
        .filter_map(|row| row.iter().rposition(|cell| !cell.is_empty()))
        .max()
        .map_or(0, |last| last + 1);
    // One column of text is a layout; no text at all is an empty table.
    if width == 1 {
        return None;
    }
    if rows.len().saturating_mul(width) > MAX_GRID_CELLS {
        return None;
    }
    for row in &mut rows {
        row.resize(width, String::new());
    }
    let has_header = source_rows.first().is_some_and(|row| is_header(*row));
    let mut rows = rows.into_iter();
    let header = if has_header { rows.next() } else { None }
        .filter(|row| row.iter().any(|cell| !cell.is_empty()))
        .unwrap_or_default();
    Some(DataTable {
        caption: table
            .elements()
            .find(|element| element.name() == "caption")
            .map(|caption| collapse(&inline_text(caption)))
            .filter(|caption| !caption.is_empty()),
        header,
        rows: rows
            .filter(|row| row.iter().any(|cell| !cell.is_empty()))
            .collect(),
    })
}

fn holds_blocks(table: Element<'_>) -> bool {
    let mut paragraphs = 0_usize;
    for element in table.elements().skip(1) {
        match element.name() {
            "table" | "pre" | "blockquote" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                return true;
            }
            "td" | "th" => paragraphs = 0,
            "p" => paragraphs += 1,
            _ => {}
        }
        if paragraphs > 1 {
            return true;
        }
    }
    false
}

/// The first row is the header when the source puts it in `thead` or makes every cell a `th`.
fn is_header(row: Element<'_>) -> bool {
    let in_head = row
        .ancestors()
        .nth(1)
        .is_some_and(|parent| parent.name() == "thead");
    in_head || (cells(row).next().is_some() && cells(row).all(|cell| cell.name() == "th"))
}

fn cells(row: Element<'_>) -> impl Iterator<Item = Element<'_>> {
    row.children().filter_map(|child| match child {
        Child::Element(cell) if matches!(cell.name(), "td" | "th") => Some(cell),
        _ => None,
    })
}

/// Places the cells in columns. The text of a spanned cell is in its first place only; the other
/// places are empty, so that no text is repeated and the columns stay aligned.
fn grid(source_rows: &[Element<'_>]) -> Option<Vec<Vec<String>>> {
    let mut built = 0_usize;
    // For each column, the rows below that a cell above still covers.
    let mut covered: Vec<usize> = Vec::new();
    let mut rows = Vec::with_capacity(source_rows.len());
    for source in source_rows {
        let mut row = Vec::new();
        for cell in cells(*source) {
            fill_covered(&mut row, &mut covered);
            let text = if is_limited(cell) {
                String::new()
            } else {
                collapse(&inline_text(cell))
            };
            let below = span(cell, "rowspan", 65_534).saturating_sub(1);
            let columns = span(cell, "colspan", 1_000);
            if built + row.len() + columns > MAX_GRID_CELLS {
                return None;
            }
            row.push(text);
            row.resize(row.len() + columns - 1, String::new());
            if covered.len() < row.len() {
                covered.resize(row.len(), 0);
            }
            if let Some(columns) = covered.get_mut(row.len() - columns..row.len()) {
                columns.fill(below);
            }
        }
        // What is still covered to the right of the last cell stays covered in the next row.
        for left in covered.iter_mut().skip(row.len()) {
            *left = left.saturating_sub(1);
        }
        built += row.len();
        rows.push(row);
    }
    Some(rows)
}

fn fill_covered(row: &mut Vec<String>, covered: &mut [usize]) {
    while let Some(left) = covered.get_mut(row.len()).filter(|left| **left > 0) {
        *left -= 1;
        row.push(String::new());
    }
}

/// A span between 1 and the limit of the HTML Standard. `rowspan=0` reaches the end of its section;
/// it is read as 1, which can shift the cells below but loses none.
fn span(cell: Element<'_>, name: &str, limit: usize) -> usize {
    cell.attr(name)
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(1)
        .clamp(1, limit)
}
