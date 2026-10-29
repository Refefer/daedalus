//! Waveshare ESP32-S3-Touch-LCD-7C firmware (M0/S2: display, touch and Slint spike).

mod board;
mod ui;

use anyhow::Result;
use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::hal::task::thread::ThreadSpawnConfiguration;
use esp_idf_svc::sys;

use board::expander::Expander;
use board::i2c::I2cBus;
use board::lcd::Lcd;
use board::touch::Gt911;

fn main() -> Result<()> {
    sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();
    log::info!("w7c firmware {} starting", env!("CARGO_PKG_VERSION"));

    let bus = I2cBus::new(board::I2C_SDA, board::I2C_SCL)?;
    let mut expander = Expander::new(&bus)?;
    let touch = Gt911::new(&bus, &mut expander)?;
    cpu_probe("core 0, before the panel");
    let lcd = Lcd::new()?;
    std::thread::sleep(std::time::Duration::from_millis(100));
    cpu_probe("core 0, panel running");
    expander.set_backlight(80)?;

    // The UI renders on core 1: core 0 (where the panel was created) services the RGB driver's
    // bounce-buffer interrupt, which copies framebuffer lines out of PSRAM ~39 times a second.
    // The bus and expander stay alive in this frame while the UI thread runs.
    ThreadSpawnConfiguration { name: Some(c"ui"), pin_to_core: Some(Core::Core1), ..Default::default() }.set()?;
    let ui = std::thread::Builder::new().stack_size(32 * 1024).spawn(move || {
        cpu_probe("core 1, panel running");
        ui::run(lcd, touch)
    })?;
    ThreadSpawnConfiguration::default().set()?;
    match ui.join() {
        Ok(result) => result,
        Err(_) => anyhow::bail!("UI thread panicked"),
    }
}

/// S2 diagnostics: time an internal-RAM fill and an ALU loop.
fn cpu_probe(label: &str) {
    use std::hint::black_box;
    use std::time::Instant;
    let mut line = [0u16; board::LCD_WIDTH];
    let started = Instant::now();
    for v in 0..board::LCD_HEIGHT as u16 {
        line.fill(v);
        black_box(&mut line);
    }
    let fill = started.elapsed();
    let started = Instant::now();
    let mut x = black_box(1u32);
    for i in 0..1_000_000u32 {
        x = x.wrapping_mul(1_664_525).wrapping_add(i);
    }
    black_box(x);
    let alu = started.elapsed();
    log::warn!("cpu probe ({label}): 800x480 u16 fill {} us, 1M mul-add {} us", fill.as_micros(), alu.as_micros());
}
