//! Turns a validated [`Scene`] into the canvas's Slint models.

use std::rc::Rc;

use slint::{Color as SlintColor, Model, ModelRc, SharedString, VecModel};
use voice_core::display_text::sanitize;
use voice_core::scene::layout::{self, WidgetBox};
use voice_core::scene::{
    Align, Chart, Color, EventState, IconName, ListItem, Resolved, Scene, Table, TableLayout, TextSize, Tone, Trend, Widget,
    content_width, is_numeric, small_text_width,
};

use crate::chart::{self, Palette};
use crate::{
    ButtonData, CardData, CellData, ChartData, ChipData, ChipRowData, ColumnData, EventData, ItemData, LegendData, LegendRowData, TableData, TableRowData,
    TickData, TileData, ValueLabelData, WidgetData, WidgetKind, XLabelData,
};

/// A widget on screen: its card's model (the widget is at `widget` in it, for in-place updates)
/// and its place in the scene.
pub struct Shown {
    pub model: Rc<VecModel<WidgetData>>,
    pub card: usize,
    pub widget: usize,
    /// A chart's content width and plot height, for drawing its plot ([`plot_charts`]).
    pub plot: Option<(u32, u32)>,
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

/// Builds the cards for `scene`, at their slots on the grid, and the grid's height. `now_s` is
/// the canvas clock (for countdown deadlines); every widget is appended to `shown` in scene
/// order, so its position is its callback index. Charts come without their plots, which
/// [`plot_charts`] draws once these cards are on screen (and the previous scene's plots freed).
pub fn cards(scene: &Scene, now_s: i32, shown: &mut Vec<Shown>, style: &Style) -> (ModelRc<CardData>, f32) {
    shown.clear();
    let layout = scene.layout();
    let cards: Vec<CardData> = layout
        .cards
        .iter()
        .map(|placed| {
            let card = &scene.cards()[placed.card];
            let model = Rc::new(VecModel::default());
            for (w, (widget, size)) in card.widgets.iter().zip(&placed.widgets).enumerate() {
                let mut data = widget_data(widget, now_s, placed.span, size, style);
                data.index = shown.len() as i32;
                model.push(data);
                let plot = match widget {
                    Widget::Chart(c) => Some((content_width(placed.span), size.plot.unwrap_or_else(|| c.height.pixels()))),
                    _ => None,
                };
                shown.push(Shown { model: model.clone(), card: placed.card, widget: w, plot });
            }
            let rect = placed.rect();
            CardData {
                title: opt(&card.title),
                title_align: align(card.title_align),
                x: rect.x as f32,
                y: rect.y as f32,
                width: rect.width as f32,
                height: rect.height as f32,
                pad_y: placed.pad_y() as f32,
                widgets: ModelRc::from(model),
            }
        })
        .collect();
    (model(cards), layout.height() as f32)
}

/// One widget's data as a card `span` columns wide shows it (for layout tests).
#[doc(hidden)]
pub fn probe_data(widget: &Widget, span: u8) -> WidgetData {
    let plot = match widget {
        Widget::Chart(c) => Some(c.height.pixels()),
        _ => None,
    };
    widget_data(widget, 0, span, &WidgetBox { height: 0, plot }, &Style::default())
}

use layout::figure_size;

fn widget_data(widget: &Widget, now_s: i32, span: u8, size: &WidgetBox, style: &Style) -> WidgetData {
    let width = content_width(span);
    let mut d = WidgetData { height: size.height as f32, tone: -2, ..WidgetData::default() };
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
                d.spark = chart::sparkline(points, width, 28, style.rgb(*color, Tone::Accent), style.palette.surface);
                d.has_spark = true;
            }
        }
        Widget::List { items: list, checkable, action, .. } => {
            d.kind = WidgetKind::List;
            d.checkable = *checkable;
            d.tappable = action.is_some();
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
            d.table = table_data(table, width, style);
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
            d.chart = chart_data(c, width, size.plot.unwrap_or_else(|| c.height.pixels()), style);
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
        Widget::Button { label, color, .. } => {
            d.kind = WidgetKind::Button;
            d.text = text(label);
            (d.tone, d.custom) = style.tone(*color);
        }
        Widget::Buttons { buttons, .. } => {
            d.kind = WidgetKind::Buttons;
            d.buttons = model(
                buttons
                    .iter()
                    .map(|b| {
                        let (tone, custom) = style.tone(b.color);
                        ButtonData { text: text(&b.label), tone, custom }
                    })
                    .collect(),
            );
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
        Widget::Stepper { label, value, min, max, step, unit, .. } => {
            d.kind = WidgetKind::Stepper;
            d.text = text(label);
            d.value = *value;
            d.minimum = *min;
            d.maximum = *max;
            d.step = *step;
            d.unit = opt(unit);
        }
        Widget::Tiles { tiles, action, .. } => {
            d.kind = WidgetKind::Tiles;
            d.tappable = action.is_some();
            let tile_width = layout::tile_width(tiles.len(), width);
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
            let size = layout::gauge_size(span);
            d.part_width = size as f32;
            d.value_text = voice_core::scene::number_text(*value, usize::from(value.fract() != 0.0), "").into();
            d.part_size = figure_size(&d.value_text, size as f32 - 2.0 * 22.0).min(32.0);
            let fraction = (value - min) / (max - min);
            d.image = chart::gauge(fraction, size, style.rgb(*color, Tone::Accent), style.palette.track, style.palette.surface);
        }
        Widget::Chips { chips, .. } => {
            d.kind = WidgetKind::Chips;
            let rows = layout::chip_rows(chips, width);
            d.chip_rows = model(
                rows.into_iter()
                    .map(|row| {
                        let row = row
                            .into_iter()
                            .map(|i| {
                                let (tone, custom) = style.tone(chips[i].color);
                                ChipData { text: text(&chips[i].text), tone, custom }
                            })
                            .collect();
                        ChipRowData { chips: model(row) }
                    })
                    .collect(),
            );
        }
        Widget::Divider { label, .. } => {
            d.kind = WidgetKind::Divider;
            d.text = opt(label);
        }
    }
    d
}


fn icon_index(name: IconName) -> i32 {
    IconName::ALL.iter().position(|&n| n == name).unwrap_or(0) as i32
}

/// Each series' colour.
fn series_colors(c: &Chart, style: &Style) -> Vec<[u8; 3]> {
    c.series.iter().enumerate().map(|(i, s)| style.palette.series(i, s.color.map(|c| c.resolve(style.custom_colors)))).collect()
}

/// Draws the plots of the charts in `shown` (from [`cards`] for `scene`) that aren't drawn yet.
/// A plot is an image of up to half a megabyte, so it's drawn after the cards are on screen: by
/// then the plots of the scene they replaced are freed. One there isn't the memory for says so
/// instead, and is tried again by the next call. Whether every plot is drawn.
pub fn plot_charts(scene: &Scene, shown: &[Shown], style: &Style) -> bool {
    let mut all = true;
    for s in shown {
        let (Some((width, plot)), Some(Widget::Chart(c))) = (s.plot, scene.cards().get(s.card).and_then(|card| card.widgets.get(s.widget)))
        else {
            continue;
        };
        let Some(mut data) = s.model.row_data(s.widget) else { continue };
        if data.chart.strips.row_count() > 0 {
            continue;
        }
        let geometry = c.geometry_sized(width, plot);
        match chart::plot(c, &geometry, &series_colors(c, style), &style.palette) {
            Some(strips) => {
                data.chart.strips = model(strips);
                data.chart.note = Default::default();
            }
            None if data.chart.note.is_empty() => {
                log::warn!("not enough memory for a {} x {} chart; trying again each second", geometry.plot_width, geometry.height);
                data.chart.note = "Not enough memory to draw this chart".into();
            }
            None => {
                all = false;
                continue;
            }
        }
        all &= data.chart.note.is_empty();
        s.model.set_row_data(s.widget, data);
    }
    all
}

/// When a countdown on the canvas ends. Kept across redraws (a live card refreshing, the theme
/// changing), so a countdown runs from when its scene arrived, not from the latest redraw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CountdownEnd {
    label: Option<String>,
    seconds: u32,
    end_s: i32,
}

/// Ends remembered at most (the oldest are forgotten, and such a countdown starts again).
const MAX_COUNTDOWN_ENDS: usize = 32;

fn countdowns(scene: &Scene) -> impl Iterator<Item = (&Option<String>, u32)> {
    scene.cards().iter().flat_map(|c| &c.widgets).filter_map(|w| match w {
        Widget::Countdown { label, seconds, .. } => Some((label, *seconds)),
        _ => None,
    })
}

/// A scene arrived: its countdowns start now, whatever ran before under the same label.
pub fn restart_countdowns(arrived: &Scene, ends: &mut Vec<CountdownEnd>) {
    ends.retain(|e| !countdowns(arrived).any(|(label, seconds)| *label == e.label && seconds == e.seconds));
}

/// Gives the countdowns in `shown` (just built by [`cards`] to end `seconds` from `now_s`) the
/// ends they already had, and remembers the new ones'.
pub fn anchor_countdowns(scene: &Scene, shown: &[Shown], now_s: i32, ends: &mut Vec<CountdownEnd>) {
    for s in shown {
        let Some(Widget::Countdown { label, seconds, .. }) = scene.cards().get(s.card).and_then(|c| c.widgets.get(s.widget)) else {
            continue;
        };
        match ends.iter().find(|e| e.label == *label && e.seconds == *seconds) {
            Some(known) => {
                if let Some(mut data) = s.model.row_data(s.widget) {
                    data.end_s = known.end_s;
                    s.model.set_row_data(s.widget, data);
                }
            }
            None => {
                let seconds_i = i32::try_from(*seconds).unwrap_or(i32::MAX);
                ends.push(CountdownEnd { label: label.clone(), seconds: *seconds, end_s: now_s.saturating_add(seconds_i) });
            }
        }
    }
    if ends.len() > MAX_COUNTDOWN_ENDS {
        ends.drain(..ends.len() - MAX_COUNTDOWN_ENDS);
    }
}

/// Frees the plots of the charts in `shown` (half a megabyte each, at most) while they can't be
/// seen: [`plot_charts`] draws them again. Whether there were any.
pub fn drop_plots(shown: &[Shown]) -> bool {
    let mut dropped = false;
    for s in shown.iter().filter(|s| s.plot.is_some()) {
        if let Some(mut data) = s.model.row_data(s.widget)
            && data.chart.strips.row_count() > 0
        {
            data.chart.strips = model(Vec::new());
            s.model.set_row_data(s.widget, data);
            dropped = true;
        }
    }
    dropped
}

/// The text around the plot; the plot itself is drawn by [`plot_charts`].
fn chart_data(c: &Chart, width: u32, plot: u32, style: &Style) -> ChartData {
    let geometry = c.geometry_sized(width, plot);
    let colors = series_colors(c, style);
    let legend = layout::legend_rows(c, width)
        .into_iter()
        .map(|row| {
            let entries = row
                .into_iter()
                .map(|i| {
                    let [r, g, b] = colors[i];
                    LegendData { text: opt(&c.series[i].name), tone: -1, custom: SlintColor::from_rgb_u8(r, g, b) }
                })
                .collect();
            LegendRowData { entries: model(entries) }
        })
        .collect();
    let data = ChartData {
        height: geometry.height as f32,
        axis_width: geometry.axis_width as f32,
        ticks: model(geometry.ticks.iter().map(|(y, t)| TickData { y: *y, text: t.as_str().into() }).collect()),
        labels: model(geometry.labels.iter().map(|(x, w, t)| XLabelData { x: *x, width: *w, text: text(t) }).collect()),
        values: model(geometry.values.iter().map(|(x, y, t)| ValueLabelData { x: *x, y: *y, text: t.as_str().into() }).collect()),
        legend: model(legend),
        strips: model(Vec::new()),
        strip_height: chart::plot_rows(geometry.plot_width) as f32,
        note: Default::default(),
    };
    data
}

/// The table's columns (widths from [`Table::column_widths`]) and the alignment of each.
fn table_data(table: &Table, width: u32, style: &Style) -> TableData {
    let (columns, rows) = table.grid();
    let colors = table.cell_colors();
    let widths = table.column_widths(width);
    let (header_height, row_heights) = layout::table_heights(table, width);
    let aligns: Vec<Align> = columns
        .iter()
        .enumerate()
        .map(|(c, (_, align))| {
            align.unwrap_or_else(|| {
                let figures = rows.iter().filter(|r| is_numeric(r[c])).count();
                if figures * 2 > rows.len() { Align::End } else { Align::Start }
            })
        })
        .collect();
    TableData {
        columns: model(
            columns
                .iter()
                .enumerate()
                .map(|(c, (label, _))| ColumnData { width: widths[c], align: align(aligns[c]), label: text(label) })
                .collect(),
        ),
        rows: model(
            rows.iter()
                .zip(&colors)
                .zip(row_heights)
                .map(|((r, colors), height)| {
                    let cells = r.iter().zip(colors).map(|(cell, color)| {
                        let (tone, custom) = style.tone(*color);
                        CellData { text: text(cell), tone, custom }
                    });
                    TableRowData { cells: model(cells.collect()), height: height as f32 }
                })
                .collect(),
        ),
        header_height: header_height as f32,
        header: table.has_header(),
        striped: table.striped,
        key_value: matches!(table.layout, TableLayout::KeyValue(_)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_width_matches_the_grid() {
        assert_eq!(content_width(1), 153);
        assert_eq!(content_width(4), 744);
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
        let (cards, height) = cards(&scene, 0, &mut shown, &Style::default());
        // Two cards side by side on the first screen, at their slots.
        let second = cards.row_data(1).unwrap();
        assert_eq!((second.x, second.y, second.width), (12.0 + 197.0, 12.0, 185.0 * 3.0 + 24.0));
        assert_eq!(height, 384.0, "one screen");
        let table_height = shown[1].model.row_data(1).unwrap().height;
        assert_eq!(table_height, 23.0 + 2.0 * 36.0, "the table is drawn at its laid-out height");
        let chips = shown[0].model.row_data(0).unwrap();
        assert!(chips.chip_rows.row_count() > 1, "four chips don't fit one 153 px row");
        let table = shown[1].model.row_data(1).unwrap().table;
        assert_eq!(table.columns.row_data(1).unwrap().align, 2, "figures align to the end");
        assert!(table.header);
    }

    #[test]
    fn a_countdown_keeps_its_end_across_redraws() {
        let scene = Scene::parse(r#"{"cards":[{"widgets":[{"type":"countdown","label":"Tea","seconds":300}]}]}"#).unwrap();
        let end_shown = |now_s: i32, ends: &mut Vec<CountdownEnd>| {
            let mut shown = Vec::new();
            cards(&scene, now_s, &mut shown, &Style::default());
            anchor_countdowns(&scene, &shown, now_s, ends);
            shown[0].model.row_data(0).unwrap().end_s
        };
        let mut ends = Vec::new();
        assert_eq!(end_shown(100, &mut ends), 400);
        assert_eq!(end_shown(160, &mut ends), 400, "redrawn a minute later: the same end");
        // The scene is sent again: the countdown starts again.
        restart_countdowns(&scene, &mut ends);
        assert_eq!(end_shown(160, &mut ends), 460);
    }
}
