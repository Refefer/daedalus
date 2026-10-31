//! Renders states without a window: a Slint platform with a software window and a clock we
//! advance by hand, so animations finish and timers fire before each capture.

use std::cell::Cell;
use std::fs::File;
use std::io::BufWriter;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use w7c_ui::App;
use w7c_ui::slint::platform::software_renderer::{
    LineBufferProvider, MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel,
};
use w7c_ui::slint::platform::{Platform, WindowAdapter};
use w7c_ui::slint::{ComponentHandle, PhysicalSize, PlatformError};

use crate::backend::FakeBackend;
use crate::states;

const WIDTH: usize = 800;
const HEIGHT: usize = 480;

struct Headless {
    window: Rc<MinimalSoftwareWindow>,
    now: Rc<Cell<Duration>>,
}

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.now.get()
    }
}

pub fn screenshots(dir: &Path, names: &[&str]) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    window.set_size(PhysicalSize::new(WIDTH as u32, HEIGHT as u32));
    let now = Rc::new(Cell::new(Duration::ZERO));
    w7c_ui::slint::platform::set_platform(Box::new(Headless { window: window.clone(), now: now.clone() }))
        .map_err(|e| anyhow!("setting the platform: {e:?}"))?;

    for name in names {
        let backend = Rc::new(FakeBackend::fixed(states::SCREENSHOT_TIME));
        let app = App::new(backend.clone(), states::settings(), states::home()).map_err(platform)?;
        backend.attach(&app);
        app.window().show().map_err(platform)?;
        states::apply(&app, name)?;
        // Let animations finish and scripted timers fire.
        for _ in 0..20 {
            now.set(now.get() + Duration::from_millis(100));
            w7c_ui::slint::platform::update_timers_and_animations();
        }
        let mut pixels = vec![Rgb565Pixel(0); WIDTH * HEIGHT];
        window.request_redraw();
        window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, WIDTH);
        });
        let path = dir.join(format!("{name}.png"));
        write_png(&path, &pixels)?;
        println!("{}", path.display());
        app.window().hide().map_err(platform)?;
    }
    Ok(())
}

/// Draws a scene (JSON, shown as a live home screen) `frames` times, whole, line by line as the
/// device does, and prints the time per frame: a quick way to compare what layouts cost to draw
/// (host times are much shorter than the device's, but follow the same code).
pub fn bench(file: &Path, frames: u32) -> Result<()> {
    struct Lines<'a>(&'a mut [Rgb565Pixel]);
    impl LineBufferProvider for Lines<'_> {
        type TargetPixel = Rgb565Pixel;
        fn process_line(&mut self, line: usize, range: std::ops::Range<usize>, render_fn: impl FnOnce(&mut [Rgb565Pixel])) {
            render_fn(&mut self.0[line * WIDTH + range.start..line * WIDTH + range.end]);
        }
    }
    let json = std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
    let scene = voice_core::scene::Scene::parse(&json).map_err(|e| anyhow!("{e}"))?;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    window.set_size(PhysicalSize::new(WIDTH as u32, HEIGHT as u32));
    w7c_ui::slint::platform::set_platform(Box::new(Headless { window: window.clone(), now: Rc::new(Cell::new(Duration::ZERO)) }))
        .map_err(|e| anyhow!("setting the platform: {e:?}"))?;
    let backend = Rc::new(FakeBackend::fixed(states::SCREENSHOT_TIME));
    let app = App::new(backend.clone(), states::settings(), states::home()).map_err(platform)?;
    backend.attach(&app);
    app.window().show().map_err(platform)?;
    app.handle(w7c_ui::UiEvent::LiveScene { id: "bench".into(), placement: voice_core::live::Placement::Home, scene: Box::new(scene) });
    let mut pixels = vec![Rgb565Pixel(0); WIDTH * HEIGHT];
    // The first frame lays the scene out; the rest only draw it, like scrolling.
    let mut times = Vec::new();
    for _ in 0..=frames {
        window.request_redraw();
        let started = std::time::Instant::now();
        window.draw_if_needed(|renderer| {
            renderer.render_by_line(Lines(&mut pixels));
        });
        times.push(started.elapsed());
    }
    let drawn = &times[1..];
    let mean = drawn.iter().sum::<Duration>() / drawn.len().max(1) as u32;
    println!("{}: first frame {:.2} ms, then {:.3} ms a frame", file.display(), times[0].as_secs_f64() * 1e3, mean.as_secs_f64() * 1e3);
    Ok(())
}

/// `PlatformError` has no `std::error::Error` impl in Slint's no-std configuration.
fn platform(e: PlatformError) -> anyhow::Error {
    anyhow!("Slint: {e}")
}

fn write_png(path: &Path, pixels: &[Rgb565Pixel]) -> Result<()> {
    let file = File::create(path).with_context(|| format!("creating {}", path.display()))?;
    let mut encoder = png::Encoder::new(BufWriter::new(file), WIDTH as u32, HEIGHT as u32);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    let rgb: Vec<u8> = pixels
        .iter()
        .flat_map(|p| {
            let v = p.0;
            let (r, g, b) = ((v >> 11) & 0x1f, (v >> 5) & 0x3f, v & 0x1f);
            [((r << 3) | (r >> 2)) as u8, ((g << 2) | (g >> 4)) as u8, ((b << 3) | (b >> 2)) as u8]
        })
        .collect();
    writer.write_image_data(&rgb)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    /// Every named state renders (Slint's platform is per process, hence one test).
    #[test]
    fn every_state_renders() {
        let dir = std::env::temp_dir().join(format!("w7c-sim-test-{}", std::process::id()));
        let names: Vec<&str> = crate::states::ALL.iter().map(|(name, _)| *name).collect();
        super::screenshots(&dir, &names).unwrap();
        for name in names {
            let png = dir.join(format!("{name}.png"));
            assert!(std::fs::metadata(&png).unwrap().len() > 1000, "{name}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
