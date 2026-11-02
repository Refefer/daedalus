//! A Slint `Platform` for the 7C: the software renderer draws into the panel's three PSRAM
//! framebuffers (see `board::lcd` and `damage`), and GT911 reports become pointer events.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::ops::Range;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use w7c_ui::slint::platform::software_renderer::{
    LineBufferProvider, MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel,
};
use w7c_ui::slint::platform::{EventLoopProxy, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use w7c_ui::slint::{self, EventLoopError, LogicalPosition, PhysicalSize, PlatformError};
use w7c_ui::{Speaker, UiEvent};

use crate::board::lcd::{Lcd, REFRESH_PERIOD};

use super::damage::{Copier, Rect};
use super::line_copy::{LineCopier, Shift};
use crate::board::touch::{Gt911, Point};
use crate::board::{LCD_HEIGHT, LCD_WIDTH};

use super::AppSlot;
use super::bench::Bench;

/// How the software renderer writes into the PSRAM framebuffer. (Rendering straight into the
/// framebuffer was measured too: slower than either, since every overdrawn pixel is a PSRAM write.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderMode {
    /// Render each line into an internal-RAM buffer, then copy it into the framebuffer.
    Lines,
    /// As `Lines`, with the copies done by a thread on core 0 while the next lines render.
    LinesOffloaded,
}

/// Renders a line into internal RAM (the UI thread's stack), then copies it to the framebuffer.
struct StagedLines<'a> {
    framebuffer: &'a mut [Rgb565Pixel],
    line: [Rgb565Pixel; LCD_WIDTH],
}

impl LineBufferProvider for StagedLines<'_> {
    type TargetPixel = Rgb565Pixel;

    fn process_line(&mut self, line: usize, range: Range<usize>, render_fn: impl FnOnce(&mut [Rgb565Pixel])) {
        let staged = &mut self.line[range.clone()];
        render_fn(staged);
        let start = line * LCD_WIDTH;
        self.framebuffer[start + range.start..start + range.end].copy_from_slice(staged);
    }
}

/// A frame that took less than this paces itself to the panel (see `run_event_loop`).
const PACE_BELOW: Duration = REFRESH_PERIOD.saturating_sub(Duration::from_millis(3));

/// Longest the loop sleeps when idle; also the touch polling interval.
const IDLE_POLL: Duration = Duration::from_millis(10);

/// The last frame drawn: render and catch-up copy times (µs) and the pixels redrawn, for
/// `/api/status` (layout cost, readable without the serial port).
static LAST_RENDER_US: AtomicU32 = AtomicU32::new(0);
static LAST_COPY_US: AtomicU32 = AtomicU32::new(0);
static LAST_DIRTY_PX: AtomicU32 = AtomicU32::new(0);
/// Lines of the last frame taken from the frame before (scrolling), not rendered.
static LAST_SHIFTED: AtomicU32 = AtomicU32::new(0);
/// Frames drawn since start, and their render time (ms): differences time a scripted scroll.
static FRAMES: AtomicU32 = AtomicU32::new(0);
static RENDER_MS_TOTAL: AtomicU32 = AtomicU32::new(0);

/// (render µs, copy µs, pixels, lines shifted) of the last frame, and (frames, render ms) since
/// start.
pub fn last_frame() -> ((u32, u32, u32, u32), (u32, u32)) {
    (
        (
            LAST_RENDER_US.load(Ordering::Relaxed),
            LAST_COPY_US.load(Ordering::Relaxed),
            LAST_DIRTY_PX.load(Ordering::Relaxed),
            LAST_SHIFTED.load(Ordering::Relaxed),
        ),
        (FRAMES.load(Ordering::Relaxed), RENDER_MS_TOTAL.load(Ordering::Relaxed)),
    )
}

/// Counters the UI thread reads to show and log performance.
#[derive(Default)]
pub struct Stats {
    pub frames: u32,
    pub render_time: Duration,
    /// Catching the target buffer up with the two frames it missed.
    pub copy_time: Duration,
    /// Waiting for a framebuffer the panel no longer reads.
    pub wait_time: Duration,
    /// From reading a touch report to the first frame presented after it.
    pub last_touch_latency: Option<Duration>,
    pub touch_errors: u32,
    /// Pointer events dispatched: pressed, moved, released.
    pub pointer: [u32; 3],
}

struct Devices {
    lcd: Lcd,
    touch: Gt911,
}

/// Work other threads hand to the UI thread (`slint::invoke_from_event_loop`).
type Jobs = Arc<Mutex<VecDeque<Box<dyn FnOnce() + Send>>>>;

struct Proxy(Jobs);

impl EventLoopProxy for Proxy {
    fn quit_event_loop(&self) -> Result<(), EventLoopError> {
        Ok(())
    }

    fn invoke_from_event_loop(&self, job: Box<dyn FnOnce() + Send>) -> Result<(), EventLoopError> {
        self.0.lock().map_err(|_| EventLoopError::EventLoopTerminated)?.push_back(job);
        Ok(())
    }
}

pub struct EspPlatform {
    window: Rc<MinimalSoftwareWindow>,
    app: AppSlot,
    jobs: Jobs,
    devices: RefCell<Devices>,
    stats: Rc<RefCell<Stats>>,
    start: Instant,
}

impl EspPlatform {
    pub fn new(lcd: Lcd, touch: Gt911, stats: Rc<RefCell<Stats>>, app: AppSlot) -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        window.set_size(PhysicalSize::new(LCD_WIDTH as u32, LCD_HEIGHT as u32));
        Self {
            window,
            app,
            jobs: Jobs::default(),
            devices: RefCell::new(Devices { lcd, touch }),
            stats,
            start: Instant::now(),
        }
    }

    /// Runs what other threads queued, without holding the lock while running it.
    fn run_jobs(&self) {
        let jobs: Vec<_> = match self.jobs.lock() {
            Ok(mut queue) => queue.drain(..).collect(),
            Err(_) => return,
        };
        for job in jobs {
            job();
        }
    }

    /// Whether a new touch should reach the UI (`false`: it only woke the screen).
    fn touch_allowed(&self) -> bool {
        self.app.borrow().upgrade().is_none_or(|app| app.touch())
    }

    /// Fills the transcript and opens it, for the scroll benchmark.
    fn prepare_bench(&self) {
        let Some(app) = self.app.borrow().upgrade() else { return };
        for i in 0..100 {
            let speaker = if i % 2 == 0 { Speaker::User } else { Speaker::Assistant };
            let text = format!("Line {i}: the quick brown fox jumps over the lazy dog, then naps in the sun.");
            app.handle(UiEvent::Said { speaker, text });
        }
        app.window().set_transcript_open(true);
    }
}

fn position(point: Point) -> LogicalPosition {
    LogicalPosition::new(
        f32::from(point.x.min(LCD_WIDTH as u16 - 1)),
        f32::from(point.y.min(LCD_HEIGHT as u16 - 1)),
    )
}

impl Platform for EspPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.start.elapsed()
    }

    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        Some(Box::new(Proxy(self.jobs.clone())))
    }

    fn run_event_loop(&self) -> Result<(), PlatformError> {
        let mut devices = self.devices.borrow_mut();
        let mut touching: Option<LogicalPosition> = None;
        let mut touch_seen: Option<Instant> = None;
        let full = Rect { x: 0, y: 0, w: LCD_WIDTH, h: LCD_HEIGHT };
        // What the last two frames redrew (newest first); the buffers start out undefined.
        let mut history: [Vec<Rect>; 2] = [vec![full], vec![full]];
        let mut copier = Copier::default();
        // How long the previous frame took to produce. Quick frames wait for the panel to show
        // the previous one before starting (otherwise they outrun the 39 Hz panel and are thrown
        // away unseen); slow frames run free, since waiting would halve their rate.
        let mut last_frame_work = Duration::ZERO;
        let line_copier = LineCopier::start().map_err(|e| PlatformError::Other(format!("line copier: {e:#}")))?;
        let mut mode = RenderMode::LinesOffloaded;
        // `--features scroll-bench`: scripted drags at boot, comparing render modes.
        use crate::audio::{STAGE_AEC, STAGE_VAD, set_stages};
        let mut bench = cfg!(feature = "scroll-bench").then(|| {
            Bench::new(&[
                (RenderMode::LinesOffloaded, "WakeNet only", || set_stages(0)),
                (RenderMode::Lines, "WakeNet only", || set_stages(0)),
                (RenderMode::LinesOffloaded, "AFE full", || set_stages(STAGE_VAD | STAGE_AEC)),
            ])
        });
        // A touch that woke the screen is swallowed until it is released.
        let mut swallowing = false;
        // Scrolling the canvas copies the lines the previous frame already showed, moved by the
        // scroll distance, and renders only the lines scrolled into view. Anything that changed
        // inside the canvas meanwhile (a pressed card, a countdown, an easing fling's sub-pixel
        // positions) is then out of date, so once the canvas comes to rest it is drawn in full.
        let mut last_view: Option<w7c_ui::CanvasView> = None;
        let mut redraw_at_rest = false;

        loop {
            self.run_jobs();
            super::snapshot::serve(&mut devices.lcd);
            slint::platform::update_timers_and_animations();

            if let Some(b) = &mut bench {
                if let Some(event) = b.next(&mut mode, &|| self.prepare_bench()) {
                    self.window.dispatch_event_with_result(event)?;
                }
                if b.done() {
                    bench = None;
                }
            }

            let polled = super::remote::next().map_or_else(|| devices.touch.poll(), |report| Ok(Some(report)));
            match polled {
                Ok(None) => {}
                Ok(Some(report)) => {
                    let event = match (report.map(position), touching) {
                        (Some(p), None) => {
                            Some(WindowEvent::PointerPressed { position: p, button: PointerEventButton::Left })
                        }
                        (Some(p), Some(last)) if p != last => Some(WindowEvent::PointerMoved { position: p }),
                        (None, Some(last)) => {
                            Some(WindowEvent::PointerReleased { position: last, button: PointerEventButton::Left })
                        }
                        _ => None,
                    };
                    let event = match event {
                        Some(WindowEvent::PointerPressed { .. }) if !self.touch_allowed() => {
                            swallowing = true;
                            None
                        }
                        Some(WindowEvent::PointerReleased { .. }) if swallowing => {
                            swallowing = false;
                            None
                        }
                        _ if swallowing => None,
                        event => event,
                    };
                    if let Some(event) = event {
                        let kind = match event {
                            WindowEvent::PointerPressed { .. } => 0,
                            WindowEvent::PointerMoved { .. } => 1,
                            _ => 2,
                        };
                        self.stats.borrow_mut().pointer[kind] += 1;
                        log::debug!("touch {kind} {:?}", report);
                        let released = matches!(event, WindowEvent::PointerReleased { .. });
                        self.window.dispatch_event_with_result(event)?;
                        if released {
                            self.window.dispatch_event_with_result(WindowEvent::PointerExited)?;
                        }
                        touch_seen.get_or_insert_with(Instant::now);
                    }
                    touching = report.map(position);
                }
                Err(e) => {
                    let mut stats = self.stats.borrow_mut();
                    if stats.touch_errors == 0 {
                        log::warn!("touch read failed: {e:#}");
                    }
                    stats.touch_errors += 1;
                }
            }

            let mut rendered = false;
            self.window.draw_if_needed(|renderer| {
                let lcd = &mut devices.lcd;
                let waited = Instant::now();
                if last_frame_work < PACE_BELOW {
                    lcd.wait_until_shown();
                }
                let target = lcd.acquire();
                let started = Instant::now();
                let view = self.app.borrow().upgrade().and_then(|app| app.canvas_view());
                let shift_by = match (last_view, view) {
                    (Some(was), Some(now))
                        if (was.top, was.height, was.generation) == (now.top, now.height, now.generation)
                            && was.scroll != now.scroll =>
                    {
                        Some(now.scroll.round() as isize - was.scroll.round() as isize)
                    }
                    _ => None,
                };
                last_view = view;
                let shown = lcd.shown();
                let (buffer, previous) = lcd.pixels_pair(target, shown);
                // SAFETY: Rgb565Pixel is #[repr(transparent)] over u16.
                let pixels = unsafe {
                    std::slice::from_raw_parts_mut(buffer.as_mut_ptr().cast::<Rgb565Pixel>(), buffer.len())
                };
                let mut shifted = 0;
                let region = match mode {
                    RenderMode::Lines => {
                        let lines = StagedLines { framebuffer: pixels, line: [Rgb565Pixel(0); LCD_WIDTH] };
                        renderer.render_by_line(lines)
                    }
                    RenderMode::LinesOffloaded => {
                        let shift = view.zip(shift_by).map(|(v, by)| Shift { previous, lines: v.top..v.top + v.height, by });
                        let mut frame = line_copier.frame(pixels, shift);
                        let region = renderer.render_by_line(&mut frame);
                        shifted = frame.shifted();
                        region
                    }
                };
                redraw_at_rest |= shifted > 0;
                let rendered_at = Instant::now();
                let redrawn: Vec<Rect> = region
                    .iter()
                    .map(|(origin, size)| Rect {
                        x: origin.x.max(0) as usize,
                        y: origin.y.max(0) as usize,
                        w: size.width as usize,
                        h: size.height as usize,
                    })
                    .collect();
                let dirty_px: u32 = redrawn.iter().map(|r| (r.w * r.h) as u32).sum();
                // Nothing changed (a property set to what it already looked like, such as a quiet
                // mic level): the panel already shows this frame. Presenting the target anyway
                // would show a different buffer, flickering wherever the buffers differ. The
                // target stays free and keeps its frame, so `history` still describes it.
                if dirty_px == 0 && shifted == 0 {
                    return;
                }

                // Bring the rest of the target up to date from the newest frame.
                let missed: Vec<Rect> = history.iter().flatten().copied().collect();
                let (dst, src) = lcd.pixels_pair(target, lcd.shown());
                copier.copy_except(dst, src, LCD_WIDTH, &missed, &redrawn);
                let copied_at = Instant::now();

                if let Err(e) = lcd.present(target) {
                    log::error!("present failed: {e:#}");
                }
                last_frame_work = started.elapsed();
                LAST_RENDER_US.store((rendered_at - started).as_micros() as u32, Ordering::Relaxed);
                LAST_COPY_US.store((copied_at - rendered_at).as_micros() as u32, Ordering::Relaxed);
                LAST_DIRTY_PX.store(dirty_px, Ordering::Relaxed);
                LAST_SHIFTED.store(shifted as u32, Ordering::Relaxed);
                FRAMES.fetch_add(1, Ordering::Relaxed);
                RENDER_MS_TOTAL.fetch_add((rendered_at - started).as_millis() as u32, Ordering::Relaxed);
                history = [redrawn, std::mem::take(&mut history[0])];

                let mut stats = self.stats.borrow_mut();
                stats.wait_time += started - waited;
                stats.render_time += rendered_at - started;
                stats.copy_time += copied_at - rendered_at;
                if let Some(b) = &mut bench {
                    b.frame(copied_at - started, dirty_px);
                }
                rendered = true;
            });

            if rendered {
                let mut stats = self.stats.borrow_mut();
                stats.frames += 1;
                if let Some(seen) = touch_seen.take() {
                    stats.last_touch_latency = Some(seen.elapsed());
                }
            } else if redraw_at_rest && !self.window.has_active_animations() {
                redraw_at_rest = false;
                self.window.request_redraw();
            } else if !self.window.has_active_animations() {
                let wait = slint::platform::duration_until_next_timer_update().map_or(IDLE_POLL, |d| d.min(IDLE_POLL));
                std::thread::sleep(wait.max(Duration::from_millis(1)));
            }
        }
    }
}
