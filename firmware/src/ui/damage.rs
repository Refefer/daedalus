//! Damage bookkeeping for triple buffering. Slint (in `ReusedBuffer` mode) redraws only what
//! changed since the previous frame, but the buffer it draws into holds the frame from three
//! presents ago. The difference is whatever the two frames in between changed, so that is copied
//! over from the newest buffer — minus what was just redrawn anyway, which while scrolling is
//! nearly all of it.

/// A pixel rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

impl Rect {
    fn rows(&self) -> std::ops::Range<usize> {
        self.y..self.y + self.h
    }

    fn span(&self) -> (usize, usize) {
        (self.x, self.x + self.w)
    }
}

/// Reused scratch space, so copying allocates nothing per row.
#[derive(Default)]
pub struct Copier {
    include: Vec<(usize, usize)>,
    exclude: Vec<(usize, usize)>,
}

/// Sorts spans and merges overlapping or touching ones.
fn merge(spans: &mut Vec<(usize, usize)>) {
    spans.sort_unstable();
    let mut out = 0;
    for i in 0..spans.len() {
        let (a, b) = spans[i];
        if out > 0 && a <= spans[out - 1].1 {
            spans[out - 1].1 = spans[out - 1].1.max(b);
        } else {
            spans[out] = (a, b);
            out += 1;
        }
    }
    spans.truncate(out);
}

impl Copier {
    /// Copies the pixels inside `include` but outside `exclude` from `src` to `dst` (row-major
    /// buffers `stride` pixels wide). Returns the number of pixels copied.
    pub fn copy_except(
        &mut self,
        dst: &mut [u16],
        src: &[u16],
        stride: usize,
        include: &[Rect],
        exclude: &[Rect],
    ) -> usize {
        let Some(top) = include.iter().map(|r| r.y).min() else { return 0 };
        let bottom = include.iter().map(|r| r.y + r.h).max().unwrap_or(top);
        let mut copied = 0;
        for y in top..bottom {
            self.include.clear();
            self.include.extend(include.iter().filter(|r| r.rows().contains(&y)).map(Rect::span));
            if self.include.is_empty() {
                continue;
            }
            merge(&mut self.include);
            self.exclude.clear();
            self.exclude.extend(exclude.iter().filter(|r| r.rows().contains(&y)).map(Rect::span));
            merge(&mut self.exclude);

            let row = y * stride;
            for &(a, b) in &self.include {
                // Walk the (sorted, disjoint) excluded spans, copying the gaps between them.
                let mut x = a;
                for &(ea, eb) in &self.exclude {
                    if eb <= x || ea >= b {
                        continue;
                    }
                    if ea > x {
                        dst[row + x..row + ea].copy_from_slice(&src[row + x..row + ea]);
                        copied += ea - x;
                    }
                    x = x.max(eb);
                }
                if x < b {
                    dst[row + x..row + b].copy_from_slice(&src[row + x..row + b]);
                    copied += b - x;
                }
            }
        }
        copied
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 8;

    fn run(include: &[Rect], exclude: &[Rect]) -> (Vec<u16>, usize) {
        let src: Vec<u16> = (1..=(W * W) as u16).collect();
        let mut dst = vec![0u16; W * W];
        let n = Copier::default().copy_except(&mut dst, &src, W, include, exclude);
        (dst, n)
    }

    fn r(x: usize, y: usize, w: usize, h: usize) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn copies_include_minus_exclude() {
        let (dst, n) = run(&[r(0, 0, 8, 2)], &[r(2, 0, 3, 1)]);
        assert_eq!(n, 16 - 3);
        assert_eq!(&dst[0..8], &[1, 2, 0, 0, 0, 6, 7, 8]);
        assert_eq!(&dst[8..16], &[9, 10, 11, 12, 13, 14, 15, 16]);
        assert!(dst[16..].iter().all(|&p| p == 0));
    }

    #[test]
    fn overlapping_includes_copy_once() {
        let (_, n) = run(&[r(0, 0, 5, 1), r(3, 0, 5, 1)], &[]);
        assert_eq!(n, 8);
    }

    #[test]
    fn fully_excluded_copies_nothing() {
        let (dst, n) = run(&[r(1, 1, 3, 3)], &[r(0, 0, 8, 8)]);
        assert_eq!(n, 0);
        assert!(dst.iter().all(|&p| p == 0));
    }
}
