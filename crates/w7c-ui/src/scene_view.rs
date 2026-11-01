//! Turns a validated [`Scene`] into the canvas's Slint models.

use std::rc::Rc;

use slint::{Color as SlintColor, ModelRc, SharedString, VecModel};
use voice_core::display_text::sanitize;
use voice_core::scene::{
    Align, Chart, Color, EventState, IconName, ListItem, Resolved, Scene, Table, TableLayout, TextSize, Tone, Trend, Widget,
    content_width, is_numeric, small_text_width,
};

use crate::chart::{self, Palette};
use crate::{
    CardData, ChartData, ChipData, ChipRowData, ColumnData, EventData, ItemData, LegendData, RowData, TableData, TableRowData,
    TickData, TileData, ValueLabelData, WidgetData, WidgetKind, XLabelData,
};

/// A widget on screen: its card's model (the widget is at `widget` in it, for in-place updates)
/// and its place in the scene.
pub struct Shown {
    pub model: Rc<VecModel<WidgetData>>,
    pub card: usize,
    pub widget: usize,
}

/// How colours are drawn: whether custom colours are allowed, and the theme's colours for
/// what is drawn into images.
#[derive(Clone, Copy, Debug, Default)]
pub struct Style {
    pub custom_colors: bool,
    pub palette: Palette,
}

impl Style {
    /// `(tone, custom)` as `Tones.pick` takes them.
    fn tone(&self, color: Option<Color>) -> (i32, SlintColor) {
        match color.map(|c| c.resolve(self.custom_colors)) {
            None => (-2, SlintColor::default()),
            Some(Resolved::Tone(tone)) => (Tone::ALL.iter().position(|&t| t == tone).unwrap_or(0) as i32, SlintColor::default()),
            Some(Resolved::Rgb([r, g, b])) => (-1, SlintColor::from_rgb_u8(r, g, b)),
        }
    }

    /// The RGB to draw `color` with in an image (`fallback` when unset).
    fn rgb(&self, color: Option<Color>, fallback: Tone) -> [u8; 3] {
        self.palette.rgb(color.map_or(Resolved::Tone(fallback), |c| c.resolve(self.custom_colors)))
    }
}

fn text(s: &str) -> SharedString {
    sanitize(s, false).as_ref().into()
}

fn opt(s: &Option<String>) -> SharedString {
    s.as_deref().map(text).unwrap_or_default()
}

fn align(a: Align) -> i32 {
    match a {
        Align::Start => 0,
        Align::Center => 1,
        Align::End => 2,
    }
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

/// Builds the rows for `scene`. `now_s` is the canvas clock (for countdown deadlines); every
/// widget is appended to `shown` in scene order, so its position is its callback index.
pub fn rows(scene: &Scene, now_s: i32, shown: &mut Vec<Shown>, style: &Style) -> ModelRc<RowData> {
    shown.clear();
    let rows: Vec<RowData> = scene
        .rows()
        .into_iter()
        .map(|placements| {
            let cards: Vec<CardData> = placements
                .into_iter()
                .map(|placement| {
                    let card = &scene.cards()[placement.card];
                    let model = Rc::new(VecModel::default());
                    for (w, widget) in card.widgets.iter().enumerate() {
                        let mut data = widget_data(widget, now_s, placement.span, style);
                        data.index = shown.len() as i32;
                        model.push(data);
                        shown.push(Shown { model: model.clone(), card: placement.card, widget: w });
                    }
                    CardData {
                        title: opt(&card.title),
                        title_align: align(card.title_align),
                        span: i32::from(placement.span),
                        fill: card.widgets.iter().any(|w| matches!(w, Widget::Clock { .. })),
                        widgets: ModelRc::from(model),
                    }
                })
                .collect();
            RowData { cards: model(cards) }
        })
        .collect();
    model(rows)
}

/// Pre-rendered font sizes for figures (`build.rs`), largest first.
const FIGURE_SIZES: [f32; 4] = [32.0, 24.0, 18.0, 14.0];

/// The largest figure size at which `text` fits `width` (Noto Sans: ~0.55 em a character).
fn figure_size(text: &str, width: f32) -> f32 {
    let chars = text.chars().count() as f32;
    FIGURE_SIZES.into_iter().find(|size| size * 0.55 * chars <= width).unwrap_or(14.0)
}

fn widget_data(widget: &Widget, now_s: i32, span: u8, style: &Style) -> WidgetData {
    let width = content_width(span);
    let mut d = WidgetData { wide: span >= 2, tone: -2, ..WidgetData::default() };
    match widget {
        Widget::Clock { date, .. } => {
            d.kind = WidgetKind::Clock;
            d.date = *date;
        }
        Widget::Text { text: body, size, align: a, color, .. } => {
            d.kind = WidgetKind::Text;
            d.text = sanitize(body, true).as_ref().into();
            d.size = match size {
                TextSize::Small => 0,
                TextSize::Body => 1,
                TextSize::Large => 2,
                TextSize::Huge => 3,
            };
            d.align = align(*a);
            (d.tone, d.custom) = style.tone(*color);
        }
        Widget::Stat { label, value, unit, trend, align: a, color, points, .. } => {
            d.kind = WidgetKind::Stat;
            d.text = text(label);
            d.value_text = text(value);
            d.unit = opt(unit);
            d.trend = match trend {
                None => 0,
                Some(Trend::Up) => 1,
                Some(Trend::Down) => 2,
                Some(Trend::Flat) => 3,
            };
            d.align = align(*a);
            (d.tone, d.custom) = style.tone(*color);
            if let Some(points) = points {
                d.spark = chart::sparkline(points, width, 28, style.rgb(*color, Tone::Accent));
                d.has_spark = true;
            }
        }
        Widget::List { items: list, checkable, .. } => {
            d.kind = WidgetKind::List;
            d.checkable = *checkable;
            d.items = model(
                list.iter()
                    .map(|item: &ListItem| ItemData {
                        text: text(item.text()),
                        detail: item.detail().map(text).unwrap_or_default(),
                        checked: item.checked(),
                    })
                    .collect(),
            );
        }
        Widget::Table(table) => {
            d.kind = WidgetKind::Table;
            d.table = table_data(table, width);
        }
        Widget::Progress { label, value, max, color, .. } => {
            d.kind = WidgetKind::Progress;
            d.text = opt(label);
            d.value = value / max;
            (d.tone, d.custom) = style.tone(*color);
        }
        Widget::Chart(c) => {
            d.kind = WidgetKind::Chart;
            d.text = opt(&c.label);
            (d.chart, d.image) = chart_data(c, width, style);
        }
        Widget::Countdown { label, seconds, .. } => {
            d.kind = WidgetKind::Countdown;
            d.text = opt(label);
            let seconds = i32::try_from(*seconds).unwrap_or(i32::MAX);
            d.end_s = now_s.saturating_add(seconds);
            d.total_s = seconds;
        }
        Widget::Icon { name, label, align: a, color, .. } => {
            d.kind = WidgetKind::Icon;
            d.icon = icon_index(*name);
            d.text = opt(label);
            d.align = align(*a);
            (d.tone, d.custom) = style.tone(*color);
        }
        Widget::Qr { payload, label, .. } => {
            d.kind = WidgetKind::Qr;
            d.image = crate::qr::image(payload, 160);
            d.text = opt(label);
        }
        Widget::Button { label, .. } => {
            d.kind = WidgetKind::Button;
            d.text = text(label);
        }
        Widget::Toggle { label, on, .. } => {
            d.kind = WidgetKind::Toggle;
            d.text = text(label);
            d.on = *on;
        }
        Widget::Slider { label, value, min, max, .. } => {
            d.kind = WidgetKind::Slider;
            d.text = text(label);
            d.value = *value;
            d.minimum = *min;
            d.maximum = *max;
        }
        Widget::Tiles { tiles, .. } => {
            d.kind = WidgetKind::Tiles;
            let gaps = TILE_GAP * (tiles.len() as f32 - 1.0);
            let tile_width = ((width as f32 - gaps) / tiles.len() as f32).floor();
            d.part_width = tile_width;
            let widest = tiles.iter().filter_map(|t| t.value.as_deref()).max_by_key(|v| v.chars().count()).unwrap_or("");
            d.part_size = figure_size(widest, tile_width - 4.0);
            d.tiles = model(
                tiles
                    .iter()
                    .map(|t| {
                        let (tone, custom) = style.tone(t.color);
                        TileData {
                            label: text(&t.label),
                            icon: t.icon.map_or(-1, icon_index),
                            value: opt(&t.value),
                            detail: opt(&t.detail),
                            tone,
                            custom,
                        }
                    })
                    .collect(),
            );
        }
        Widget::Agenda { events, .. } => {
            d.kind = WidgetKind::Agenda;
            let widest = events.iter().flat_map(|e| [Some(&e.time), e.end.as_ref()]).flatten().map(|t| small_text_width(t)).fold(0.0, f32::max);
            d.part_width = (widest + 4.0).clamp(44.0, width as f32 / 3.0).ceil();
            d.events = model(
                events
                    .iter()
                    .map(|e| {
                        let (tone, custom) = style.tone(e.color);
                        EventData {
                            time: text(&e.time),
                            end: opt(&e.end),
                            title: text(&e.title),
                            detail: opt(&e.detail),
                            state: match e.state {
                                None => 0,
                                Some(EventState::Past) => 1,
                                Some(EventState::Now) => 2,
                                Some(EventState::Next) => 3,
                            },
                            tone,
                            custom,
                        }
                    })
                    .collect(),
            );
        }
        Widget::Gauge { label, value, min, max, unit, color, .. } => {
            d.kind = WidgetKind::Gauge;
            d.text = opt(label);
            d.unit = opt(unit);
            let size: u32 = if span >= 2 { 150 } else { 120 };
            d.part_width = size as f32;
            d.value_text = voice_core::scene::number_text(*value, usize::from(value.fract() != 0.0), "").into();
            d.part_size = figure_size(&d.value_text, size as f32 - 2.0 * 22.0).min(32.0);
            let fraction = (value - min) / (max - min);
            d.image = chart::gauge(fraction, size, style.rgb(*color, Tone::Accent), style.palette.track);
        }
        Widget::Chips { chips, .. } => {
            d.kind = WidgetKind::Chips;
            let mut rows: Vec<Vec<ChipData>> = vec![Vec::new()];
            let mut used = 0.0;
            for chip in chips {
                let chip_width = small_text_width(&chip.text) + CHIP_PADDING;
                if used > 0.0 && used + CHIP_GAP + chip_width > width as f32 {
                    rows.push(Vec::new());
                    used = 0.0;
                }
                used += if used > 0.0 { CHIP_GAP } else { 0.0 } + chip_width;
                let (tone, custom) = style.tone(chip.color);
                rows.last_mut().expect("a row").push(ChipData { text: text(&chip.text), tone, custom });
            }
            d.chip_rows = model(rows.into_iter().map(|chips| ChipRowData { chips: model(chips) }).collect());
        }
        Widget::Divider { label, .. } => {
            d.kind = WidgetKind::Divider;
            d.text = opt(label);
        }
    }
    d
}

/// Between tiles (`canvas.slint`).
const TILE_GAP: f32 = 8.0;
/// A chip's horizontal padding, and the gap between chips (`canvas.slint`).
const CHIP_PADDING: f32 = 24.0;
const CHIP_GAP: f32 = 6.0;
/// A table row's padding each side, and the gap between its cells (`canvas.slint`).
const TABLE_PADDING: f32 = 6.0;
const TABLE_GAP: f32 = 10.0;
/// No column gets narrower than this.
const MIN_COLUMN: f32 = 36.0;

fn icon_index(name: IconName) -> i32 {
    IconName::ALL.iter().position(|&n| n == name).unwrap_or(0) as i32
}

/// The plot image and the text around it.
fn chart_data(c: &Chart, width: u32, style: &Style) -> (ChartData, slint::Image) {
    let geometry = c.geometry(width);
    let colors: Vec<[u8; 3]> = c
        .series
        .iter()
        .enumerate()
        .map(|(i, s)| style.palette.series(i, s.color.map(|c| c.resolve(style.custom_colors))))
        .collect();
    let image = chart::plot(c, &geometry, &colors, &style.palette);
    let legend = if c.series.iter().any(|s| s.name.is_some()) {
        c.series
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let [r, g, b] = colors[i];
                LegendData { text: opt(&s.name), tone: -1, custom: SlintColor::from_rgb_u8(r, g, b) }
            })
            .collect()
    } else {
        Vec::new()
    };
    let data = ChartData {
        height: geometry.height as f32,
        axis_width: geometry.axis_width as f32,
        ticks: model(geometry.ticks.iter().map(|(y, t)| TickData { y: *y, text: t.as_str().into() }).collect()),
        labels: model(geometry.labels.iter().map(|(x, w, t)| XLabelData { x: *x, width: *w, text: text(t) }).collect()),
        values: model(geometry.values.iter().map(|(x, y, t)| ValueLabelData { x: *x, y: *y, text: t.as_str().into() }).collect()),
        legend: model(legend),
    };
    (data, image)
}

/// Column widths that fill the card, each column as wide as its longest cell needs (shrunk
/// evenly when they don't all fit), and the alignment of each.
fn table_data(table: &Table, width: u32) -> TableData {
    let (columns, rows, key_value): (Vec<(String, Option<Align>)>, Vec<Vec<String>>, bool) = match &table.layout {
        TableLayout::KeyValue(rows) => (
            vec![(String::new(), Some(Align::Start)), (String::new(), Some(Align::End))],
            rows.iter().map(|r| r.to_vec()).collect(),
            true,
        ),
        TableLayout::Grid { columns, rows } => (columns.iter().map(|c| (c.label.clone(), c.align)).collect(), rows.clone(), false),
    };
    let n = columns.len();
    let available = (width as f32 - 2.0 * TABLE_PADDING - TABLE_GAP * (n as f32 - 1.0)).max(n as f32 * MIN_COLUMN);
    let needs: Vec<f32> = (0..n)
        .map(|c| {
            let longest = rows.iter().map(|r| r[c].chars().count()).chain([columns[c].0.chars().count()]).max().unwrap_or(0);
            (longest as f32 * 18.0 * 0.55).max(MIN_COLUMN)
        })
        .collect();
    let widths = fit_columns(&needs, available);
    let aligns: Vec<Align> = (0..n)
        .map(|c| {
            columns[c].1.unwrap_or_else(|| {
                let figures = rows.iter().filter(|r| is_numeric(&r[c])).count();
                if figures * 2 > rows.len() { Align::End } else { Align::Start }
            })
        })
        .collect();
    TableData {
        columns: model(
            (0..n)
                .map(|c| ColumnData { width: widths[c], align: align(aligns[c]), label: text(&columns[c].0) })
                .collect(),
        ),
        rows: model(
            rows.iter()
                .map(|r| TableRowData { cells: model(r.iter().map(|cell| text(cell)).collect()) })
                .collect(),
        ),
        header: table.has_header(),
        striped: table.striped,
        key_value,
    }
}

/// Widths for columns needing `needs` that fill `available` exactly: extra space is shared in
/// proportion to need; a shortfall comes out of the widest columns first.
fn fit_columns(needs: &[f32], available: f32) -> Vec<f32> {
    let total: f32 = needs.iter().sum();
    let mut widths: Vec<f32> = if total <= available {
        needs.iter().map(|n| n + (available - total) * n / total).collect()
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
        needs.iter().map(|n| n.min(cap)).collect()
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

#[cfg(test)]
mod tests {
    use slint::Model;

    use super::*;

    #[test]
    fn content_width_matches_the_grid() {
        assert_eq!(content_width(1), 153);
        assert_eq!(content_width(4), 744);
    }

    #[test]
    fn columns_fill_the_card() {
        for (needs, available) in [(vec![40.0, 100.0, 60.0], 400.0), (vec![300.0, 300.0, 50.0], 400.0), (vec![50.0], 120.0)] {
            let widths = fit_columns(&needs, available);
            let sum: f32 = widths.iter().sum();
            assert!((sum - available.floor()).abs() <= 1.0, "{widths:?} for {available}");
        }
        let widths = fit_columns(&[300.0, 300.0, 50.0], 400.0);
        assert_eq!(widths[2], 50.0, "the narrow column keeps its width");
        assert_eq!(widths[0], widths[1]);
    }

    #[test]
    fn figures_shrink_to_fit() {
        assert_eq!(figure_size("63°", 100.0), 32.0);
        assert_eq!(figure_size("1,234,567", 80.0), 14.0);
    }

    #[test]
    fn chips_wrap_and_tables_align_figures() {
        let scene = Scene::parse(
            r#"{"cards":[{"span":1,"widgets":[
                {"type":"chips","chips":["groceries","pharmacy","hardware","post office"]},
                {"type":"table","columns":[{"label":"Day"},{"label":"High"}],"rows":[["Mon","63°"],["Tue","65°"]]}]},
                {"span":3,"widgets":[{"type":"text","text":"x"}]}]}"#,
        )
        .unwrap();
        let mut shown = Vec::new();
        let rows = rows(&scene, 0, &mut shown, &Style::default());
        let _ = rows;
        let chips = shown[0].model.row_data(0).unwrap();
        assert!(chips.chip_rows.row_count() > 1, "four chips don't fit one 153 px row");
        let table = shown[1].model.row_data(1).unwrap().table;
        assert_eq!(table.columns.row_data(1).unwrap().align, 2, "figures align to the end");
        assert!(table.header);
    }
}
