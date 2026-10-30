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
use w7c_ui::slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel};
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
