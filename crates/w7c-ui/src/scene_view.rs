//! Turns a validated [`Scene`] into the canvas's Slint models.

use std::rc::Rc;

use slint::{ModelRc, SharedString, VecModel};
use voice_core::display_text::sanitize;
use voice_core::scene::{ChartStyle, IconName, ListItem, Scene, TextSize, Trend, Widget};

use crate::{CardData, ItemData, RowData, WidgetData, WidgetKind};

/// A widget on screen: its card's model (the widget is at `widget` in it, for in-place updates)
/// and its place in the scene.
pub struct Shown {
    pub model: Rc<VecModel<WidgetData>>,
    pub card: usize,
    pub widget: usize,
}

fn text(s: &str) -> SharedString {
    sanitize(s, false).as_ref().into()
}

fn opt(s: &Option<String>) -> SharedString {
    s.as_deref().map(text).unwrap_or_default()
}

/// Builds the rows for `scene`. `now_s` is the canvas clock (for countdown deadlines); every
/// widget is appended to `shown` in scene order, so its position is its callback index.
pub fn rows(scene: &Scene, now_s: i32, shown: &mut Vec<Shown>) -> ModelRc<RowData> {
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
                        let mut data = widget_data(widget, now_s, placement.span);
                        data.index = shown.len() as i32;
                        model.push(data);
                        shown.push(Shown { model: model.clone(), card: placement.card, widget: w });
                    }
                    CardData {
                        title: opt(&card.title),
                        span: i32::from(placement.span),
                        fill: card.widgets.iter().any(|w| matches!(w, Widget::Clock { .. })),
                        widgets: ModelRc::from(model),
                    }
                })
                .collect();
            RowData { cards: ModelRc::new(VecModel::from(cards)) }
        })
        .collect();
    ModelRc::new(VecModel::from(rows))
}

fn items(items: impl Iterator<Item = ItemData>) -> ModelRc<ItemData> {
    ModelRc::new(VecModel::from(items.collect::<Vec<_>>()))
}

/// Canvas geometry (see Canvas and Card in ui/canvas.slint and the tokens in ui/theme.slint),
/// for drawing chart images at their exact size.
const CANVAS_WIDTH: u32 = 800;
const GAP: u32 = 12;
const CARD_PADDING: u32 = 16;
const CHART_HEIGHT: u32 = 96;

/// The inner width of a card spanning `span` columns.
fn content_width(span: u8) -> u32 {
    let span = u32::from(span);
    let column = (CANVAS_WIDTH - 5 * GAP) / 4;
    column * span + GAP * (span - 1) - 2 * CARD_PADDING
}

fn widget_data(widget: &Widget, now_s: i32, span: u8) -> WidgetData {
    let mut d = WidgetData { wide: span >= 2, ..WidgetData::default() };
    match widget {
        Widget::Clock { date, .. } => {
            d.kind = WidgetKind::Clock;
            d.date = *date;
        }
        Widget::Text { text: body, size, .. } => {
            d.kind = WidgetKind::Text;
            d.text = sanitize(body, true).as_ref().into();
            d.size = match size {
                TextSize::Small => 0,
                TextSize::Body => 1,
                TextSize::Large => 2,
                TextSize::Huge => 3,
            };
        }
        Widget::Stat { label, value, unit, trend, .. } => {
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
        }
        Widget::List { items: list, checkable, .. } => {
            d.kind = WidgetKind::List;
            d.checkable = *checkable;
            d.items = items(list.iter().map(|item: &ListItem| ItemData {
                text: text(item.text()),
                detail: item.detail().map(text).unwrap_or_default(),
                checked: item.checked(),
            }));
        }
        Widget::Table { rows, .. } => {
            d.kind = WidgetKind::Table;
            d.items = items(rows.iter().map(|[key, value]| ItemData {
                text: text(key),
                detail: text(value),
                checked: false,
            }));
        }
        Widget::Progress { label, value, max, .. } => {
            d.kind = WidgetKind::Progress;
            d.text = opt(label);
            d.value = value / max;
        }
        Widget::Chart { label, style, points, .. } => {
            d.kind = WidgetKind::Chart;
            d.text = opt(label);
            match style {
                ChartStyle::Line => d.image = crate::chart::line(points, content_width(span), CHART_HEIGHT),
                ChartStyle::Bars => d.bars = ModelRc::new(VecModel::from(bar_heights(points))),
            }
        }
        Widget::Countdown { label, seconds, .. } => {
            d.kind = WidgetKind::Countdown;
            d.text = opt(label);
            let seconds = i32::try_from(*seconds).unwrap_or(i32::MAX);
            d.end_s = now_s.saturating_add(seconds);
            d.total_s = seconds;
        }
        Widget::Icon { name, label, .. } => {
            d.kind = WidgetKind::Icon;
            d.icon = IconName::ALL.iter().position(|n| n == name).unwrap_or(0) as i32;
            d.text = opt(label);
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
    }
    d
}

/// Heights 0..1 relative to the largest magnitude, measured from zero (or from the minimum when
/// every value is negative).
fn bar_heights(points: &[f32]) -> Vec<f32> {
    let base = points.iter().copied().fold(0.0_f32, f32::min);
    let top = points.iter().copied().fold(f32::MIN, f32::max);
    let range = top - base;
    points.iter().map(|p| if range > 0.0 { (p - base) / range } else { 0.5 }).collect()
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
    fn bars_are_relative_to_zero() {
        assert_eq!(bar_heights(&[0.0, 5.0, 10.0]), vec![0.0, 0.5, 1.0]);
        assert_eq!(bar_heights(&[2.0, 4.0]), vec![0.5, 1.0]);
        assert_eq!(bar_heights(&[-2.0, 2.0]), vec![0.0, 1.0]);
    }
}
