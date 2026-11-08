//! Charts, sparklines and gauges as RGBA images, drawn here rather than with Slint's `Path`,
//! whose no-std build is broken in Slint 1.18.1 (`f32::rem_euclid`). The layout (axis range,
//! where each point and label goes) comes from `voice_core::scene::Chart::geometry`; the text
//! around the plot is Slint's, placed at the same positions.

use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use voice_core::scene::{Chart, ChartStyle, Geometry, Resolved, Tone};

/// Line width in pixels.
const STROKE: f32 = 3.0;
/// The fill under an area chart's line.
const AREA_ALPHA: f32 = 0.22;
/// Point markers when values are written.
const MARKER: f32 = 3.5;
/// Series colours when the agent gives none.
const SERIES_TONES: [Tone; 5] = [Tone::Accent, Tone::Info, Tone::Warn, Tone::Danger, Tone::Good];

/// The theme's colours as RGB, for drawing into images (read from `Theme` when a scene is
/// built, so a theme change re-renders the scene).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    /// In `Tone::ALL` order.
    pub tones: [[u8; 3]; 6],
    /// Grid lines.
    pub line: [u8; 3],
    /// A gauge's empty track.
    pub track: [u8; 3],
}

impl Palette {
    pub fn rgb(&self, color: Resolved) -> [u8; 3] {
        match color {
            Resolved::Tone(tone) => self.tones[Tone::ALL.iter().position(|&t| t == tone).unwrap_or(0)],
            Resolved::Rgb(rgb) => rgb,
        }
    }

    /// Series `i`'s colour: its own, or the next default tone.
    pub fn series(&self, i: usize, color: Option<Resolved>) -> [u8; 3] {
        self.rgb(color.unwrap_or(Resolved::Tone(SERIES_TONES[i % SERIES_TONES.len()])))
    }
}

impl Default for Palette {
    /// The dark theme.
    fn default() -> Self {
        Self {
            tones: [[0x5f, 0xc9, 0xbf], [0x7f, 0xd1, 0x8b], [0xf2, 0xc1, 0x4e], [0xff, 0x7a, 0x6e], [0x6a, 0xa8, 0xff], [0x8e, 0x98, 0xa8]],
            line: [0x2b, 0x33, 0x40],
            track: [0x22, 0x29, 0x35],
        }
    }
}

/// A plot's largest image: a taller one is cut into strips of rows. After a day running, PSRAM
/// may have no single block as big as a full-width plot (about 500 KB), and Slint aborts when
/// an image can't be allocated.
const STRIP_BYTES: u32 = 64 * 1024;

/// An RGBA canvas with straight alpha, painted with "over" compositing: one image, or strips of
/// `rows` rows from the top down.
struct Canvas {
    width: u32,
    height: u32,
    rows: u32,
    strips: Vec<SharedPixelBuffer<Rgba8Pixel>>,
}

impl Canvas {
    /// A canvas that is one image.
    fn new(width: u32, height: u32) -> Self {
        Self::striped(width, height, height.max(1))
    }

    /// A canvas in strips of `rows` rows (the last one shorter).
    fn striped(width: u32, height: u32, rows: u32) -> Self {
        let (width, height, rows) = (width.max(1), height.max(1), rows.max(1));
        let strips = (0..height)
            .step_by(rows as usize)
            .map(|top| {
                let mut pixels = SharedPixelBuffer::<Rgba8Pixel>::new(width, rows.min(height - top));
                pixels.make_mut_slice().fill(Rgba8Pixel { r: 0, g: 0, b: 0, a: 0 });
                pixels
            })
            .collect();
        Self { width, height, rows, strips }
    }

    /// The pixel at (x, y), which must be on the canvas.
    fn pixel(&mut self, x: i32, y: i32) -> &mut Rgba8Pixel {
        let (x, y) = (x as u32, y as u32);
        &mut self.strips[(y / self.rows) as usize].make_mut_slice()[((y % self.rows) * self.width + x) as usize]
    }

    /// Paints `rgb` at `alpha` (0..1) over the pixel at (x, y).
    fn paint(&mut self, x: i32, y: i32, rgb: [u8; 3], alpha: f32) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 || alpha <= 0.0 {
            return;
        }
        let pixel = self.pixel(x, y);
        let a = alpha.min(1.0);
        let below = f32::from(pixel.a) / 255.0;
        let out = a + below * (1.0 - a);
        let mix = |src: u8, dst: u8| ((f32::from(src) * a + f32::from(dst) * below * (1.0 - a)) / out).round() as u8;
        *pixel = Rgba8Pixel { r: mix(rgb[0], pixel.r), g: mix(rgb[1], pixel.g), b: mix(rgb[2], pixel.b), a: (out * 255.0).round() as u8 };
    }

    /// A horizontal line one pixel high.
    fn hline(&mut self, y: f32, rgb: [u8; 3]) {
        let y = y.round() as i32;
        for x in 0..self.width as i32 {
            self.paint(x, y, rgb, 1.0);
        }
    }

    /// A round-capped segment: each pixel's coverage from its distance to the segment.
    fn segment(&mut self, a: (f32, f32), b: (f32, f32), width: f32, rgb: [u8; 3]) {
        let reach = width / 2.0 + 1.0;
        let x0 = (a.0.min(b.0) - reach).floor() as i32;
        let x1 = (a.0.max(b.0) + reach).ceil() as i32;
        let y0 = (a.1.min(b.1) - reach).floor() as i32;
        let y1 = (a.1.max(b.1) + reach).ceil() as i32;
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let length2 = (dx * dx + dy * dy).max(f32::EPSILON);
        for y in y0.max(0)..=y1.min(self.height as i32 - 1) {
            for x in x0.max(0)..=x1.min(self.width as i32 - 1) {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let t = (((px - a.0) * dx + (py - a.1) * dy) / length2).clamp(0.0, 1.0);
                let (cx, cy) = (a.0 + t * dx - px, a.1 + t * dy - py);
                let coverage = (width / 2.0 + 0.5 - (cx * cx + cy * cy).sqrt()).clamp(0.0, 1.0);
                if coverage > 0.0 {
                    self.paint_max(x, y, rgb, coverage);
                }
            }
        }
    }

    /// Like `paint`, but a stroke's overlapping segments don't darken their joints.
    fn paint_max(&mut self, x: i32, y: i32, rgb: [u8; 3], alpha: f32) {
        let pixel = *self.pixel(x, y);
        let target = (alpha * 255.0) as u8;
        if pixel.a >= target && pixel.r == rgb[0] && pixel.g == rgb[1] && pixel.b == rgb[2] {
            return;
        }
        if pixel.r == rgb[0] && pixel.g == rgb[1] && pixel.b == rgb[2] {
            self.pixel(x, y).a = pixel.a.max(target);
        } else {
            self.paint(x, y, rgb, alpha);
        }
    }

    fn disc(&mut self, centre: (f32, f32), radius: f32, rgb: [u8; 3]) {
        self.segment(centre, centre, radius * 2.0, rgb);
    }

    /// A filled rectangle with its corners on the `rounded` side rounded (top for bars going
    /// up, bottom for bars going down).
    fn bar(&mut self, left: f32, top: f32, width: f32, bottom: f32, rgb: [u8; 3], rounded_top: bool) {
        let radius = (width / 2.0).min(3.0);
        for y in top.floor() as i32..bottom.ceil() as i32 {
            for x in left.floor() as i32..(left + width).ceil() as i32 {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let horizontal = (px - left).min(left + width - px).clamp(0.0, 1.0);
                let vertical = (py - top).min(bottom - py).clamp(0.0, 1.0);
                let mut coverage = horizontal.min(vertical);
                let corner_y = if rounded_top { top + radius } else { bottom - radius };
                let in_corner_band = if rounded_top { py < corner_y } else { py > corner_y };
                if in_corner_band {
                    let cx = if px < left + radius { left + radius } else if px > left + width - radius { left + width - radius } else { px };
                    let d = ((px - cx).powi(2) + (py - corner_y).powi(2)).sqrt();
                    coverage = coverage.min((radius + 0.5 - d).clamp(0.0, 1.0));
                }
                self.paint(x, y, rgb, coverage);
            }
        }
    }

    /// The strips as images, top first.
    fn images(self) -> Vec<Image> {
        self.strips.into_iter().map(Image::from_rgba8).collect()
    }

    /// The canvas as one image (made with [`Canvas::new`]).
    fn image(self) -> Image {
        self.images().pop().unwrap_or_default()
    }
}

/// The plot of `chart` laid out as `geometry`, in `colors` (one per series): strips of
/// [`plot_rows`] rows, top first.
pub fn plot(chart: &Chart, geometry: &Geometry, colors: &[[u8; 3]], palette: &Palette) -> Vec<Image> {
    plot_in(chart, geometry, colors, palette, plot_rows(geometry.plot_width))
}

fn plot_in(chart: &Chart, geometry: &Geometry, colors: &[[u8; 3]], palette: &Palette, rows: u32) -> Vec<Image> {
    let mut canvas = Canvas::striped(geometry.plot_width, geometry.height, rows);
    if chart.grid {
        for (y, _) in &geometry.ticks {
            canvas.hline(*y, palette.line);
        }
    }
    let zero = geometry.y(0.0_f32.clamp(geometry.min, geometry.max));
    match chart.style {
        ChartStyle::Bars => {
            if geometry.min < 0.0 {
                canvas.hline(zero, palette.tones[5]);
            }
            for (s, series) in chart.series.iter().enumerate() {
                for (i, &p) in series.points.iter().enumerate() {
                    let (left, width) = geometry.bar(i, s, chart.series.len());
                    let y = geometry.y(p);
                    let (top, bottom, up) = if y <= zero { (y, zero, true) } else { (zero, y, false) };
                    canvas.bar(left + 0.5, top, (width - 1.0).max(1.0), bottom.max(top + 1.0), colors[s], up);
                }
            }
        }
        ChartStyle::Line | ChartStyle::Area => {
            for (s, series) in chart.series.iter().enumerate() {
                let points: Vec<(f32, f32)> = geometry.xs.iter().zip(&series.points).map(|(&x, &p)| (x, geometry.y(p))).collect();
                if chart.style == ChartStyle::Area {
                    fill_under(&mut canvas, &points, geometry.height as f32 - 1.0, colors[s]);
                }
                for pair in points.windows(2) {
                    canvas.segment(pair[0], pair[1], STROKE, colors[s]);
                }
                if chart.values {
                    for &point in &points {
                        canvas.disc(point, MARKER, colors[s]);
                    }
                }
            }
        }
    }
    canvas.images()
}

/// Rows in each strip of a plot `width` pixels wide.
pub fn plot_rows(width: u32) -> u32 {
    (STRIP_BYTES / (width.max(1) * 4)).max(1)
}

/// Fills between the polyline `points` and `bottom`, column by column.
fn fill_under(canvas: &mut Canvas, points: &[(f32, f32)], bottom: f32, rgb: [u8; 3]) {
    let segments = points.len().saturating_sub(1);
    for (i, pair) in points.windows(2).enumerate() {
        let ((x0, y0), (x1, y1)) = (pair[0], pair[1]);
        // Each column once: segments share their end column with the next one's start.
        let end = if i + 1 == segments { x1.round() as i32 + 1 } else { x1.round() as i32 };
        for x in x0.round() as i32..end {
            let t = ((x as f32 + 0.5 - x0) / (x1 - x0)).clamp(0.0, 1.0);
            let top = y0 + (y1 - y0) * t;
            for y in top.ceil() as i32..=bottom as i32 {
                canvas.paint(x, y, rgb, AREA_ALPHA);
            }
        }
    }
}

/// A small trend line filling `width` × `height`, scaled to its own range.
pub fn sparkline(points: &[f32], width: u32, height: u32, rgb: [u8; 3]) -> Image {
    let mut canvas = Canvas::new(width, height);
    let (lo, hi) = points.iter().fold((f32::MAX, f32::MIN), |(lo, hi), &p| (lo.min(p), hi.max(p)));
    let margin = STROKE;
    let last = (points.len().max(2) - 1) as f32;
    let coords: Vec<(f32, f32)> = points
        .iter()
        .enumerate()
        .map(|(i, &p)| {
            let x = margin + i as f32 / last * (width as f32 - 2.0 * margin);
            let y = if hi > lo { height as f32 - margin - (p - lo) / (hi - lo) * (height as f32 - 2.0 * margin) } else { height as f32 / 2.0 };
            (x, y)
        })
        .collect();
    for pair in coords.windows(2) {
        canvas.segment(pair[0], pair[1], 2.0, rgb);
    }
    canvas.image()
}

/// The sweep of a gauge's ring, from the bottom left round to the bottom right.
const GAUGE_SWEEP: f32 = 270.0;
const GAUGE_THICKNESS: f32 = 12.0;

/// A `size`-pixel ring, filled `fraction` (0..1) of the way round in `rgb` over the track.
pub fn gauge(fraction: f32, size: u32, rgb: [u8; 3], track: [u8; 3]) -> Image {
    let mut canvas = Canvas::new(size, size);
    let centre = size as f32 / 2.0;
    let outer = centre - 1.0;
    let inner = outer - GAUGE_THICKNESS;
    let filled = fraction.clamp(0.0, 1.0) * GAUGE_SWEEP;
    for y in 0..size as i32 {
        for x in 0..size as i32 {
            let (dx, dy) = (x as f32 + 0.5 - centre, y as f32 + 0.5 - centre);
            let r = (dx * dx + dy * dy).sqrt();
            let radial = (r - inner + 0.5).min(outer - r + 0.5).clamp(0.0, 1.0);
            if radial <= 0.0 {
                continue;
            }
            // Degrees clockwise from the start at the bottom left (135° from +x in screen space).
            let angle = (dy.atan2(dx).to_degrees() - 135.0).rem_euclid(360.0);
            if angle > GAUGE_SWEEP {
                continue;
            }
            let colour = if angle <= filled { rgb } else { track };
            canvas.paint(x, y, colour, radial);
        }
    }
    canvas.image()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The plot's strips as one picture.
    fn joined(strips: &[Image]) -> SharedPixelBuffer<Rgba8Pixel> {
        let buffers: Vec<_> = strips.iter().map(|s| s.to_rgba8().unwrap()).collect();
        let height = buffers.iter().map(|b| b.height()).sum();
        let mut whole = SharedPixelBuffer::<Rgba8Pixel>::new(buffers[0].width(), height);
        let mut at = 0;
        for b in &buffers {
            whole.make_mut_slice()[at..at + b.as_slice().len()].copy_from_slice(b.as_slice());
            at += b.as_slice().len();
        }
        whole
    }

    fn alpha(strips: &[Image], x: u32, y: u32) -> u8 {
        let buffer = joined(strips);
        buffer.as_slice()[(y * buffer.width() + x) as usize].a
    }

    #[test]
    fn bars_fill_their_slots_from_zero() {
        let chart: Chart = serde_json::from_str(r#"{"style":"bars","points":[0,10],"grid":false}"#).unwrap();
        let g = chart.geometry(300);
        let image = plot(&chart, &g, &[[255, 0, 0]], &Palette::default());
        let (left, width) = g.bar(1, 0, 1);
        let mid = (left + width / 2.0) as u32;
        assert_eq!(alpha(&image, mid, (g.y(5.0)) as u32), 255, "inside the tall bar");
        assert_eq!(alpha(&image, mid, 1), 0, "above it");
        let (left0, w0) = g.bar(0, 0, 1);
        assert_eq!(alpha(&image, (left0 + w0 / 2.0) as u32, g.y(5.0) as u32), 0, "the zero bar is empty");
    }

    #[test]
    fn grid_lines_sit_on_the_ticks() {
        let chart: Chart = serde_json::from_str(r#"{"points":[0,100],"style":"line"}"#).unwrap();
        let g = chart.geometry(300);
        let image = plot(&chart, &g, &[[255, 0, 0]], &Palette::default());
        let (y, _) = &g.ticks[1];
        assert_eq!(alpha(&image, g.plot_width - 2, y.round() as u32), 255);
    }

    #[test]
    fn a_wide_plot_is_cut_into_small_strips_that_make_the_same_picture() {
        let chart: Chart =
            serde_json::from_str(r#"{"style":"area","series":[{"points":[3,9,4,12,7]},{"points":[1,2,8,3,5]}],"values":true}"#).unwrap();
        let g = chart.geometry_sized(voice_core::scene::content_width(4), 240);
        let colors = [[255, 0, 0], [0, 0, 255]];
        let strips = plot(&chart, &g, &colors, &Palette::default());
        assert!(strips.len() > 1);
        for s in &strips {
            assert!(s.size().width * s.size().height * 4 <= STRIP_BYTES, "{:?}", s.size());
        }
        let whole = plot_in(&chart, &g, &colors, &Palette::default(), g.height);
        assert_eq!(whole.len(), 1);
        assert_eq!(joined(&strips).as_slice(), joined(&whole).as_slice());
    }

    #[test]
    fn a_gauge_fills_from_the_bottom_left() {
        let image = gauge(0.5, 100, [255, 0, 0], [0, 0, 255]);
        let buffer = image.to_rgba8().unwrap();
        let at = |x: u32, y: u32| buffer.as_slice()[(y * 100 + x) as usize];
        // Half of 270°: the top centre is the end of the filled part's sweep (135° + 135°).
        let left = at(8, 50);
        assert!(left.a > 200 && left.r == 255, "left of the ring is filled");
        let right = at(92, 50);
        assert!(right.a > 200 && right.b == 255, "right is track");
        assert_eq!(at(50, 95).a, 0, "the gap at the bottom");
        assert_eq!(at(50, 50).a, 0, "the hole");
    }
}
