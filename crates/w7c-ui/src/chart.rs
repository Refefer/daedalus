//! Line charts as alpha masks (Slint tints them with the theme colour). Drawn here rather than
//! with Slint's `Path`, whose no-std build is broken in Slint 1.18.1 (`f32::rem_euclid`).

use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

/// Stroke width in pixels.
const STROKE: f32 = 3.0;

/// Draws `points` as an anti-aliased polyline filling `width` × `height` (minimum at the bottom).
pub fn line(points: &[f32], width: u32, height: u32) -> Image {
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
    let pixels = buffer.make_mut_slice();
    pixels.fill(Rgba8Pixel { r: 255, g: 255, b: 255, a: 0 });
    let coords = coordinates(points, width as f32, height as f32);
    for pair in coords.windows(2) {
        segment(pixels, width, height, pair[0], pair[1]);
    }
    Image::from_rgba8(buffer)
}

/// Pixel coordinates for each point, leaving room for the stroke at the edges.
fn coordinates(points: &[f32], width: f32, height: f32) -> Vec<(f32, f32)> {
    let (lo, hi) = points.iter().fold((f32::MAX, f32::MIN), |(lo, hi), &p| (lo.min(p), hi.max(p)));
    let range = hi - lo;
    let margin = STROKE;
    let last = (points.len().max(2) - 1) as f32;
    points
        .iter()
        .enumerate()
        .map(|(i, &p)| {
            let x = margin + i as f32 / last * (width - 2.0 * margin);
            let y = if range > 0.0 {
                height - margin - (p - lo) / range * (height - 2.0 * margin)
            } else {
                height / 2.0
            };
            (x, y)
        })
        .collect()
}

/// Adds a round-capped segment: each pixel's coverage from its distance to the segment.
fn segment(pixels: &mut [Rgba8Pixel], width: u32, height: u32, a: (f32, f32), b: (f32, f32)) {
    let reach = STROKE / 2.0 + 1.0;
    let x0 = (a.0.min(b.0) - reach).floor().max(0.0) as u32;
    let x1 = (a.0.max(b.0) + reach).ceil().min(width as f32 - 1.0) as u32;
    let y0 = (a.1.min(b.1) - reach).floor().max(0.0) as u32;
    let y1 = (a.1.max(b.1) + reach).ceil().min(height as f32 - 1.0) as u32;
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let length2 = (dx * dx + dy * dy).max(f32::EPSILON);
    for y in y0..=y1 {
        for x in x0..=x1 {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let t = (((px - a.0) * dx + (py - a.1) * dy) / length2).clamp(0.0, 1.0);
            let (cx, cy) = (a.0 + t * dx - px, a.1 + t * dy - py);
            let distance = (cx * cx + cy * cy).sqrt();
            let coverage = (STROKE / 2.0 + 0.5 - distance).clamp(0.0, 1.0);
            let pixel = &mut pixels[(y * width + x) as usize];
            pixel.a = pixel.a.max((coverage * 255.0) as u8);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_the_box_with_margins() {
        let c = coordinates(&[1.0, 3.0, 2.0], 100.0, 50.0);
        assert_eq!(c[0], (3.0, 47.0));
        assert_eq!(c[1], (50.0, 3.0));
        assert_eq!(c[2], (97.0, 25.0));
        assert_eq!(coordinates(&[5.0, 5.0], 100.0, 50.0)[1].1, 25.0);
    }

    #[test]
    fn draws_on_the_line_only() {
        let (w, h) = (20u32, 10u32);
        let mut pixels = vec![Rgba8Pixel { r: 255, g: 255, b: 255, a: 0 }; (w * h) as usize];
        segment(&mut pixels, w, h, (2.0, 5.0), (18.0, 5.0));
        assert_eq!(pixels[(5 * w + 10) as usize].a, 255);
        assert_eq!(pixels[10].a, 0, "top row");
    }
}
