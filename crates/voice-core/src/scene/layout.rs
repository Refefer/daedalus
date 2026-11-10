//! The screen as a grid of slots: [`COLUMNS`] columns × [`SCREEN_ROWS`] rows a screen, more
//! rows scrolling, up to [`MAX_ROWS`]. A card covers `span` columns × `rows` rows, at a `col` and
//! `row` the agent gives or the first free spot that fits.
//!
//! Every widget's height is worked out here, from the same sizes `canvas.slint` draws with (the
//! UI then draws each widget at exactly that height), so a card whose widgets don't fit its rows
//! is refused before anything is drawn. Charts and the clock grow to fill what's left of their
//! card. The simulator's tests check these heights against Slint's own layout.

use super::{COLUMNS, Card, Chart, Chip, ListItem, TextSize, Widget, small_text_width};

/// Whether the model gives cards positions, or only sizes and the device places them (the
/// `assistant.card_positions` setting).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placing {
    Positions,
    Automatic,
}

/// Rows of the grid on one screen.
pub const SCREEN_ROWS: u8 = 6;
/// Deepest the grid goes (four screens), and the most rows one card takes.
pub const MAX_ROWS: u8 = 24;

/// The canvas: the 800 × 480 screen less the top bar (40) and the conversation line (56).
pub const CANVAS_WIDTH: u32 = 800;
pub const CANVAS_HEIGHT: u32 = 384;
/// Between slots, and around the grid.
pub const GAP: u32 = 12;
pub const COLUMN_WIDTH: u32 = (CANVAS_WIDTH - (COLUMNS as u32 + 1) * GAP) / COLUMNS as u32;
pub const ROW_HEIGHT: u32 = (CANVAS_HEIGHT - (SCREEN_ROWS as u32 + 1) * GAP) / SCREEN_ROWS as u32;

/// A card's padding left and right (`Theme.pad`), and above and below its widgets: a little
/// less, so a stat fits a two-row card, and less again in a one-row card, so a line fits.
pub const PAD: u32 = 16;
pub const PAD_Y: u32 = 12;
pub const PAD_SHORT: u32 = 10;
/// A card's title line, and the space after it and between widgets.
pub const TITLE: u32 = 19;
pub const SPACING: u32 = 12;
/// The shortest plot a chart draws.
pub const MIN_PLOT: u32 = 48;
/// Chart plots are images: at most as many pixels as two full-width large charts (~1 MB).
pub const MAX_CHART_PIXELS: u32 = 2 * 744 * 180;

/// Font sizes: small (labels, details), body, large, huge.
const SMALL: f32 = 14.0;
const BODY: f32 = 18.0;
const LARGE: f32 = 24.0;
const HUGE: f32 = 32.0;
/// Pre-rendered figure sizes (`build.rs` in w7c-ui), largest first.
pub const FIGURE_SIZES: [f32; 4] = [32.0, 24.0, 18.0, 14.0];
/// A stat's figure sizes, largest first.
const STAT_SIZES: [f32; 4] = [48.0, 32.0, 24.0, 18.0];
/// The clock's digits (the largest text there is: a bigger size would cost every character's
/// glyphs at that size, both weights, in the firmware and so in PSRAM; 112 px took 1.7 MB).
const CLOCK_DIGITS: f32 = 48.0;

// Widget parts (`canvas.slint`).
const LIST_ITEM_PADDING: u32 = 20;
const TABLE_ROW_PADDING: u32 = 12;
const TABLE_HEADER_GAP: u32 = 4;
const PROGRESS: u32 = 35;
const CHART_GAP: u32 = 4;
const CHART_LABELS: u32 = 18;
const COUNTDOWN_GAP: u32 = 6;
const COUNTDOWN_BAR: u32 = 6;
const ICON: u32 = 56;
/// The QR code's white box (the code is at most 160 px inside an 8 px quiet zone).
pub const QR_BOX: u32 = 176;
const QR_GAP: u32 = 8;
const BUTTON: u32 = 48;
const TOGGLE: u32 = 44;
const SLIDER: u32 = 48;
const TILE_GAP: u32 = 4;
pub const TILES_GAP: f32 = 8.0;
const AGENDA_GAP: u32 = 10;
const GAUGE_GAP: u32 = 4;
const CHIP: u32 = 28;
pub const CHIP_GAP: f32 = 6.0;
pub const CHIP_PADDING: f32 = 24.0;
const DIVIDER: u32 = 18;
const SPARK: u32 = 28;
const STAT_GAP: u32 = 2;

/// A line of text in Noto Sans at `size` px.
pub fn line_height(size: f32) -> u32 {
    (size * 1.362).floor() as u32
}

/// A card `span` columns wide.
pub fn card_width(span: u8) -> u32 {
    let span = u32::from(span.clamp(1, COLUMNS));
    COLUMN_WIDTH * span + GAP * (span - 1)
}

/// A card `rows` rows tall.
pub fn card_height(rows: u8) -> u32 {
    let rows = u32::from(rows.max(1));
    ROW_HEIGHT * rows + GAP * (rows - 1)
}

/// The padding above and below a card's widgets.
pub fn pad_y(rows: u8) -> u32 {
    if rows <= 1 { PAD_SHORT } else { PAD_Y }
}

/// The width inside a card spanning `span` columns.
pub fn content_width(span: u8) -> u32 {
    card_width(span) - 2 * PAD
}

/// The height inside a card `rows` tall for its widgets (below its title, when `titled`).
pub fn content_height(rows: u8, titled: bool) -> u32 {
    (card_height(rows) - 2 * pad_y(rows)).saturating_sub(if titled { TITLE + SPACING } else { 0 })
}

/// The fewest rows whose card holds `content` px of widgets, if any up to [`MAX_ROWS`] do.
pub fn rows_for(content: u32, titled: bool) -> Option<u8> {
    (1..=MAX_ROWS).find(|&rows| content_height(rows, titled) >= content)
}

/// The canvas's content height for a grid `rows` deep.
pub fn grid_height(rows: u8) -> u32 {
    GAP + u32::from(rows) * (ROW_HEIGHT + GAP)
}

/// Where a card goes on the canvas, in px.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Lines `text` wraps to at `size` px in `width` px (Noto Sans runs about 0.55 em a character;
/// `bold` text a little wider), breaking between words and inside a word longer than a line.
pub fn text_lines(text: &str, size: f32, width: f32, bold: bool) -> u32 {
    let per_char = size * if bold { 0.6 } else { 0.55 };
    let per_line = ((width / per_char).floor() as usize).max(1);
    let mut lines = 0;
    for paragraph in text.split('\n') {
        let mut used = 0usize;
        lines += 1;
        for word in paragraph.split_whitespace() {
            let mut len = word.chars().count();
            if used > 0 && used + 1 + len <= per_line {
                used += 1 + len;
                continue;
            }
            if used > 0 {
                lines += 1;
            }
            // A word longer than a line breaks where the line ends.
            while len > per_line {
                lines += 1;
                len -= per_line;
            }
            used = len;
        }
    }
    lines
}

fn text_height(text: &str, size: f32, width: u32) -> u32 {
    text_lines(text, size, width as f32, false) * line_height(size)
}

fn font(size: TextSize) -> f32 {
    match size {
        TextSize::Small => SMALL,
        TextSize::Body => BODY,
        TextSize::Large => LARGE,
        TextSize::Huge => HUGE,
    }
}

/// The largest figure size at which `text` fits `width` (Noto Sans: ~0.55 em a character).
pub fn figure_size(text: &str, width: f32) -> f32 {
    let chars = text.chars().count() as f32;
    FIGURE_SIZES.into_iter().find(|size| size * 0.55 * chars <= width).unwrap_or(SMALL)
}

/// A stat's unit beside a figure `size` px.
pub fn stat_unit_size(size: f32) -> f32 {
    if size >= 48.0 {
        24.0
    } else if size >= 32.0 {
        18.0
    } else {
        14.0
    }
}

/// The largest figure size at which a stat's value, unit and trend arrow fit `width`.
pub fn stat_size(value: &str, unit: Option<&str>, trend: bool, width: u32) -> f32 {
    let fits = |size: f32| {
        size * 0.55 * value.chars().count() as f32
            + unit.filter(|u| !u.is_empty()).map_or(0.0, |u| 6.0 + stat_unit_size(size) * 0.55 * u.chars().count() as f32)
            + if trend { 30.0 } else { 0.0 }
            <= width as f32
    };
    STAT_SIZES.into_iter().find(|&s| fits(s)).unwrap_or(18.0)
}

/// Each tile's width in a row of `n` across `width`.
pub fn tile_width(n: usize, width: u32) -> f32 {
    ((width as f32 - TILES_GAP * (n as f32 - 1.0)) / n as f32).floor()
}

/// Chips wrapped into rows across `width`: each row's chip indices.
pub fn chip_rows(chips: &[Chip], width: u32) -> Vec<Vec<usize>> {
    let mut rows: Vec<Vec<usize>> = vec![Vec::new()];
    let mut used = 0.0;
    for (i, chip) in chips.iter().enumerate() {
        let chip_width = small_text_width(&chip.text) + CHIP_PADDING;
        if used > 0.0 && used + CHIP_GAP + chip_width > width as f32 {
            rows.push(Vec::new());
            used = 0.0;
        }
        used += if used > 0.0 { CHIP_GAP } else { 0.0 } + chip_width;
        rows.last_mut().expect("a row").push(i);
    }
    rows
}

/// A legend entry's dot and the gap after it.
const LEGEND_DOT: f32 = 16.0;
/// Between legend entries on a row.
const LEGEND_GAP: f32 = 14.0;
/// Between legend rows.
const LEGEND_ROW_GAP: u32 = 4;

/// A chart's legend wrapped into rows across `width`: each row's series indices (none without
/// a named series).
pub fn legend_rows(chart: &Chart, width: u32) -> Vec<Vec<usize>> {
    if chart.series.iter().all(|s| s.name.is_none()) {
        return Vec::new();
    }
    let mut rows: Vec<Vec<usize>> = vec![Vec::new()];
    let mut used = 0.0;
    for (i, series) in chart.series.iter().enumerate() {
        let entry = LEGEND_DOT + small_text_width(series.name.as_deref().unwrap_or(""));
        if used > 0.0 && used + LEGEND_GAP + entry > width as f32 {
            rows.push(Vec::new());
            used = 0.0;
        }
        used += if used > 0.0 { LEGEND_GAP } else { 0.0 } + entry;
        rows.last_mut().expect("a row").push(i);
    }
    rows
}

/// The gauge's ring: larger on a wider card.
pub fn gauge_size(span: u8) -> u32 {
    if span >= 2 { 150 } else { 120 }
}

/// Table rows' heights (and the header's, 0 without one) at a card `width` wide.
pub fn table_heights(table: &super::Table, width: u32) -> (u32, Vec<u32>) {
    let (columns, rows) = table.grid();
    let widths = table.column_widths(width);
    let header = if table.has_header() {
        let lines = columns.iter().zip(&widths).map(|((label, _), w)| text_lines(label, SMALL, *w, true)).max().unwrap_or(1);
        lines * line_height(SMALL) + TABLE_HEADER_GAP
    } else {
        0
    };
    let rows = rows
        .iter()
        .map(|cells| {
            let lines = cells.iter().zip(&widths).map(|(cell, w)| text_lines(cell, BODY, *w, false)).max().unwrap_or(1);
            lines * line_height(BODY) + TABLE_ROW_PADDING
        })
        .collect();
    (header, rows)
}

/// The clock's height: its digits, with the date under them.
fn clock_height(date: bool) -> u32 {
    line_height(CLOCK_DIGITS) + if date { line_height(BODY) } else { 0 }
}

/// What a widget needs: a fixed height, or one that grows to fill its card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Need {
    Fixed(u32),
    /// A chart: `base` for its label, x labels and legend, plus a plot of at least `min`;
    /// `preferred` when the card's rows are left out.
    Chart { base: u32, min: u32, preferred: u32 },
    /// The clock: centred in whatever room its card has.
    Clock { date: bool },
}

impl Need {
    fn min(self) -> u32 {
        match self {
            Self::Fixed(h) => h,
            Self::Chart { base, min, .. } => base + min,
            Self::Clock { date } => clock_height(date),
        }
    }

    fn preferred(self) -> u32 {
        match self {
            Self::Fixed(h) => h,
            Self::Chart { base, preferred, .. } => base + preferred,
            Self::Clock { date } => clock_height(date),
        }
    }
}

fn need(widget: &Widget, span: u8) -> Need {
    let width = content_width(span);
    let label = |l: &Option<String>| l.as_deref().is_some_and(|l| !l.is_empty());
    Need::Fixed(match widget {
        Widget::Clock { date, .. } => return Need::Clock { date: *date },
        Widget::Text { text, size, .. } => text_height(text, font(*size), width),
        Widget::Stat { value, unit, trend, points, .. } => {
            let size = stat_size(value, unit.as_deref(), trend.is_some(), width);
            line_height(SMALL) + STAT_GAP + line_height(size) + if points.is_some() { STAT_GAP + SPARK } else { 0 }
        }
        Widget::List { items, .. } => items
            .iter()
            .map(|item: &ListItem| LIST_ITEM_PADDING + line_height(BODY) + if item.detail().is_some() { line_height(SMALL) } else { 0 })
            .sum(),
        Widget::Table(table) => {
            let (header, rows) = table_heights(table, width);
            header + rows.iter().sum::<u32>()
        }
        Widget::Progress { .. } => PROGRESS,
        Widget::Chart(chart) => {
            let base = if label(&chart.label) { line_height(SMALL) + CHART_GAP } else { 0 }
                + if chart.labels.is_empty() { 0 } else { CHART_GAP + CHART_LABELS }
                + match legend_rows(chart, width).len() as u32 {
                    0 => 0,
                    rows => CHART_GAP + rows * line_height(SMALL) + (rows - 1) * LEGEND_ROW_GAP,
                };
            return Need::Chart { base, min: MIN_PLOT, preferred: chart.height.pixels() };
        }
        Widget::Countdown { label: l, .. } => {
            (if label(l) { line_height(SMALL) + COUNTDOWN_GAP } else { 0 }) + line_height(CLOCK_DIGITS) + COUNTDOWN_GAP + COUNTDOWN_BAR
        }
        Widget::Icon { .. } => ICON,
        Widget::Qr { label: l, .. } => {
            QR_BOX + l.as_deref().filter(|l| !l.is_empty()).map_or(0, |l| QR_GAP + text_height(l, SMALL, width))
        }
        Widget::Button { .. } => BUTTON,
        // The label is one line (elided).
        Widget::Toggle { .. } => TOGGLE,
        Widget::Slider { .. } => line_height(SMALL) + SLIDER,
        Widget::Tiles { tiles, .. } => {
            let tile = tile_width(tiles.len(), width);
            let widest = tiles.iter().filter_map(|t| t.value.as_deref()).max_by_key(|v| v.chars().count()).unwrap_or("");
            let value = line_height(figure_size(widest, tile - 4.0));
            let icon = if tile >= 72.0 { 40 } else { 28 };
            tiles
                .iter()
                .map(|t| {
                    let parts = [Some(line_height(SMALL)), t.icon.map(|_| icon), t.value.as_ref().map(|_| value), t.detail.as_ref().map(|_| line_height(SMALL))];
                    let present: Vec<u32> = parts.into_iter().flatten().collect();
                    present.iter().sum::<u32>() + TILE_GAP * (present.len() as u32 - 1)
                })
                .max()
                .unwrap_or(0)
        }
        Widget::Agenda { events, .. } => {
            let each: u32 = events
                .iter()
                .map(|e| {
                    let time = line_height(SMALL) * if e.end.is_some() { 2 } else { 1 };
                    let title = line_height(BODY) + if e.detail.is_some() { line_height(SMALL) } else { 0 };
                    time.max(title)
                })
                .sum();
            each + AGENDA_GAP * (events.len() as u32).saturating_sub(1)
        }
        Widget::Gauge { label: l, .. } => gauge_size(span) + if label(l) { GAUGE_GAP + line_height(SMALL) } else { 0 },
        Widget::Chips { chips, .. } => {
            let rows = chip_rows(chips, width).len() as u32;
            rows * CHIP + (CHIP_GAP as u32) * (rows - 1)
        }
        Widget::Divider { .. } => DIVIDER,
    })
}

/// A widget's height in a card `span` columns wide whose rows are worked out for it (a chart at
/// its own height). The simulator's tests compare it with
/// Slint's layout.
pub fn preferred_height(widget: &Widget, span: u8) -> u32 {
    need(widget, span).preferred()
}

/// A short name for a widget, for messages and the layout map: `chart "Rain %"`, `list (4 items)`.
pub fn describe(widget: &Widget) -> String {
    fn quoted(kind: &str, text: Option<&str>) -> String {
        match text.filter(|t| !t.is_empty()) {
            Some(t) if t.chars().count() > 24 => format!("{kind} \"{}…\"", t.chars().take(23).collect::<String>()),
            Some(t) => format!("{kind} \"{t}\""),
            None => kind.to_owned(),
        }
    }
    let id = widget.id().map(|id| format!(" #{}", id.as_str())).unwrap_or_default();
    let name = match widget {
        Widget::Clock { .. } => "clock".to_owned(),
        Widget::Text { text, .. } => quoted("text", Some(text)),
        Widget::Stat { label, .. } => quoted("stat", Some(label)),
        Widget::List { items, .. } => format!("list ({} items)", items.len()),
        Widget::Table(t) => format!("table ({} rows)", t.grid().1.len()),
        Widget::Progress { label, .. } => quoted("progress", label.as_deref()),
        Widget::Chart(c) => quoted("chart", c.label.as_deref()),
        Widget::Countdown { label, .. } => quoted("countdown", label.as_deref()),
        Widget::Icon { label, .. } => quoted("icon", label.as_deref()),
        Widget::Qr { label, .. } => quoted("qr", label.as_deref()),
        Widget::Button { label, .. } => quoted("button", Some(label)),
        Widget::Toggle { label, .. } => quoted("toggle", Some(label)),
        Widget::Slider { label, .. } => quoted("slider", Some(label)),
        Widget::Tiles { tiles, .. } => format!("tiles ({})", tiles.len()),
        Widget::Agenda { events, .. } => format!("agenda ({} events)", events.len()),
        Widget::Gauge { label, .. } => quoted("gauge", label.as_deref()),
        Widget::Chips { chips, .. } => format!("chips ({})", chips.len()),
        Widget::Divider { label, .. } => quoted("divider", label.as_deref()),
    };
    name + &id
}

/// A widget as laid out: its height, and a chart's plot height.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WidgetBox {
    pub height: u32,
    pub plot: Option<u32>,
}

/// A card as laid out: its slot, and its widgets' heights.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CardBox {
    pub card: usize,
    pub col: u8,
    pub row: u8,
    pub span: u8,
    pub rows: u8,
    /// Px of its content height the widgets take (all of it when one grows).
    pub used: u32,
    pub widgets: Vec<WidgetBox>,
}

impl CardBox {
    pub fn rect(&self) -> Rect {
        Rect {
            x: GAP + u32::from(self.col - 1) * (COLUMN_WIDTH + GAP),
            y: GAP + u32::from(self.row - 1) * (ROW_HEIGHT + GAP),
            width: card_width(self.span),
            height: card_height(self.rows),
        }
    }

    pub fn pad_y(&self) -> u32 {
        pad_y(self.rows)
    }
}

/// Every card's slot and widget heights, in the scene's card order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    pub cards: Vec<CardBox>,
    /// Rows of the grid in use (the deepest card's last row).
    pub rows: u8,
}

fn titled(card: &Card) -> bool {
    card.title.as_deref().is_some_and(|t| !t.is_empty())
}

/// `cards[2] ("Rain")`, for messages.
pub fn card_name(cards: &[Card], i: usize) -> String {
    match cards[i].title.as_deref().filter(|t| !t.is_empty()) {
        Some(title) => format!("cards[{i}] (\"{title}\")"),
        None => format!("cards[{i}]"),
    }
}

/// Fits `card`'s widgets into `rows` rows: each widget's box, and the px used. With `fill`, the
/// leftover is shared by the charts and the clock; without (rows worked out from the widgets),
/// charts keep their preferred height. The error says how many px they'd need, and have.
fn fit(card: &Card, span: u8, rows: u8, fill: bool) -> Result<(Vec<WidgetBox>, u32), (u32, u32)> {
    let needs: Vec<Need> = card.widgets.iter().map(|w| need(w, span)).collect();
    let available = content_height(rows, titled(card));
    let spacing = SPACING * (needs.len() as u32).saturating_sub(1);
    let min = spacing + needs.iter().map(|n| n.min()).sum::<u32>();
    if min > available {
        return Err((min, available));
    }
    let growing = needs.iter().filter(|n| !matches!(n, Need::Fixed(_))).count() as u32;
    // Each growing widget has its least height, and an equal share of what's left over.
    let extra = if growing > 0 { (available - min) / growing } else { 0 };
    let boxes: Vec<WidgetBox> = needs
        .iter()
        .map(|n| match *n {
            Need::Fixed(height) => WidgetBox { height, ..WidgetBox::default() },
            Need::Chart { base, min, preferred } => {
                let plot = if fill { min + extra } else { preferred.min(min + extra) };
                WidgetBox { height: base + plot, plot: Some(plot) }
            }
            Need::Clock { date } => WidgetBox { height: clock_height(date) + extra, plot: None },
        })
        .collect();
    let used = spacing + boxes.iter().map(|b| b.height).sum::<u32>();
    Ok((boxes, used))
}

/// Why a card's widgets don't fit: what each needs.
fn too_short(cards: &[Card], i: usize, span: u8, rows: u8, (need_px, have_px): (u32, u32)) -> String {
    let card = &cards[i];
    let parts: Vec<String> = card
        .widgets
        .iter()
        .map(|w| match need(w, span) {
            Need::Fixed(h) => format!("{} {h} px", describe(w)),
            n => format!("{} at least {} px", describe(w), n.min()),
        })
        .collect();
    let rows_needed = rows_for(need_px, titled(card));
    let fix = match rows_needed {
        Some(r) => format!("give it rows: {r}"),
        None => "split it into two cards".to_owned(),
    };
    format!(
        "{}: its widgets need {need_px} px ({}, {SPACING} px between widgets), but rows: {rows} leaves {have_px} px. To fix: {fix}, \
         use a wider span, or move a widget to another card",
        card_name(cards, i),
        parts.join(", ")
    )
}

/// The slots `card` covers would be free in `grid` (`grid[row][col]`, 0-based).
fn free_at(grid: &[[Option<usize>; COLUMNS as usize]], col: u8, row: u8, span: u8, rows: u8) -> Result<(), usize> {
    for r in row..row + rows {
        for c in col..col + span {
            if let Some(other) = grid[usize::from(r - 1)][usize::from(c - 1)] {
                return Err(other);
            }
        }
    }
    Ok(())
}

/// Free slots as text: "col 3–4, rows 1–6; col 1–4, row 7", rows 1..=`through`.
pub fn free_text(grid: &[[Option<usize>; COLUMNS as usize]], through: u8) -> String {
    // Each row's free runs of columns.
    let runs = |r: usize| -> Vec<(u8, u8)> {
        let mut runs = Vec::new();
        let mut start = None;
        for c in 0..=COLUMNS as usize {
            let free = c < COLUMNS as usize && grid.get(r).is_none_or(|row| row[c].is_none());
            match (free, start) {
                (true, None) => start = Some(c as u8 + 1),
                (false, Some(s)) => {
                    runs.push((s, c as u8));
                    start = None;
                }
                _ => {}
            }
        }
        runs
    };
    let range = |a: u8, b: u8, one: &str, many: &str| if a == b { format!("{one} {a}") } else { format!("{many} {a}–{b}") };
    let mut parts: Vec<String> = Vec::new();
    let mut r = 0usize;
    while r < usize::from(through) {
        let here = runs(r);
        let mut end = r;
        while end + 1 < usize::from(through) && runs(end + 1) == here {
            end += 1;
        }
        for &(a, b) in &here {
            parts.push(format!("{}, {}", range(a, b, "col", "cols"), range(r as u8 + 1, end as u8 + 1, "row", "rows")));
        }
        r = end + 1;
    }
    if parts.is_empty() { "none".to_owned() } else { parts.join("; ") }
}

/// Lays `cards` out: heights first (refusing a card its widgets don't fit), then the cards with
/// a position, then the rest in order, each at the first free spot that fits.
pub fn lay_out(cards: &[Card]) -> Result<Layout, String> {
    let mut boxes: Vec<Option<CardBox>> = vec![None; cards.len()];
    let mut sized: Vec<(u8, u8, Vec<WidgetBox>, u32)> = Vec::new();
    for (i, card) in cards.iter().enumerate() {
        let span = card.span.get();
        let rows = match card.rows {
            Some(rows) => rows.get(),
            None => {
                let preferred = SPACING * (card.widgets.len() as u32).saturating_sub(1)
                    + card.widgets.iter().map(|w| need(w, span).preferred()).sum::<u32>();
                rows_for(preferred, titled(card)).ok_or_else(|| {
                    format!(
                        "{}: its widgets need {preferred} px, more than {MAX_ROWS} rows; split it into two cards",
                        card_name(cards, i)
                    )
                })?
            }
        };
        let (widgets, used) = fit(card, span, rows, card.rows.is_some()).map_err(|short| too_short(cards, i, span, rows, short))?;
        sized.push((span, rows, widgets, used));
    }

    let mut grid = vec![[None; COLUMNS as usize]; usize::from(MAX_ROWS)];
    let mut place = |i: usize, col: u8, row: u8, grid: &mut Vec<[Option<usize>; COLUMNS as usize]>| {
        let (span, rows, widgets, used) = sized[i].clone();
        for r in row..row + rows {
            for c in col..col + span {
                grid[usize::from(r - 1)][usize::from(c - 1)] = Some(i);
            }
        }
        boxes[i] = Some(CardBox { card: i, col, row, span, rows, used, widgets });
    };
    let deepest = |grid: &[[Option<usize>; COLUMNS as usize]]| {
        grid.iter().rposition(|r| r.iter().any(Option::is_some)).map_or(0, |r| r as u8 + 1)
    };

    // Cards with a position first.
    for (i, card) in cards.iter().enumerate() {
        let (Some(col), Some(row)) = (card.col, card.row) else { continue };
        let (span, rows) = (sized[i].0, sized[i].1);
        let (col, row) = (col.get(), row.get());
        if col + span - 1 > COLUMNS {
            return Err(format!("{}: col {col} with span {span} runs past column {COLUMNS}", card_name(cards, i)));
        }
        if row + rows - 1 > MAX_ROWS {
            return Err(format!("{}: row {row} with rows {rows} runs past row {MAX_ROWS}", card_name(cards, i)));
        }
        if let Err(other) = free_at(&grid, col, row, span, rows) {
            let through = deepest(&grid).max(SCREEN_ROWS);
            return Err(format!(
                "{} overlaps {} (col {col}, row {row}, span {span} × rows {rows}); free: {}",
                card_name(cards, i),
                card_name(cards, other),
                free_text(&grid, through)
            ));
        }
        place(i, col, row, &mut grid);
    }

    // The rest in order: the first free spot (in the given column or row, if one is).
    for (i, card) in cards.iter().enumerate() {
        if card.col.is_some() && card.row.is_some() {
            continue;
        }
        let (span, rows) = (sized[i].0, sized[i].1);
        let spot = (1..=MAX_ROWS + 1 - rows)
            .filter(|&r| card.row.is_none_or(|want| want.get() == r))
            .flat_map(|r| (1..=COLUMNS + 1 - span).map(move |c| (c, r)))
            .filter(|&(c, _)| card.col.is_none_or(|want| want.get() == c))
            .find(|&(c, r)| free_at(&grid, c, r, span, rows).is_ok());
        let Some((col, row)) = spot else {
            if card.col.is_some_and(|c| c.get() + span - 1 > COLUMNS) {
                return Err(format!("{}: col {} with span {span} runs past column {COLUMNS}", card_name(cards, i), card.col.map_or(0, |c| c.get())));
            }
            return Err(format!(
                "{}: no free spot for span {span} × rows {rows} within {MAX_ROWS} rows; free: {}",
                card_name(cards, i),
                free_text(&grid, deepest(&grid).max(SCREEN_ROWS))
            ));
        };
        place(i, col, row, &mut grid);
    }

    let chart_pixels: u32 = boxes
        .iter()
        .flatten()
        .flat_map(|b| b.widgets.iter().filter_map(|w| w.plot).map(move |plot| plot * content_width(b.span)))
        .sum();
    if chart_pixels > MAX_CHART_PIXELS {
        return Err(format!(
            "charts: {chart_pixels} px of chart area, at most {MAX_CHART_PIXELS} (two full-width charts 180 px tall); \
             give the charts' cards fewer rows or a narrower span, or show fewer charts"
        ));
    }
    let rows = deepest(&grid);
    Ok(Layout { cards: boxes.into_iter().map(|b| b.expect("every card was placed")).collect(), rows })
}

impl Layout {
    /// The grid: which card covers each slot, rows 1..=`self.rows`.
    pub fn grid(&self) -> Vec<[Option<usize>; COLUMNS as usize]> {
        let mut grid = vec![[None; COLUMNS as usize]; usize::from(self.rows.max(SCREEN_ROWS))];
        for b in &self.cards {
            for r in b.row..b.row + b.rows {
                for c in b.col..b.col + b.span {
                    grid[usize::from(r - 1)][usize::from(c - 1)] = Some(b.card);
                }
            }
        }
        grid
    }

    /// Free slots on the first screen and down to the last row in use.
    pub fn free(&self) -> String {
        free_text(&self.grid(), self.rows.max(SCREEN_ROWS))
    }

    /// The canvas's content height.
    pub fn height(&self) -> u32 {
        grid_height(self.rows.max(SCREEN_ROWS))
    }
}

/// The layout as text for the agent: a map of the grid with a letter for each card, what each
/// card holds and how much of it is used, and the free slots.
pub fn map(cards: &[Card], layout: &Layout) -> String {
    let rows = layout.rows.max(SCREEN_ROWS);
    let letter = |i: usize| char::from(b'A' + i as u8);
    let scrolls = if layout.rows > SCREEN_ROWS {
        format!("this scene uses {} rows, so rows {}–{} scroll", layout.rows, SCREEN_ROWS + 1, layout.rows)
    } else {
        format!("this scene uses {} of them", layout.rows)
    };
    let mut out = format!(
        "Grid: {COLUMNS} columns × {SCREEN_ROWS} rows a screen (col and row count from 1 at the top left); {scrolls}.\n    1 2 3 4\n"
    );
    for (r, row) in layout.grid().iter().enumerate().take(usize::from(rows)) {
        let cells: Vec<String> = row.iter().map(|c| c.map_or(".".to_owned(), |i| letter(i).to_string())).collect();
        out.push_str(&format!("{:>3} {}\n", r + 1, cells.join(" ")));
    }
    for b in &layout.cards {
        let card = &cards[b.card];
        let widgets: Vec<String> = card
            .widgets
            .iter()
            .zip(&b.widgets)
            .map(|(w, size)| match size.plot {
                Some(plot) => format!("{} (plot {plot} px)", describe(w)),
                None => describe(w),
            })
            .collect();
        let inside = content_height(b.rows, titled(card));
        out.push_str(&format!(
            "{} = {}: col {}, row {}, span {} × rows {} ({}); widgets use {} of {inside} px: {}\n",
            letter(b.card),
            card_name(cards, b.card),
            b.col,
            b.row,
            b.span,
            b.rows,
            if card.rows.is_some() { "rows given" } else { "rows to fit" },
            b.used,
            widgets.join(", ")
        ));
    }
    out.push_str(&format!("Free: {}", layout.free()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(json: &str) -> Card {
        serde_json::from_str(json).unwrap()
    }

    fn widget(json: &str) -> Widget {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn a_legend_wraps_when_its_names_dont_fit() {
        let chart = |json: &str| match widget(json) {
            Widget::Chart(c) => c,
            _ => unreachable!(),
        };
        let five = chart(
            r#"{"type":"chart","series":[{"name":"Living room","points":[1,2]},{"name":"Kitchen","points":[1,2]},{"name":"Bedroom","points":[1,2]},{"name":"Office","points":[1,2]},{"name":"Outside","points":[1,2]}]}"#,
        );
        assert_eq!(legend_rows(&five, content_width(4)), [vec![0, 1, 2, 3, 4]]);
        let half = legend_rows(&five, content_width(2));
        assert!(half.len() == 2 && half.concat() == [0, 1, 2, 3, 4], "{half:?}");
        assert_eq!(legend_rows(&five, content_width(1)), [vec![0], vec![1], vec![2, 3], vec![4]], "short names share a row");
        assert!(legend_rows(&chart(r#"{"type":"chart","points":[1,2]}"#), 744).is_empty(), "no names, no legend");
        let rows = |json: &str| preferred_height(&widget(json), 2);
        let one_row = rows(r#"{"type":"chart","series":[{"name":"A","points":[1,2]}]}"#);
        assert_eq!(preferred_height(&Widget::Chart(five), 2), one_row + LEGEND_ROW_GAP + line_height(SMALL));
    }

    #[test]
    fn the_grid_matches_the_canvas() {
        assert_eq!((COLUMN_WIDTH, ROW_HEIGHT), (185, 50));
        assert_eq!([1, 2, 3, 4, 5, 6].map(card_height), [50, 112, 174, 236, 298, 360]);
        assert_eq!([1, 2, 3, 4].map(content_width), [153, 350, 547, 744]);
        assert_eq!(grid_height(SCREEN_ROWS), CANVAS_HEIGHT);
        assert_eq!(content_height(1, false), 30, "a one-row card holds a line");
        assert_eq!(content_height(2, false), 88, "a two-row card holds a stat");
        assert_eq!(content_height(3, true), 174 - 24 - 31);
        assert_eq!(rows_for(88, false), Some(2));
        assert_eq!(rows_for(89, false), Some(3));
        let b = CardBox { card: 0, col: 3, row: 2, span: 2, rows: 3, used: 0, widgets: Vec::new() };
        assert_eq!(b.rect(), Rect { x: 12 + 2 * 197, y: 12 + 62, width: 382, height: 174 });
    }

    #[test]
    fn text_wraps_between_words() {
        assert_eq!(text_lines("Rain after 6 pm, about 5 mm.", 18.0, 153.0, false), 2);
        assert_eq!(text_lines("Rain after 6 pm, about 5 mm.", 18.0, 350.0, false), 1);
        assert_eq!(text_lines("one\ntwo", 18.0, 350.0, false), 2);
        assert_eq!(text_lines("", 18.0, 350.0, false), 1);
        // 30 characters a line at 14 px in 231 px: a 70-character word takes three lines.
        assert_eq!(text_lines(&"x".repeat(70), 14.0, 231.0, false), 3);
        assert_eq!([14.0, 18.0, 24.0, 32.0, 48.0, 112.0].map(line_height), [19, 24, 32, 43, 65, 152]);
    }

    #[test]
    fn widgets_measure_as_slint_draws_them() {
        let h = |json: &str, span: u8| need(&widget(json), span).min();
        assert_eq!(h(r#"{"type":"stat","label":"Outside","value":16,"unit":"°C","trend":"up"}"#, 1), 86);
        assert_eq!(h(r#"{"type":"list","items":["Milk","Eggs","Bread"]}"#, 2), 132);
        assert_eq!(h(r#"{"type":"list","items":[{"text":"Call","detail":"noon"},"Pay"]}"#, 2), 107);
        assert_eq!(h(r#"{"type":"progress","value":0.5}"#, 1), 35);
        assert_eq!(h(r#"{"type":"gauge","label":"Humidity","value":64}"#, 2), 173);
        assert_eq!(h(r#"{"type":"countdown","label":"Tea","seconds":300}"#, 1), 102);
        assert_eq!(h(r#"{"type":"chips","chips":["Vegetarian","30 min","Spicy"]}"#, 1), 62);
        assert_eq!(h(r#"{"type":"chart","label":"Steps","points":[3,5,2],"labels":["M","T","W"]}"#, 4), 23 + 48 + 22);
        assert_eq!(need(&widget(r#"{"type":"chart","label":"Steps","points":[3,5,2],"labels":["M","T","W"]}"#), 4).preferred(), 165);
    }

    #[test]
    fn charts_fill_their_card_and_a_short_card_is_refused() {
        // Two charts stacked full width on one screen, as two cards of three rows.
        let chart = r#"{"type":"chart","label":"Highs","points":[63,65,71],"labels":["Mon","Tue","Wed"]}"#;
        let cards = vec![card(&format!(r#"{{"rows":3,"title":"A","widgets":[{chart}]}}"#)), card(&format!(r#"{{"rows":3,"widgets":[{chart}]}}"#))];
        let layout = lay_out(&cards).unwrap();
        assert_eq!(layout.rows, 6);
        assert_eq!(layout.cards[0].widgets[0].plot, Some(174 - 24 - 31 - 45));
        assert_eq!(layout.cards[1].widgets[0].plot, Some(174 - 24 - 45));
        assert_eq!((layout.cards[1].col, layout.cards[1].row), (1, 4));
        // Two charts in one two-row card don't fit.
        let cramped = vec![card(&format!(r#"{{"rows":2,"title":"Both","widgets":[{chart},{chart}]}}"#))];
        let e = lay_out(&cramped).unwrap_err();
        assert!(e.starts_with("cards[0] (\"Both\"): its widgets need 198 px"), "{e}");
        assert!(e.contains("give it rows: 5"), "{e}");
    }

    #[test]
    fn cards_without_rows_are_as_tall_as_their_widgets() {
        let layout = lay_out(&[card(r#"{"span":2,"widgets":[{"type":"stat","label":"Outside","value":16}]}"#)]).unwrap();
        // 86 px of stat: two rows hold 88.
        assert_eq!(layout.cards[0].rows, 2);
        // A chart keeps its height (medium: a 120 px plot) when rows are worked out for it.
        let chart = lay_out(&[card(r#"{"widgets":[{"type":"chart","points":[1,2]}]}"#)]).unwrap();
        assert_eq!((chart.cards[0].rows, chart.cards[0].widgets[0].plot), (3, Some(120)));
        let tall = vec![card(&format!(r#"{{"widgets":[{{"type":"list","items":[{}]}}]}}"#, vec![r#"{"text":"x","detail":"y"}"#; 20].join(",")))];
        // 20 items of 63 px: 1,260 px, and 21 rows hold 1,266.
        assert_eq!(lay_out(&tall).unwrap().cards[0].rows, 21);
    }

    #[test]
    fn cards_go_where_they_are_placed_and_the_rest_fill_free_spots() {
        let stat = r#"{"type":"stat","label":"A","value":1}"#;
        let cards: Vec<Card> = [
            format!(r#"{{"span":2,"rows":6,"col":1,"row":1,"widgets":[{stat}]}}"#),
            format!(r#"{{"span":2,"rows":3,"widgets":[{stat}]}}"#),
            format!(r#"{{"span":2,"rows":3,"widgets":[{stat}]}}"#),
            format!(r#"{{"span":4,"rows":2,"widgets":[{stat}]}}"#),
        ]
        .iter()
        .map(|j| card(j))
        .collect();
        let layout = lay_out(&cards).unwrap();
        let at: Vec<(u8, u8)> = layout.cards.iter().map(|b| (b.col, b.row)).collect();
        assert_eq!(at, [(1, 1), (3, 1), (3, 4), (1, 7)]);
        assert_eq!(layout.rows, 8);
        assert_eq!(layout.free(), "none");
    }

    #[test]
    fn a_column_or_row_alone_pins_that_much() {
        let stat = r#"{"type":"stat","label":"A","value":1}"#;
        let cards: Vec<Card> = [
            format!(r#"{{"span":1,"rows":3,"col":4,"widgets":[{stat}]}}"#),
            format!(r#"{{"span":1,"rows":3,"row":4,"widgets":[{stat}]}}"#),
        ]
        .iter()
        .map(|j| card(j))
        .collect();
        let at: Vec<(u8, u8)> = lay_out(&cards).unwrap().cards.iter().map(|b| (b.col, b.row)).collect();
        assert_eq!(at, [(4, 1), (1, 4)]);
    }

    #[test]
    fn overlaps_and_cards_past_the_edge_are_refused() {
        let stat = r#"{"type":"stat","label":"A","value":1}"#;
        let a = card(&format!(r#"{{"span":2,"rows":3,"col":1,"row":1,"title":"Today","widgets":[{stat}]}}"#));
        let b = card(&format!(r#"{{"span":2,"rows":3,"col":2,"row":2,"widgets":[{stat}]}}"#));
        let e = lay_out(&[a.clone(), b]).unwrap_err();
        assert_eq!(e, "cards[1] overlaps cards[0] (\"Today\") (col 2, row 2, span 2 × rows 3); free: cols 3–4, rows 1–3; cols 1–4, rows 4–6");
        let wide = card(&format!(r#"{{"span":3,"rows":3,"col":3,"row":1,"widgets":[{stat}]}}"#));
        assert_eq!(lay_out(&[wide]).unwrap_err(), "cards[0]: col 3 with span 3 runs past column 4");
        let deep = card(&format!(r#"{{"rows":3,"col":1,"row":23,"widgets":[{stat}]}}"#));
        assert!(lay_out(&[deep]).unwrap_err().contains("runs past row 24"));
    }

    #[test]
    fn the_map_shows_where_everything_is() {
        let cards = vec![
            card(r#"{"span":2,"rows":4,"title":"Today","widgets":[{"type":"stat","label":"High","value":"74°"}]}"#),
            card(r#"{"span":2,"rows":3,"widgets":[{"type":"chart","label":"Rain","points":[1,2]}]}"#),
        ];
        let layout = lay_out(&cards).unwrap();
        assert_eq!(
            map(&cards, &layout),
            "Grid: 4 columns × 6 rows a screen (col and row count from 1 at the top left); this scene uses 4 of them.\n    1 2 3 4\n  \
             1 A A B B\n  2 A A B B\n  3 A A B B\n  4 A A . .\n  5 . . . .\n  6 . . . .\n\
             A = cards[0] (\"Today\"): col 1, row 1, span 2 × rows 4 (rows given); widgets use 86 of 181 px: stat \"High\"\n\
             B = cards[1]: col 3, row 1, span 2 × rows 3 (rows given); widgets use 150 of 150 px: chart \"Rain\" (plot 127 px)\n\
             Free: cols 3–4, row 4; cols 1–4, rows 5–6"
        );
    }

    #[test]
    fn chart_area_is_limited() {
        let chart = r#"{"type":"chart","points":[1,2,3]}"#;
        let cards: Vec<Card> = (0..3).map(|_| card(&format!(r#"{{"rows":6,"widgets":[{chart}]}}"#))).collect();
        assert!(lay_out(&cards).unwrap_err().starts_with("charts: "));
        assert!(lay_out(&cards[..1]).is_ok());
    }

    #[test]
    fn the_clock_fills_its_card() {
        let clock = |json: &str| lay_out(&[card(json)]).unwrap().cards[0].widgets[0];
        let tall = clock(r#"{"span":4,"rows":6,"widgets":[{"type":"clock"}]}"#);
        let short = clock(r#"{"span":4,"rows":2,"widgets":[{"type":"clock","date":false}]}"#);
        assert!(tall.height > short.height && short.height >= clock_height(false));
        // Sharing a card with a chart, the two fill it between them and no more.
        let both = lay_out(&[card(r#"{"span":4,"rows":6,"widgets":[{"type":"clock"},{"type":"chart","points":[1,2]}]}"#)]).unwrap();
        let alone = lay_out(&[card(r#"{"span":4,"rows":6,"widgets":[{"type":"clock"}]}"#)]).unwrap();
        let (both, alone) = (&both.cards[0], &alone.cards[0]);
        // (Shared evenly, so up to a pixel is left over.)
        assert!(alone.used - both.used < 2, "{} {}", both.used, alone.used);
        assert!(both.widgets.iter().map(|w| w.height).sum::<u32>() < both.used);
        assert!(both.widgets[0].height > clock_height(true) && both.widgets[1].plot > Some(120));
    }
}
