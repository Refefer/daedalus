//! Tables: key/value pairs (two cells a row, no columns given) or a grid of up to
//! [`MAX_COLUMNS`] columns, optionally with a header and per-column alignment.

use serde::{Deserialize, Serialize};

use super::style::{Align, Color};
use super::{MAX_TABLE_ROWS, WidgetId};

pub const MAX_COLUMNS: usize = 5;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Column {
    #[serde(default)]
    pub label: String,
    /// Unset: numbers to the end, text to the start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub align: Option<Align>,
}

/// A cell: `"text"`, a number, or `{"text": ..., "color": ...}` for one that stands out (a
/// price that fell, a late train).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "RawCell", into = "RawCell")]
pub struct Cell {
    pub text: String,
    pub color: Option<Color>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged, expecting = "a cell is text, a number or {\"text\": ..., \"color\": ...}")]
enum RawCell {
    Plain(String),
    Number(serde_json::Number),
    Detailed(DetailedCell),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DetailedCell {
    #[serde(deserialize_with = "super::string_or_number")]
    text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    color: Option<Color>,
}

impl From<RawCell> for Cell {
    fn from(raw: RawCell) -> Self {
        match raw {
            RawCell::Plain(text) => Cell { text, color: None },
            RawCell::Number(n) => Cell { text: n.to_string(), color: None },
            RawCell::Detailed(DetailedCell { text, color }) => Cell { text, color },
        }
    }
}

impl From<Cell> for RawCell {
    fn from(cell: Cell) -> Self {
        match cell.color {
            None => RawCell::Plain(cell.text),
            color => RawCell::Detailed(DetailedCell { text: cell.text, color }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TableLayout {
    /// Rows of `[key, value]`: keys dim on the left, values on the right.
    KeyValue(Vec<[Cell; 2]>),
    /// Every row has exactly `columns.len()` cells (short rows are padded with blanks).
    Grid { columns: Vec<Column>, rows: Vec<Vec<Cell>> },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawTable", into = "RawTable")]
pub struct Table {
    pub id: Option<WidgetId>,
    pub layout: TableLayout,
    /// Alternate rows shaded.
    pub striped: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct RawTable {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<WidgetId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    columns: Option<Vec<Column>>,
    rows: Vec<Vec<Cell>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    striped: bool,
}

impl TryFrom<RawTable> for Table {
    type Error = String;
    fn try_from(raw: RawTable) -> Result<Self, String> {
        if raw.rows.is_empty() || raw.rows.len() > MAX_TABLE_ROWS {
            return Err(format!("rows: must have 1–{MAX_TABLE_ROWS} rows"));
        }
        if let Some(columns) = &raw.columns
            && (columns.is_empty() || columns.len() > MAX_COLUMNS)
        {
            return Err(format!("columns: 1–{MAX_COLUMNS} columns"));
        }
        let widest = raw.rows.iter().map(Vec::len).max().unwrap_or(0);
        let limit = raw.columns.as_ref().map_or(MAX_COLUMNS, Vec::len);
        if let Some(i) = raw.rows.iter().position(|r| r.is_empty() || r.len() > limit) {
            return Err(format!("rows[{i}]: 1–{limit} cells"));
        }
        let layout = match raw.columns {
            None if raw.rows.iter().all(|r| r.len() == 2) => TableLayout::KeyValue(
                raw.rows.into_iter().map(|r| <[Cell; 2]>::try_from(r).expect("two cells")).collect(),
            ),
            columns => {
                let columns = columns.unwrap_or_else(|| vec![Column::default(); widest]);
                let rows = raw
                    .rows
                    .into_iter()
                    .map(|mut r| {
                        r.resize(columns.len(), Cell::default());
                        r
                    })
                    .collect();
                TableLayout::Grid { columns, rows }
            }
        };
        Ok(Table { id: raw.id, layout, striped: raw.striped })
    }
}

impl From<Table> for RawTable {
    fn from(t: Table) -> Self {
        let (columns, rows) = match t.layout {
            TableLayout::KeyValue(rows) => (None, rows.into_iter().map(Vec::from).collect()),
            TableLayout::Grid { columns, rows } => (Some(columns), rows),
        };
        RawTable { id: t.id, columns, rows, striped: t.striped }
    }
}

/// A table row's padding each side, and the gap between its cells (`canvas.slint`).
pub const TABLE_PADDING: f32 = 6.0;
pub const TABLE_GAP: f32 = 10.0;
/// No column gets narrower than this.
const MIN_COLUMN: f32 = 36.0;

impl Table {
    /// Column labels and alignments (blank for key/value rows), and the rows as cells.
    pub fn grid(&self) -> (Vec<(&str, Option<Align>)>, Vec<Vec<&str>>) {
        match &self.layout {
            TableLayout::KeyValue(rows) => (
                vec![("", Some(Align::Start)), ("", Some(Align::End))],
                rows.iter().map(|r| r.iter().map(|c| c.text.as_str()).collect()).collect(),
            ),
            TableLayout::Grid { columns, rows } => (
                columns.iter().map(|c| (c.label.as_str(), c.align)).collect(),
                rows.iter().map(|r| r.iter().map(|c| c.text.as_str()).collect()).collect(),
            ),
        }
    }

    /// Each cell's colour, row by row as [`Table::grid`]'s.
    pub fn cell_colors(&self) -> Vec<Vec<Option<Color>>> {
        match &self.layout {
            TableLayout::KeyValue(rows) => rows.iter().map(|r| r.iter().map(|c| c.color).collect()).collect(),
            TableLayout::Grid { rows, .. } => rows.iter().map(|r| r.iter().map(|c| c.color).collect()).collect(),
        }
    }

    /// The colours it uses.
    pub(super) fn colors(&self) -> Vec<Color> {
        self.cell_colors().into_iter().flatten().flatten().collect()
    }

    /// Each column's alignment: as given, or to the end when most of its cells are figures.
    pub fn aligns(&self) -> Vec<Align> {
        let (columns, rows) = self.grid();
        columns
            .iter()
            .enumerate()
            .map(|(c, (_, align))| {
                align.unwrap_or_else(|| {
                    let figures = rows.iter().filter(|r| is_numeric(r[c])).count();
                    if figures * 2 > rows.len() { Align::End } else { Align::Start }
                })
            })
            .collect()
    }

    /// Column widths that fill a card `content_width` wide, each column as wide as its longest
    /// cell needs (shrunk evenly when they don't all fit, and the cells wrap). Room left over
    /// goes to the columns of text, so columns of figures sit together at the far side and
    /// tables with the same columns line up from card to card.
    pub fn column_widths(&self, content_width: u32) -> Vec<f32> {
        let (columns, rows) = self.grid();
        let n = columns.len();
        let aligns = self.aligns();
        // Only striped rows are inset: plain ones start level with the card's title and text.
        let padding = if self.striped { TABLE_PADDING } else { 0.0 };
        let available = (content_width as f32 - 2.0 * padding - TABLE_GAP * (n as f32 - 1.0)).max(n as f32 * MIN_COLUMN);
        let cells = |c: usize| rows.iter().map(move |r| r[c]).chain([columns[c].0]);
        let ems = |chars: usize| (chars as f32 * 18.0 * 0.55).max(MIN_COLUMN);
        let needs: Vec<f32> = (0..n).map(|c| ems(cells(c).map(|t| t.chars().count()).max().unwrap_or(0))).collect();
        let words: Vec<f32> = (0..n)
            .map(|c| ems(cells(c).flat_map(str::split_whitespace).map(|w| w.chars().count()).max().unwrap_or(0)))
            .collect();
        fit_columns(&needs, &words, &aligns, available)
    }

    /// The grid has a header row (some column has a label).
    pub fn has_header(&self) -> bool {
        matches!(&self.layout, TableLayout::Grid { columns, .. } if columns.iter().any(|c| !c.label.is_empty()))
    }

    pub(super) fn text_len(&self) -> usize {
        match &self.layout {
            TableLayout::KeyValue(rows) => rows.iter().map(|[k, v]| k.text.len() + v.text.len()).sum(),
            TableLayout::Grid { columns, rows } => {
                columns.iter().map(|c| c.label.len()).sum::<usize>() + rows.iter().flatten().map(|c| c.text.len()).sum::<usize>()
            }
        }
    }
}

/// Widths for columns needing `needs` that fill `available` exactly: extra space is shared in
/// proportion to need among the columns of text (those `aligns` starts; among them all when
/// none is); a
/// shortfall comes out of the widest columns first, but no column goes below its longest word
/// (`words`) while another can give way, so cells wrap between words.
fn fit_columns(needs: &[f32], words: &[f32], aligns: &[Align], available: f32) -> Vec<f32> {
    let total: f32 = needs.iter().sum();
    let mut widths: Vec<f32> = if total <= available {
        let grows = |c: usize| aligns[c] == Align::Start || !aligns.contains(&Align::Start);
        let growing: f32 = needs.iter().enumerate().filter(|&(c, _)| grows(c)).map(|(_, n)| n).sum();
        needs.iter().enumerate().map(|(c, n)| if grows(c) { n + (available - total) * n / growing } else { *n }).collect()
    } else {
        // Cap every column at the same width, the largest cap that fits.
        let mut sorted = needs.to_vec();
        sorted.sort_by(f32::total_cmp);
        let mut cap = available / needs.len() as f32;
        let mut rest = available;
        for (i, need) in sorted.iter().enumerate() {
            let left = (needs.len() - i) as f32;
            if need * left <= rest {
                rest -= need;
            } else {
                cap = rest / left;
                break;
            }
        }
        let mut widths: Vec<f32> = needs.iter().map(|n| n.min(cap)).collect();
        // Raise columns cut below a word, taken from the others' room above their own words.
        let short: f32 = widths.iter().zip(words).map(|(w, m)| (m - w).max(0.0)).sum();
        let spare: f32 = widths.iter().zip(words).map(|(w, m)| (w - m).max(0.0)).sum();
        if short > 0.0 && spare > 0.0 {
            let take = short.min(spare);
            for (w, m) in widths.iter_mut().zip(words) {
                *w = if *w < *m { *w + (m - *w) * take / short } else { *w - (*w - m) * take / spare };
            }
        }
        widths
    };
    for w in &mut widths {
        *w = w.floor();
    }
    let used: f32 = widths.iter().sum();
    if let Some(last) = widths.last_mut() {
        *last += (available - used).max(0.0).floor();
    }
    widths
}

/// Looks like a figure ("12", "-3.5", "$4.20", "75%", "63°") or figures with a dash between
/// (a record "6-0", a score "21–17"), so it aligns to the end.
pub fn is_numeric(cell: &str) -> bool {
    let figure = |part: &str| {
        let core = part.trim().trim_start_matches(['$', '€', '£', '+', '-', '−']).trim_end_matches(['%', '°', 'F', 'C', 'k', 'K', 'M']);
        !core.is_empty() && core.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | ',')) && core.chars().any(|c| c.is_ascii_digit())
    };
    let cell = cell.trim();
    let digits = |part: &str| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit());
    figure(cell) || (cell.contains(['-', '–']) && cell.split(['-', '–']).all(digits))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(json: &str) -> Result<Table, String> {
        serde_json::from_str::<Table>(json).map_err(|e| e.to_string())
    }

    #[test]
    fn columns_fill_the_card() {
        for (needs, available) in [(vec![40.0, 100.0, 60.0], 400.0), (vec![300.0, 300.0, 50.0], 400.0), (vec![50.0], 120.0)] {
            let widths = fit_columns(&needs, &vec![MIN_COLUMN; needs.len()], &vec![Align::Start; needs.len()], available);
            let sum: f32 = widths.iter().sum();
            assert!((sum - available.floor()).abs() <= 1.0, "{widths:?} for {available}");
        }
        let widths = fit_columns(&[300.0, 300.0, 50.0], &[MIN_COLUMN; 3], &[Align::Start; 3], 400.0);
        assert_eq!(widths[2], 50.0, "the narrow column keeps its width");
        assert_eq!(widths[0], widths[1]);
    }

    #[test]
    fn spare_room_goes_to_the_text_columns() {
        assert_eq!(fit_columns(&[100.0, 40.0, 40.0], &[MIN_COLUMN; 3], &[Align::Start, Align::End, Align::End], 400.0), [320.0, 40.0, 40.0]);
        assert_eq!(fit_columns(&[40.0, 40.0], &[MIN_COLUMN; 2], &[Align::End; 2], 400.0), [200.0, 200.0]);
        // Two standings with different names: the records are as wide in both, and at the end.
        let table = |team: &str| parse(&format!(r#"{{"columns":[{{"label":"Team"}},{{"label":"Conf"}},{{"label":"Ovr"}}],"rows":[["{team}","6-0","9-0"],["Iowa","4-2","7-2"]]}}"#)).unwrap();
        let (a, b) = (table("Northwestern"), table("West Virginia Mountaineers"));
        assert_eq!(a.aligns(), [Align::Start, Align::End, Align::End]);
        assert_eq!(a.column_widths(357)[1..], b.column_widths(357)[1..]);
        assert_eq!(a.column_widths(357), b.column_widths(357));
    }

    #[test]
    fn a_squeezed_column_keeps_its_longest_word() {
        // Three long columns; the first's longest word needs 200.
        let widths = fit_columns(&[400.0, 400.0, 400.0], &[200.0, 60.0, 60.0], &[Align::Start; 3], 450.0);
        assert!(widths[0] >= 199.0, "{widths:?}");
        assert!((widths.iter().sum::<f32>() - 450.0).abs() <= 1.0, "{widths:?}");
        // Not enough room for every word: shrink to the shared cap, as before.
        let widths = fit_columns(&[400.0, 400.0], &[300.0, 300.0], &[Align::Start; 2], 400.0);
        assert_eq!(widths, [200.0, 200.0]);
    }

    #[test]
    fn two_cell_rows_without_columns_stay_key_value() {
        let t = parse(r#"{"rows":[["Sunrise","6:58"],["Sunset","5:12"]]}"#).unwrap();
        assert!(matches!(&t.layout, TableLayout::KeyValue(rows) if rows.len() == 2));
        assert!(!t.has_header());
        assert_eq!(serde_json::to_string(&t).unwrap(), r#"{"rows":[["Sunrise","6:58"],["Sunset","5:12"]]}"#);
    }

    #[test]
    fn grids_pad_rows_and_round_trip() {
        let t = parse(r#"{"columns":[{"label":"Day"},{"label":"High","align":"end"},{"label":"Low"}],"rows":[["Mon","63","46"],["Tue","65"]],"striped":true}"#).unwrap();
        let TableLayout::Grid { columns, rows } = &t.layout else { panic!() };
        assert_eq!((columns.len(), rows[1].len(), rows[1][2].text.as_str()), (3, 3, ""));
        assert!(t.has_header() && t.striped);
        assert_eq!(parse(&serde_json::to_string(&t).unwrap()).unwrap(), t);

        // Ragged rows without columns: a grid as wide as the longest row, no header.
        let t = parse(r#"{"rows":[["a","b","c"],["d"]]}"#).unwrap();
        assert!(matches!(&t.layout, TableLayout::Grid { columns, .. } if columns.len() == 3));
        assert!(!t.has_header());
        assert_eq!(parse(&serde_json::to_string(&t).unwrap()).unwrap(), t);
    }

    #[test]
    fn cells_take_numbers_and_colours() {
        let t = parse(r#"{"columns":[{"label":"Stock"},{"label":"Change"}],"rows":[["ACME",{"text":"-1.2%","color":"danger"}],["INIT",{"text":2.5,"color":"good"}],["ZED",7]]}"#).unwrap();
        assert_eq!(t.grid().1, [["ACME", "-1.2%"], ["INIT", "2.5"], ["ZED", "7"]]);
        let colors = t.cell_colors();
        assert!(colors[0][0].is_none() && colors[0][1].is_some() && colors[1][1].is_some() && colors[2][1].is_none());
        assert_eq!(t.colors().len(), 2);
        // Plain cells stay plain strings on the way out.
        let out = serde_json::to_string(&t).unwrap();
        assert!(out.contains(r#"["ACME",{"text":"-1.2%","color":"danger"}]"#) && out.contains(r#"["ZED","7"]"#), "{out}");
        assert_eq!(parse(&out).unwrap(), t);
        assert!(parse(r#"{"rows":[[{"text":"a","colour":"good"}]]}"#).is_err());
    }

    #[test]
    fn limits_are_checked() {
        assert!(parse(r#"{"rows":[]}"#).unwrap_err().contains("1–12 rows"));
        assert!(parse(r#"{"columns":[{"label":"A"}],"rows":[["a","b"]]}"#).unwrap_err().contains("rows[0]: 1–1 cells"));
        assert!(parse(r#"{"rows":[["1","2","3","4","5","6"]]}"#).unwrap_err().contains("rows[0]"));
        assert!(parse(r#"{"columns":[],"rows":[["a"]]}"#).unwrap_err().contains("1–5 columns"));
    }

    #[test]
    fn spots_figures() {
        for yes in ["12", "-3.5", "$4.20", "75%", "63°", "1,200", "−4", "6-0", "21–17", "10-2-1"] {
            assert!(is_numeric(yes), "{yes}");
        }
        for no in ["Mon", "", "n/a", "6:58", "%", "-", "3-", "A-1"] {
            assert!(!is_numeric(no), "{no}");
        }
    }
}
