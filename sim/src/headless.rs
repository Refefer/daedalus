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
        // A state, or a scene's JSON file (`scene:FILE`), shown as the assistant's.
        let name = match name.strip_prefix("scene:") {
            Some(file) => {
                let json = std::fs::read_to_string(file).with_context(|| format!("reading {file}"))?;
                let scene = voice_core::scene::Scene::parse(&json).map_err(|e| anyhow!("{file}: {e}"))?;
                app.handle(w7c_ui::UiEvent::Scene(Box::new(scene)));
                Path::new(file).file_stem().and_then(|s| s.to_str()).unwrap_or("scene")
            }
            None => {
                states::apply(&app, name)?;
                name
            }
        };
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

/// Slint's natural height for each widget (JSON) laid out in a card `span` columns wide.
pub fn natural_heights(cases: &[(String, u8)]) -> Result<Vec<f32>> {
    let mut heights = Vec::new();
    for (json, span) in cases {
        let widget: voice_core::scene::Widget = serde_json::from_str(json).with_context(|| json.clone())?;
        let probe = w7c_ui::WidgetProbe::new().map_err(platform)?;
        probe.set_probe_width(voice_core::scene::content_width(*span) as f32);
        probe.set_w(w7c_ui::probe_data(&widget, *span));
        probe.show().map_err(platform)?;
        heights.push(probe.get_natural());
        probe.hide().map_err(platform)?;
    }
    Ok(heights)
}

/// Slint's width for each (text, font size) on one line.
#[cfg(test)]
pub fn natural_widths(cases: &[(&str, f32)]) -> Result<Vec<f32>> {
    let mut widths = Vec::new();
    for (text, size) in cases {
        let probe = w7c_ui::TextProbe::new().map_err(platform)?;
        probe.set_text((*text).into());
        probe.set_large(match *size {
            14.0 => false,
            18.0 => true,
            _ => anyhow::bail!("the text probe has no {size}px"),
        });
        probe.show().map_err(platform)?;
        widths.push(probe.get_natural());
        probe.hide().map_err(platform)?;
    }
    Ok(widths)
}

/// Prints Slint's natural height for every guide example widget at spans 1, 2 and 4.
pub fn probe() -> Result<()> {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    window.set_size(PhysicalSize::new(WIDTH as u32, HEIGHT as u32));
    w7c_ui::slint::platform::set_platform(Box::new(Headless { window, now: Rc::new(Cell::new(Duration::ZERO)) }))
        .map_err(|e| anyhow!("setting the platform: {e:?}"))?;
    let mut cases = Vec::new();
    for doc in voice_core::scene::guide::WIDGETS {
        for example in doc.examples {
            for span in [1, 2, 4] {
                cases.push((example.to_string(), span));
            }
        }
    }
    let extra = std::env::var("W7C_PROBE").unwrap_or_default();
    for line in extra.lines().filter(|l| !l.trim().is_empty()) {
        for span in [1, 2, 4] {
            cases.push((line.to_string(), span));
        }
    }
    let heights = natural_heights(&cases)?;
    for ((json, span), h) in cases.iter().zip(heights) {
        println!("{h:6.1}  span {span}  {json}");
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
        widgets_are_as_tall_as_the_layout_says();
        text_is_as_wide_as_the_layout_says();
    }

    /// The scene layout's text widths (axis columns, x labels, legends, chips) against Slint's.
    fn text_is_as_wide_as_the_layout_says() {
        let cases: Vec<(&str, f32)> = [
            "0", "100", "-40°", "2.5%", " mm", "1200 kWh", "Week 1", "Living room", "WWW mmm", "iiil.,", "Mon", "6p",
            "Überhöhe", "Ça va – oui…",
        ]
        .into_iter()
        .flat_map(|t| [(t, 14.0), (t, 18.0)])
        .collect();
        let natural = super::natural_widths(&cases).unwrap();
        let mut wrong = Vec::new();
        for ((text, size), slint) in cases.iter().zip(natural) {
            let ours = voice_core::scene::text_width(text, *size);
            if ours != slint {
                wrong.push(format!("{text:?} at {size} px: layout {ours:.1}, Slint {slint}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// Widgets of these kinds wrap text, so the layout's estimate may run a line over.
    const WRAPPING: &[&str] = &["\"text\"", "\"table\"", "\"qr\""];

    /// Slint lays every guide example out at the height voice-core's scene layout gives it (text
    /// that wraps: no shorter, and at most a line taller).
    fn widgets_are_as_tall_as_the_layout_says() {
        let mut cases: Vec<(String, u8)> = Vec::new();
        let extra = [
            r#"{"type":"text","text":"A longer paragraph that wraps over several lines in a narrow card, to check the estimate.","size":"small"}"#,
            r#"{"type":"text","text":"Large headline that wraps","size":"large"}"#,
            r#"{"type":"stat","label":"Temperature","value":"21"}"#,
            r#"{"type":"list","items":[{"text":"One","detail":"first"},{"text":"Two","detail":"second"}],"checkable":true}"#,
            r#"{"type":"table","columns":[{"label":"Trial"},{"label":"Region — Landmark"},{"label":"Boss inside"}],"rows":[["Trial of Fervor","Skydrowned Pulpit, Pandora — near the north cliffs, past the broken bridge","Hag of Fervor"]]}"#,
            r#"{"type":"chart","points":[1,3,2]}"#,
            r#"{"type":"chart","series":[{"name":"A","points":[1,2]},{"name":"B","points":[2,1]}],"height":"large"}"#,
            r#"{"type":"chart","series":[{"name":"Living room","points":[1,2]},{"name":"Kitchen","points":[2,1]},{"name":"Bedroom","points":[3,2]},{"name":"Office","points":[2,3]},{"name":"Outside","points":[0,1]}]}"#,
            r#"{"type":"countdown","seconds":60}"#,
            r#"{"type":"qr","payload":"https://example.com"}"#,
            r#"{"type":"toggle","label":"A long toggle label that has to wrap onto a second line","on":true}"#,
            r#"{"type":"tiles","tiles":[{"label":"Kitchen","value":"21°"},{"label":"Office","value":"19°"}]}"#,
            r#"{"type":"gauge","value":3}"#,
            r#"{"type":"chips","chips":["one","two","three","four","five","six","seven","eight"]}"#,
            r#"{"type":"divider"}"#,
            r#"{"type":"clock"}"#,
        ];
        let examples = voice_core::scene::guide::WIDGETS.iter().flat_map(|d| d.examples.iter().copied()).chain(extra);
        for example in examples {
            for span in [1, 2, 4] {
                cases.push((example.to_owned(), span));
            }
        }
        let natural = super::natural_heights(&cases).unwrap();
        let mut wrong = Vec::new();
        for ((json, span), slint) in cases.iter().zip(natural) {
            let widget: voice_core::scene::Widget = serde_json::from_str(json).unwrap();
            let ours = voice_core::scene::layout::preferred_height(&widget, *span) as f32;
            let wraps = WRAPPING.iter().any(|k| json.contains(&format!("\"type\":{k}")));
            let ok = if wraps { ours >= slint && ours - slint <= 24.0 } else { ours == slint };
            if !ok {
                wrong.push(format!("span {span}: layout {ours}, Slint {slint}: {json}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }
}
