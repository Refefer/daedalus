//! Touches played from the web page (`POST /api/touch`), for checking a layout and timing scrolls
//! without standing at the device: each queued report stands in for one touch-controller poll.

use std::collections::VecDeque;
use std::sync::Mutex;

use crate::board::touch::Point;
use crate::board::{LCD_HEIGHT, LCD_WIDTH};

/// Queued reports: `Some` is a finger at a point, `None` lifts it.
static QUEUE: Mutex<VecDeque<Option<Point>>> = Mutex::new(VecDeque::new());
const MAX_STEPS: usize = 600;

fn point(x: u16, y: u16) -> Point {
    Point { x: x.min(LCD_WIDTH as u16 - 1), y: y.min(LCD_HEIGHT as u16 - 1) }
}

/// A tap at (x, y).
pub fn tap(x: u16, y: u16) {
    let mut queue = QUEUE.lock().expect("touch queue lock");
    queue.extend([Some(point(x, y)), Some(point(x, y)), None]);
}

/// A drag from one point to another in `steps` moves (one per UI loop turn, so about one per
/// frame), then a lift.
pub fn drag(from: (u16, u16), to: (u16, u16), steps: usize) {
    let steps = steps.clamp(1, MAX_STEPS);
    let mut queue = QUEUE.lock().expect("touch queue lock");
    for i in 0..=steps {
        let at = |a: u16, b: u16| (i32::from(a) + (i32::from(b) - i32::from(a)) * i as i32 / steps as i32) as u16;
        queue.push_back(Some(point(at(from.0, to.0), at(from.1, to.1))));
    }
    queue.push_back(None);
}

/// Whether everything queued has been played.
#[cfg(feature = "perf")]
pub fn played() -> bool {
    QUEUE.lock().is_ok_and(|q| q.is_empty())
}

/// The next played report, if any (called by the UI loop instead of polling the controller).
pub(super) fn next() -> Option<Option<Point>> {
    QUEUE.lock().ok()?.pop_front()
}
