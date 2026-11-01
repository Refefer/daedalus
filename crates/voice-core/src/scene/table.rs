//! Tables: key/value pairs (two cells a row, no columns given) or a grid of up to
//! [`MAX_COLUMNS`] columns, optionally with a header and per-column alignment.

use serde::{Deserialize, Serialize};

use super::style::Align;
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TableLayout {
    /// Rows of `[key, value]`: keys dim on the left, values on the right.
    KeyValue(Vec<[String; 2]>),
    /// Every row has exactly `columns.len()` cells (short rows are padded with blanks).
    Grid { columns: Vec<Column>, rows: Vec<Vec<String>> },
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
    rows: Vec<Vec<String>>,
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
                raw.rows.into_iter().map(|r| <[String; 2]>::try_from(r).expect("two cells")).collect(),
            ),
            columns => {
                let columns = columns.unwrap_or_else(|| vec![Column::default(); widest]);
                let rows = raw
                    .rows
                    .into_iter()
                    .map(|mut r| {
                        r.resize(columns.len(), String::new());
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

impl Table {
    /// The grid has a header row (some column has a label).
    pub fn has_header(&self) -> bool {
        matches!(&self.layout, TableLayout::Grid { columns, .. } if columns.iter().any(|c| !c.label.is_empty()))
    }

    pub(super) fn text_len(&self) -> usize {
        match &self.layout {
            TableLayout::KeyValue(rows) => rows.iter().map(|[k, v]| k.len() + v.len()).sum(),
            TableLayout::Grid { columns, rows } => {
                columns.iter().map(|c| c.label.len()).sum::<usize>() + rows.iter().flatten().map(String::len).sum::<usize>()
            }
        }
    }
}

/// Looks like a figure ("12", "-3.5", "$4.20", "75%", "63°"), so it aligns to the end.
pub fn is_numeric(cell: &str) -> bool {
    let core = cell.trim().trim_start_matches(['$', '€', '£', '+', '-', '−']).trim_end_matches(['%', '°', 'F', 'C', 'k', 'K', 'M']);
    !core.is_empty() && core.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | ',')) && core.chars().any(|c| c.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(json: &str) -> Result<Table, String> {
        serde_json::from_str::<Table>(json).map_err(|e| e.to_string())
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
        assert_eq!((columns.len(), rows[1].len(), rows[1][2].as_str()), (3, 3, ""));
        assert!(t.has_header() && t.striped);
        assert_eq!(parse(&serde_json::to_string(&t).unwrap()).unwrap(), t);

        // Ragged rows without columns: a grid as wide as the longest row, no header.
        let t = parse(r#"{"rows":[["a","b","c"],["d"]]}"#).unwrap();
        assert!(matches!(&t.layout, TableLayout::Grid { columns, .. } if columns.len() == 3));
        assert!(!t.has_header());
        assert_eq!(parse(&serde_json::to_string(&t).unwrap()).unwrap(), t);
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
        for yes in ["12", "-3.5", "$4.20", "75%", "63°", "1,200", "−4"] {
            assert!(is_numeric(yes), "{yes}");
        }
        for no in ["Mon", "", "n/a", "6:58", "%"] {
            assert!(!is_numeric(no), "{no}");
        }
    }
}
