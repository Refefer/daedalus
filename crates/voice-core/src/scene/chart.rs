//! Charts: one to five series of numbers as lines, filled areas or bars, with x labels under
//! their points, a y axis (a chosen or a rounded automatic range) and optional value labels.

use serde::{Deserialize, Serialize};

use super::style::Color;
use super::{MAX_CHART_POINTS, WidgetId};

pub const MAX_SERIES: usize = 5;
/// The largest value (either sign) a chart plots: far past anything shown, and small enough that
/// the axis arithmetic stays finite.
const MAX_VALUE: f32 = 1e15;

fn plottable(v: f32) -> bool {
    v.is_finite() && v.abs() <= MAX_VALUE
}
/// Bytes per x label and per series name.
pub const MAX_LABEL: usize = 24;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChartStyle {
    #[default]
    Line,
    /// A line with the area under it filled.
    Area,
    Bars,
}

/// The plot's height.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChartHeight {
    Small,
    #[default]
    Medium,
    Large,
}

impl ChartHeight {
    pub fn pixels(self) -> u32 {
        match self {
            Self::Small => 72,
            Self::Medium => 120,
            Self::Large => 180,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Series {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub points: Vec<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<Color>,
}

/// A validated chart: 1–[`MAX_SERIES`] series of the same length (2–[`MAX_CHART_POINTS`]),
/// labels one per point or none, and a y range with `min < max` when given.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "RawChart", into = "RawChart")]
pub struct Chart {
    pub id: Option<WidgetId>,
    /// The caption above the plot.
    pub label: Option<String>,
    pub style: ChartStyle,
    pub series: Vec<Series>,
    /// One per point, or empty.
    pub labels: Vec<String>,
    pub y_min: Option<f32>,
    pub y_max: Option<f32>,
    /// The step between the axis's ticks, when the plot is tall enough for them.
    pub y_step: Option<f32>,
    /// Appended to the axis's numbers ("°", "%").
    pub unit: Option<String>,
    pub grid: bool,
    /// Each point's value written at it.
    pub values: bool,
    pub height: ChartHeight,
}

fn yes() -> bool {
    true
}

fn is_true(b: &bool) -> bool {
    *b
}

/// The JSON the agent writes: `points` (one series) or `series`.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct RawChart {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<WidgetId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    #[serde(default)]
    style: ChartStyle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    points: Option<Vec<f32>>,
    /// With `points`: the line's or bars' colour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    color: Option<Color>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    series: Option<Vec<Series>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    y_min: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    y_max: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    y_step: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unit: Option<String>,
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    grid: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    values: bool,
    #[serde(default)]
    height: ChartHeight,
}

impl TryFrom<RawChart> for Chart {
    type Error = String;
    fn try_from(raw: RawChart) -> Result<Self, String> {
        let series = match (raw.points, raw.series) {
            (Some(points), None) => vec![Series { name: None, points, color: raw.color }],
            (None, Some(_)) if raw.color.is_some() => return Err("color: give each series its own color".into()),
            (None, Some(series)) => series,
            (Some(_), Some(_)) => return Err("give points (one series) or series, not both".into()),
            (None, None) => {
                return Err("points: a chart's numbers go in points, e.g. \"points\": [3, 5, 2] (or in series for several lines)".into());
            }
        };
        if series.is_empty() || series.len() > MAX_SERIES {
            return Err(format!("series: 1–{MAX_SERIES} series"));
        }
        let count = series[0].points.len();
        for (i, s) in series.iter().enumerate() {
            let at = if series.len() == 1 { "points".to_owned() } else { format!("series[{i}].points") };
            if !(2..=MAX_CHART_POINTS).contains(&s.points.len()) {
                return Err(format!("{at}: must have 2–{MAX_CHART_POINTS} values"));
            }
            if s.points.len() != count {
                return Err(format!("{at}: every series needs the same number of points ({count})"));
            }
            if s.points.iter().any(|&p| !plottable(p)) {
                return Err(format!("{at}: must all be numbers (within ±{MAX_VALUE:e})"));
            }
            if s.name.as_ref().is_some_and(|n| n.len() > MAX_LABEL) {
                return Err(format!("series[{i}].name: at most {MAX_LABEL} bytes"));
            }
        }
        if !raw.labels.is_empty() && raw.labels.len() != count {
            return Err(format!("labels: one per point ({count}), got {}", raw.labels.len()));
        }
        if let Some(i) = raw.labels.iter().position(|l| l.len() > MAX_LABEL) {
            return Err(format!("labels[{i}]: at most {MAX_LABEL} bytes"));
        }
        for (name, v) in [("y_min", raw.y_min), ("y_max", raw.y_max)] {
            if v.is_some_and(|v| !plottable(v)) {
                return Err(format!("{name}: must be a number (within ±{MAX_VALUE:e})"));
            }
        }
        if raw.y_step.is_some_and(|v| !plottable(v) || v <= 0.0) {
            return Err("y_step: must be a number above 0".into());
        }
        if let (Some(lo), Some(hi)) = (raw.y_min, raw.y_max)
            && lo >= hi
        {
            return Err("y_max: must be above y_min".into());
        }
        Ok(Chart {
            id: raw.id,
            label: raw.label,
            style: raw.style,
            series,
            labels: raw.labels,
            y_min: raw.y_min,
            y_max: raw.y_max,
            y_step: raw.y_step,
            unit: raw.unit,
            grid: raw.grid,
            values: raw.values,
            height: raw.height,
        })
    }
}

impl From<Chart> for RawChart {
    fn from(c: Chart) -> Self {
        let plain = c.series.len() == 1 && c.series[0].name.is_none();
        let (points, color, series) = if plain {
            let only = c.series.into_iter().next().expect("one");
            (Some(only.points), only.color, None)
        } else {
            (None, None, Some(c.series))
        };
        RawChart {
            id: c.id,
            label: c.label,
            style: c.style,
            points,
            color,
            series,
            labels: c.labels,
            y_min: c.y_min,
            y_max: c.y_max,
            y_step: c.y_step,
            unit: c.unit,
            grid: c.grid,
            values: c.values,
            height: c.height,
        }
    }
}

impl Chart {
    pub fn point_count(&self) -> usize {
        self.series[0].points.len()
    }

    pub(super) fn text_len(&self) -> usize {
        self.label.as_ref().map_or(0, String::len)
            + self.unit.as_ref().map_or(0, String::len)
            + self.labels.iter().map(String::len).sum::<usize>()
            + self.series.iter().filter_map(|s| s.name.as_ref()).map(String::len).sum::<usize>()
    }

    /// Points outside a given `y_min`..`y_max` (drawn cut off at the edge).
    pub fn points_outside(&self) -> usize {
        let (lo, hi) = (self.y_min.unwrap_or(f32::MIN), self.y_max.unwrap_or(f32::MAX));
        self.series.iter().flat_map(|s| &s.points).filter(|&&p| p < lo || p > hi).count()
    }
}

/// Noto Sans Regular's advance widths in thousandths of an em (`w7c-ui/ui/fonts`), for
/// U+0020–U+007E.
const ASCII_WIDTHS: [u16; 95] = [
    260, 269, 408, 646, 572, 831, 732, 225, 300, 300, 551, 572, 268, 322, 268, 372,
    572, 572, 572, 572, 572, 572, 572, 572, 572, 572, 268, 268, 572, 572, 572, 434,
    899, 639, 650, 632, 730, 556, 519, 728, 741, 339, 273, 619, 524, 907, 760, 781,
    605, 781, 622, 549, 556, 731, 600, 930, 586, 566, 572, 329, 372, 329, 572, 444,
    281, 561, 615, 480, 615, 564, 344, 615, 618, 258, 258, 534, 258, 935, 618, 605,
    615, 615, 413, 479, 361, 618, 508, 786, 529, 510, 470, 380, 551, 380, 572,
];
/// The same for U+00A0–U+00FF (°, accented letters).
const LATIN1_WIDTHS: [u16; 96] = [
    260, 269, 572, 572, 572, 572, 551, 513, 580, 832, 357, 509, 572, 322, 832, 500,
    428, 572, 350, 350, 281, 623, 655, 268, 225, 350, 376, 509, 745, 771, 781, 434,
    639, 639, 639, 639, 639, 639, 881, 632, 556, 556, 556, 556, 339, 339, 339, 339,
    730, 760, 781, 781, 781, 781, 781, 572, 781, 731, 731, 731, 731, 566, 605, 631,
    561, 561, 561, 561, 561, 561, 864, 480, 564, 564, 564, 564, 258, 258, 258, 258,
    605, 618, 605, 605, 605, 605, 605, 572, 605, 618, 618, 618, 618, 510, 615, 510,
];

/// A character's advance in thousandths of an em.
fn char_width(c: char) -> u16 {
    match c {
        ' '..='~' => ASCII_WIDTHS[c as usize - 0x20],
        '\u{a0}'..='\u{ff}' => LATIN1_WIDTHS[c as usize - 0xa0],
        '–' => 500,
        '—' => 1000,
        '‘' | '’' => 175,
        '“' | '”' => 359,
        '•' => 376,
        '…' => 791,
        '€' => 572,
        // CJK and other full-width scripts.
        '\u{2e80}'.. => 1000,
        // Anything else: as wide as the font's missing-glyph box.
        _ => 600,
    }
}

/// The width of `text` on one line at `size` px, in Noto Sans Regular, as Slint's renderer
/// lays it out: each character's advance rounded to whole pixels.
pub fn text_width(text: &str, size: f32) -> f32 {
    text.chars().map(|c| (f32::from(char_width(c)) * size / 1000.0).round()).sum()
}

/// The width of `text` at 14 px (axis numbers, x labels, legend names, chips).
pub fn small_text_width(text: &str) -> f32 {
    text_width(text, 14.0)
}

/// Space kept free above and below the plotted range (half a tick label).
const INSET_Y: f32 = 8.0;
/// Most steps on the value axis, however tall the plot.
const MAX_STEPS: f32 = 10.0;
/// The least height a tick needs when the chart states its step (its label is 18 px tall).
const TICK_ROOM: f32 = 20.0;
const MAX_TICKS: usize = 32;
/// Space kept free left and right of the first and last point of a line.
const INSET_X: f32 = 6.0;
/// Between x labels.
const LABEL_GAP: f32 = 6.0;
/// The card's padding right of the plot (`content_width` in the parent module).
const CARD_PADDING: f32 = 16.0;

/// Where everything in a chart goes, in pixels, for a card `content_width` wide.
#[derive(Clone, Debug, PartialEq)]
pub struct Geometry {
    /// The y axis: its range and step.
    pub min: f32,
    pub max: f32,
    pub step: f32,
    /// Ticks bottom to top: (y within the plot, text).
    pub ticks: Vec<(f32, String)>,
    /// The tick column left of the plot.
    pub axis_width: u32,
    pub plot_width: u32,
    pub height: u32,
    /// Each point's x within the plot (a bar group's centre).
    pub xs: Vec<f32>,
    /// Bars: each bar's width (series side by side within a group).
    pub bar_width: f32,
    /// Every `label_stride`-th x label is shown.
    pub label_stride: usize,
    /// x labels: (left within the plot, width, text).
    pub labels: Vec<(f32, f32, String)>,
    /// Value labels: (centre x, top y, text), within the plot.
    pub values: Vec<(f32, f32, String)>,
}

impl Geometry {
    /// The y within the plot for `v` (clamped to the plot).
    pub fn y(&self, v: f32) -> f32 {
        let span = (self.height as f32 - 2.0 * INSET_Y).max(1.0);
        let t = ((v - self.min) / (self.max - self.min)).clamp(0.0, 1.0);
        self.height as f32 - INSET_Y - t * span
    }

    /// Bar `series` of point `i`: (left, width) within the plot.
    pub fn bar(&self, i: usize, series: usize, of: usize) -> (f32, f32) {
        let group = self.bar_width * of as f32;
        (self.xs[i] - group / 2.0 + series as f32 * self.bar_width, self.bar_width)
    }
}

/// The smallest of 1, 2 and 5 times a power of ten that is at least `raw`.
fn nice_step(raw: f32) -> f32 {
    let raw = raw.max(f32::MIN_POSITIVE);
    let power = 10f32.powf(raw.log10().floor());
    [1.0, 2.0, 5.0, 10.0].into_iter().map(|m| m * power).find(|&s| s >= raw * 0.999).unwrap_or(10.0 * power)
}

/// A rounded axis range for data in `lo..=hi` (`include_zero` for bars), honouring a given
/// `y_min`/`y_max`: (min, max, step) with about four steps.
#[cfg(test)]
fn nice_range(lo: f32, hi: f32, include_zero: bool, y_min: Option<f32>, y_max: Option<f32>) -> (f32, f32, f32) {
    nice_range_in(lo, hi, include_zero, y_min, y_max, 4.0)
}

/// [`nice_range`] with about `steps` steps.
fn nice_range_in(lo: f32, hi: f32, include_zero: bool, y_min: Option<f32>, y_max: Option<f32>, steps: f32) -> (f32, f32, f32) {
    let (mut lo, mut hi) = if include_zero { (lo.min(0.0), hi.max(0.0)) } else { (lo, hi) };
    if let Some(m) = y_min {
        lo = m;
    }
    if let Some(m) = y_max {
        hi = m;
    }
    if hi <= lo {
        // Flat data, or a limit on the wrong side of it: a range around the limit that was given
        // (it's the axis's end, whatever the data), else around the data.
        let pad = |v: f32| if v == 0.0 { 1.0 } else { v.abs() * 0.1 };
        (lo, hi) = match (y_min, y_max) {
            (Some(m), _) => (m, m + pad(m)),
            (None, Some(m)) => (m - pad(m), m),
            (None, None) => (lo - pad(lo), lo + pad(lo)),
        };
    }
    let step = nice_step((hi - lo) / steps);
    let min = y_min.unwrap_or((lo / step).floor() * step);
    // (A top limit at or under the bottom one can't be the top.)
    let max = y_max.filter(|&m| m > min).unwrap_or((hi / step).ceil() * step);
    (min, max, step)
}

/// Decimals that show `step` exactly (0 for whole steps).
fn decimals(step: f32) -> usize {
    if step >= 1.0 { 0 } else { (-step.log10().floor()) as usize }
}

/// A number as an axis or value label: `decimals` places, no "-0", then `unit`.
pub fn number_text(v: f32, decimals: usize, unit: &str) -> String {
    let mut text = format!("{v:.decimals$}");
    if text.trim_start_matches('-').chars().all(|c| c == '0' || c == '.') {
        text = text.trim_start_matches('-').to_owned();
    }
    format!("{text}{unit}")
}

impl Chart {
    /// The layout for a card `content_width` wide, at the chart's own height.
    pub fn geometry(&self, content_width: u32) -> Geometry {
        self.geometry_sized(content_width, self.height.pixels())
    }

    /// The layout for a card `content_width` wide with a plot `height` px tall (a chart filling
    /// its card); a short plot gets fewer ticks, so their labels don't run together.
    pub fn geometry_sized(&self, content_width: u32, height: u32) -> Geometry {
        let all = self.series.iter().flat_map(|s| s.points.iter().copied());
        let (lo, hi) = all.fold((f32::MAX, f32::MIN), |(lo, hi), p| (lo.min(p), hi.max(p)));
        let bars = self.style == ChartStyle::Bars;
        // A tick label is 18 px tall: keep them at least 24 px apart, so a tall plot (one filling
        // its card) is read to a finer step than a short one.
        let steps = ((height as f32 - 2.0 * INSET_Y) / 24.0).floor().clamp(1.0, MAX_STEPS);
        let (mut min, mut max, mut step) = nice_range_in(lo, hi, bars, self.y_min, self.y_max, steps);
        if let Some(asked) = self.y_step {
            // The step that was asked for, doubled until its labels have room.
            let room = ((height as f32 - 2.0 * INSET_Y) / TICK_ROOM).floor().max(1.0);
            step = asked;
            while (max - min) / step > room {
                step *= 2.0;
            }
            min = self.y_min.unwrap_or((min / step).floor() * step);
            max = self.y_max.unwrap_or((max / step).ceil() * step);
        }
        let unit = self.unit.as_deref().unwrap_or("");
        let places = decimals(step);

        let mut tick_values = Vec::new();
        let mut v = (min / step).ceil() * step;
        while v <= max + step * 0.001 && tick_values.len() < MAX_TICKS {
            tick_values.push(v);
            v += step;
        }
        let tick_texts: Vec<String> = tick_values.iter().map(|&v| number_text(v, places, unit)).collect();
        let axis_width = tick_texts.iter().map(|t| small_text_width(t)).fold(0.0, f32::max).ceil() as u32 + 8;
        let plot_width = content_width.saturating_sub(axis_width).max(40);
        let n = self.point_count();
        let w = plot_width as f32;

        let (xs, spacing): (Vec<f32>, f32) = if bars {
            let slot = w / n as f32;
            ((0..n).map(|i| (i as f32 + 0.5) * slot).collect(), slot)
        } else {
            let spacing = (w - 2.0 * INSET_X) / (n - 1) as f32;
            ((0..n).map(|i| INSET_X + i as f32 * spacing).collect(), spacing)
        };
        let bar_width = if bars { (spacing * 0.7 / self.series.len() as f32).max(2.0) } else { 0.0 };

        let widest = self.labels.iter().map(|l| small_text_width(l)).fold(0.0, f32::max) + LABEL_GAP;
        let label_stride = if self.labels.is_empty() { 1 } else { (widest / spacing).ceil().max(1.0) as usize };
        // A label may run into the card's padding past the plot's right edge, and into the
        // axis column on the left.
        let box_width = (spacing * label_stride as f32).max(widest);
        let labels = self
            .labels
            .iter()
            .enumerate()
            .filter(|(i, _)| i % label_stride == 0)
            .map(|(i, text)| {
                // The box is the label's whole slot (so it never elides needlessly); only the text
                // in its middle must stay on the card.
                // (Not `clamp`: a label wider than a narrow card has no such range, and stays
                // inside the right edge.)
                let centre = xs[i].max(widest / 2.0 - axis_width as f32).min(w + CARD_PADDING - widest / 2.0);
                (centre - box_width / 2.0, box_width, text.clone())
            })
            .collect();

        let mut geometry = Geometry {
            min,
            max,
            step,
            ticks: Vec::new(),
            axis_width,
            plot_width,
            height,
            xs,
            bar_width,
            label_stride,
            labels,
            values: Vec::new(),
        };
        geometry.ticks = tick_values.iter().zip(tick_texts).map(|(&v, t)| (geometry.y(v), t)).collect();
        if self.values {
            let value_places = places.max(usize::from(self.series.iter().flat_map(|s| &s.points).any(|p| p.fract() != 0.0)));
            for (s, series) in self.series.iter().enumerate() {
                for (i, &p) in series.points.iter().enumerate().filter(|(i, _)| i % label_stride == 0) {
                    let x = if bars {
                        let (left, width) = geometry.bar(i, s, self.series.len());
                        left + width / 2.0
                    } else {
                        geometry.xs[i]
                    };
                    let top = if bars && p < 0.0 { geometry.y(p) + 2.0 } else { geometry.y(p) - 18.0 };
                    geometry.values.push((x, top.max(0.0), number_text(p, value_places.min(2), "")));
                }
            }
        }
        geometry
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chart(json: &str) -> Chart {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn a_tall_plot_is_read_to_a_finer_step() {
        let chart: Chart = serde_json::from_str(r#"{"points":[31,88],"style":"line","y_min":0,"y_max":100}"#).unwrap();
        let ticks = |height| chart.geometry_sized(600, height).ticks.iter().map(|t| t.1.clone()).collect::<Vec<_>>();
        assert_eq!(ticks(72), ["0", "50", "100"]);
        assert_eq!(ticks(300), ["0", "10", "20", "30", "40", "50", "60", "70", "80", "90", "100"]);
    }

    #[test]
    fn a_stated_step_is_used_where_its_labels_have_room() {
        let chart: Chart = serde_json::from_str(r#"{"points":[31,88],"y_min":0,"y_max":100,"y_step":10}"#).unwrap();
        let ticks = |height| chart.geometry_sized(600, height).ticks.iter().map(|t| t.1.clone()).collect::<Vec<_>>();
        assert_eq!(ticks(220).len(), 11);
        assert_eq!(ticks(120), ["0", "20", "40", "60", "80", "100"]);
        assert!(serde_json::from_str::<Chart>(r#"{"points":[1,2],"y_step":0}"#).is_err());
    }

    #[test]
    fn ranges_are_rounded() {
        assert_eq!(nice_range(0.0, 9.3, false, None, None), (0.0, 10.0, 5.0));
        assert_eq!(nice_range(46.0, 75.0, false, None, None), (40.0, 80.0, 10.0));
        assert_eq!(nice_range(46.0, 75.0, true, None, None), (0.0, 80.0, 20.0));
        assert_eq!(nice_range(-3.0, 2.0, true, None, None), (-4.0, 2.0, 2.0));
        assert_eq!(nice_range(5.0, 5.0, false, None, None), (4.5, 5.5, 0.5));
        assert_eq!(nice_range(46.0, 75.0, false, Some(30.0), Some(90.0)), (30.0, 90.0, 20.0));
        // A limit on the far side of the data still gives a range with some height.
        for (y_min, y_max) in [(None, Some(30.0)), (Some(90.0), None), (Some(50.0), Some(50.0))] {
            let (lo, hi, step) = nice_range(46.0, 75.0, false, y_min, y_max);
            assert!(lo < hi && step > 0.0, "{y_min:?} {y_max:?}: {lo} {hi} {step}");
        }
        assert!(plottable(1e15) && !plottable(1e16) && !plottable(f32::NAN) && !plottable(f32::INFINITY));
        assert_eq!(number_text(-0.0, 0, "°"), "0°");
        assert_eq!(number_text(2.5, 1, "%"), "2.5%");
    }

    #[test]
    fn labels_sit_under_their_points() {
        let c = chart(r#"{"style":"bars","points":[63,65,71,75,74],"labels":["Sun","Mon","Tue","Wed","Thu"],"unit":"°"}"#);
        let g = c.geometry(744);
        assert_eq!(g.label_stride, 1);
        for ((left, width, _), x) in g.labels.iter().zip(&g.xs) {
            assert!((left + width / 2.0 - x).abs() < 0.01, "label centred on its bar");
        }
        assert_eq!(g.ticks.first().map(|t| t.1.as_str()), Some("0°"));
        assert_eq!(g.ticks.last().map(|t| t.1.as_str()), Some("80°"));
        assert!(g.ticks[0].0 > g.ticks[1].0, "ticks run bottom to top");
        assert_eq!(g.axis_width + g.plot_width, 744);
    }

    #[test]
    fn crowded_labels_are_thinned() {
        let points: Vec<String> = (0..24).map(|i| i.to_string()).collect();
        let labels: Vec<String> = (0..24).map(|i| format!("\"{i:02}:00\"")).collect();
        let c = chart(&format!(r#"{{"points":[{}],"labels":[{}]}}"#, points.join(","), labels.join(",")));
        let g = c.geometry(153);
        assert!(g.label_stride > 1);
        assert_eq!(g.labels.len(), 24usize.div_ceil(g.label_stride));
        let g = c.geometry(744);
        assert!(g.label_stride <= 2, "{}", g.label_stride);
    }

    #[test]
    fn series_and_shorthand() {
        let c = chart(r#"{"series":[{"name":"High","points":[1,2]},{"name":"Low","points":[0,1],"color":"info"}]}"#);
        assert_eq!(c.series.len(), 2);
        let back: Chart = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(back, c);
        assert_eq!(serde_json::to_value(chart(r#"{"points":[1,2]}"#)).unwrap()["points"], serde_json::json!([1.0, 2.0]));
        let err = |json: &str| serde_json::from_str::<Chart>(json).unwrap_err().to_string();
        assert!(err(r#"{"points":[1,2],"series":[]}"#).contains("not both"));
        assert!(err(r#"{"series":[{"points":[1,2]},{"points":[1]}]}"#).contains("series[1].points"));
        assert!(err(r#"{"points":[1,2],"labels":["a"]}"#).contains("one per point"));
        assert!(err(r#"{"points":[1,2],"y_min":5,"y_max":5}"#).contains("above y_min"));
        assert!(err(r#"{"label":"x"}"#).contains("numbers go in points"));
        let series = |n: usize| format!(r#"{{"series":[{}]}}"#, vec![r#"{"points":[1,2]}"#; n].join(","));
        assert_eq!(chart(&series(5)).series.len(), 5);
        assert!(err(&series(6)).contains("1–5 series"));
    }

    #[test]
    fn bars_group_series_within_their_slot() {
        let c = chart(r#"{"style":"bars","series":[{"points":[1,2,3]},{"points":[3,2,1]}]}"#);
        let g = c.geometry(300);
        let slot = g.plot_width as f32 / 3.0;
        let (left0, w) = g.bar(1, 0, 2);
        let (left1, _) = g.bar(1, 1, 2);
        assert!(left0 >= slot && left1 + w <= 2.0 * slot);
        assert!((left0 + w - left1).abs() < 0.01, "side by side");
    }
}
