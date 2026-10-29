//! Waveshare ESP32-S3-Touch-LCD-7C firmware (M0/S2: display, touch and Slint spike).

mod board;
mod ui;

use anyhow::Result;
use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::hal::task::thread::ThreadSpawnConfiguration;
use esp_idf_svc::sys;

use board::expander::Expander;
use board::i2c::I2cBus;
use board::lcd::Lcd;
use board::sdcard::{self, SdCard};
use board::touch::Gt911;

fn main() -> Result<()> {
    sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();
    log::info!("w7c firmware {} starting", env!("CARGO_PKG_VERSION"));

    let peripherals = Peripherals::take()?;
    let bus = I2cBus::new(board::I2C_SDA, board::I2C_SCL)?;
    let mut expander = Expander::new(&bus)?;
    let pins = peripherals.pins;
    let _sdcard = match SdCard::mount(peripherals.spi2, pins.gpio12, pins.gpio11, pins.gpio13, &mut expander) {
        Ok((card, info)) => {
            log::info!(
                "SD card: {} {:.1} GB at {} kHz, mounted at {}",
                info.name,
                info.capacity_bytes as f64 / 1e9,
                info.speed_khz,
                sdcard::MOUNT_POINT
            );
            match std::fs::read_dir(sdcard::MOUNT_POINT) {
                Ok(entries) => {
                    let names: Vec<String> =
                        entries.flatten().take(10).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
                    log::info!("SD card root: {names:?}");
                }
                Err(e) => log::warn!("SD card present but its filesystem can't be read: {e}"),
            }
            Some(card)
        }
        Err(e) => {
            log::warn!("SD card: {e:#}");
            None
        }
    };
    let touch = Gt911::new(&bus, &mut expander)?;
    let lcd = Lcd::new()?;
    expander.set_backlight(80)?;

    // The UI renders on core 1: core 0 (where the panel was created) services the RGB driver's
    // bounce-buffer interrupt, which copies framebuffer lines out of PSRAM ~39 times a second.
    // The bus and expander stay alive in this frame while the UI thread runs.
    ThreadSpawnConfiguration { name: Some(c"ui"), pin_to_core: Some(Core::Core1), ..Default::default() }.set()?;
    let ui = std::thread::Builder::new().stack_size(32 * 1024).spawn(move || ui::run(lcd, touch))?;
    ThreadSpawnConfiguration::default().set()?;
    match ui.join() {
        Ok(result) => result,
        Err(_) => anyhow::bail!("UI thread panicked"),
    }
}
