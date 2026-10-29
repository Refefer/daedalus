//! A Slint `Platform` for the 7C: the software renderer draws straight into the panel's PSRAM
//! framebuffers (swapped on vsync), and GT911 reports become pointer events.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use std::ops::Range;

use slint::platform::software_renderer::{LineBufferProvider, MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel};
use slint::platform::{Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{LogicalPosition, PhysicalSize, PlatformError};

use crate::board::lcd::Lcd;
use crate::board::touch::{Gt911, Point};
use crate::board::{LCD_HEIGHT, LCD_WIDTH};

use super::bench::Bench;

/// How the software renderer writes into the PSRAM framebuffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderMode {
    /// Render directly into the framebuffer.
    Framebuffer,
    /// Render each line into an internal-RAM buffer, then copy it into the framebuffer.
    Lines,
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

/// Longest the loop sleeps when idle; also the touch polling interval.
const IDLE_POLL: Duration = Duration::from_millis(10);

/// Counters the UI thread reads to show and log performance.
#[derive(Default)]
pub struct Stats {
    pub frames: u32,
    pub render_time: Duration,
    pub present_time: Duration,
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

/// Lets the benchmark change the test screen; set once the UI exists.
pub type VariantHook = Rc<RefCell<Option<Box<dyn Fn(i32)>>>>;

pub struct EspPlatform {
    window: Rc<MinimalSoftwareWindow>,
    variant_hook: VariantHook,
    devices: RefCell<Devices>,
    stats: Rc<RefCell<Stats>>,
    start: Instant,
}

impl EspPlatform {
    pub fn new(lcd: Lcd, touch: Gt911, stats: Rc<RefCell<Stats>>, variant_hook: VariantHook) -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::SwappedBuffers);
        window.set_size(PhysicalSize::new(LCD_WIDTH as u32, LCD_HEIGHT as u32));
        Self { window, variant_hook, devices: RefCell::new(Devices { lcd, touch }), stats, start: Instant::now() }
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

    fn run_event_loop(&self) -> Result<(), PlatformError> {
        let mut devices = self.devices.borrow_mut();
        let mut touching: Option<LogicalPosition> = None;
        let mut touch_seen: Option<Instant> = None;
        psram_write_probe(&mut devices.lcd);
        let mut mode = RenderMode::Framebuffer;
        let mut bench = Some(Bench::new(&[
            (RenderMode::Framebuffer, 0),
            (RenderMode::Lines, 0),
            (RenderMode::Lines, 1),
            (RenderMode::Lines, 2),
            (RenderMode::Lines, 3),
        ]));
        let set_variant = |v: i32| {
            if let Some(hook) = self.variant_hook.borrow().as_ref() {
                hook(v);
            }
        };

        loop {
            slint::platform::update_timers_and_animations();

            if let Some(b) = &mut bench {
                if let Some(event) = b.next(&mut mode, &set_variant) {
                    self.window.dispatch_event_with_result(event)?;
                }
                if b.done() {
                    bench = None;
                }
            }

            match devices.touch.poll() {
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
                let started = Instant::now();
                let buffer = devices.lcd.back_buffer();
                // SAFETY: Rgb565Pixel is #[repr(transparent)] over u16.
                let pixels = unsafe {
                    std::slice::from_raw_parts_mut(buffer.as_mut_ptr().cast::<Rgb565Pixel>(), buffer.len())
                };
                let region = match mode {
                    RenderMode::Framebuffer => renderer.render(pixels, LCD_WIDTH),
                    RenderMode::Lines => {
                        let lines = StagedLines { framebuffer: pixels, line: [Rgb565Pixel(0); LCD_WIDTH] };
                        renderer.render_by_line(lines)
                    }
                };
                let dirty_px: u32 = region.iter().map(|(_, size)| size.width * size.height).sum();
                let took = started.elapsed();
                self.stats.borrow_mut().render_time += took;
                if let Some(b) = &mut bench {
                    b.frame(took, dirty_px);
                }
                rendered = true;
            });

            if rendered {
                let started = Instant::now();
                if let Err(e) = devices.lcd.present() {
                    log::error!("present failed: {e:#}");
                }
                let mut stats = self.stats.borrow_mut();
                stats.present_time += started.elapsed();
                stats.frames += 1;
                if let Some(seen) = touch_seen.take() {
                    stats.last_touch_latency = Some(seen.elapsed());
                }
            } else if !self.window.has_active_animations() {
                let wait = slint::platform::duration_until_next_timer_update().map_or(IDLE_POLL, |d| d.min(IDLE_POLL));
                std::thread::sleep(wait.max(Duration::from_millis(1)));
            }
        }
    }
}

/// Times copying a full frame, line by line from internal RAM, into the (hidden) back buffer
/// while the panel is scanning out: the PSRAM write bandwidth left for rendering.
fn psram_write_probe(lcd: &mut Lcd) {
    let line = [0u16; LCD_WIDTH];
    let buffer = lcd.back_buffer();
    let started = Instant::now();
    for rows in buffer.chunks_exact_mut(LCD_WIDTH) {
        rows.copy_from_slice(&line);
    }
    let elapsed = started.elapsed();
    let bytes = (LCD_WIDTH * LCD_HEIGHT * 2) as f32;
    log::info!(
        "PSRAM write probe: full frame in {:.1} ms ({:.1} MB/s)",
        elapsed.as_secs_f32() * 1000.0,
        bytes / elapsed.as_secs_f32() / 1e6
    );
    let mut fill = [0u16; LCD_WIDTH];
    let addr = fill.as_ptr() as usize;
    // ESP32-S3 internal data RAM is 0x3FC88000..0x3FD00000; PSRAM is mapped at 0x3C000000+.
    let internal = (0x3FC8_8000..0x3FD0_0000).contains(&addr);
    log::info!("UI stack at 0x{addr:08x} (internal: {internal})");
    let started = Instant::now();
    for v in 0..LCD_HEIGHT as u16 {
        fill.fill(v);
        std::hint::black_box(&mut fill);
    }
    log::info!("internal RAM fill probe: frame-sized in {:.1} ms", started.elapsed().as_secs_f32() * 1000.0);
}
