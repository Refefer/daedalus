//! Waveshare ESP32-S3-Touch-LCD-7C firmware: a local voice assistant.

mod agent;
mod alloc;
mod audio;
mod board;
mod capture;
mod chatlog;
mod checker;
mod clock;
mod certificates;
mod confirm;
#[cfg(feature = "dev-console")]
mod console;
mod lists;
mod logbook;
mod live;
mod mcp;
mod net;
mod oauth;
mod reminders;
mod settings;
mod task;
mod timers;
mod views;
mod ui;
mod usage;
mod web;
mod web_fetch;
mod web_search;

#[global_allocator]
static ALLOCATOR: alloc::RoutingAlloc = alloc::RoutingAlloc;

use anyhow::Result;
use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use esp_idf_svc::sys;
use w7c_ui::UiHandle;

use board::battery::Battery;
use board::codec::Codec;
use board::expander::Expander;
use board::i2c::I2cBus;
use board::lcd::Lcd;
use board::sdcard::{self, SdCard};
use board::touch::Gt911;

/// Logs free internal RAM (total and largest block) at an init step.
pub fn internal_ram(step: &str) {
    // SAFETY: plain heap queries.
    let (free, min, largest) = unsafe {
        (
            sys::heap_caps_get_free_size(sys::MALLOC_CAP_INTERNAL),
            sys::heap_caps_get_minimum_free_size(sys::MALLOC_CAP_INTERNAL),
            sys::heap_caps_get_largest_free_block(sys::MALLOC_CAP_INTERNAL),
        )
    };
    // SAFETY: plain heap queries.
    let (psram, psram_min, psram_largest) = unsafe {
        (
            sys::heap_caps_get_free_size(sys::MALLOC_CAP_SPIRAM),
            sys::heap_caps_get_minimum_free_size(sys::MALLOC_CAP_SPIRAM),
            sys::heap_caps_get_largest_free_block(sys::MALLOC_CAP_SPIRAM),
        )
    };
    log::info!(
        "internal RAM after {step}: {} KB free (min {} KB), largest block {} KB | PSRAM {} KB free (min {} KB), largest {} KB | {}/{} tasks on PSRAM",
        free / 1024,
        min / 1024,
        largest / 1024,
        psram / 1024,
        psram_min / 1024,
        psram_largest / 1024,
        alloc::psram_tasks().0,
        alloc::psram_tasks().1
    );
}

fn main() -> Result<()> {
    sys::link_patches();
    logbook::init();
    log::info!("w7c firmware {} starting", env!("CARGO_PKG_VERSION"));

    let peripherals = Peripherals::take()?;
    // Reading the stored settings nests deeply (serde); main's 8 KB internal stack overflowed
    // into the interrupt table once the settings grew, so it runs on a roomy PSRAM stack.
    let partition = EspDefaultNvsPartition::take()?;
    let (opened, store) = std::sync::mpsc::channel();
    task::spawn(c"settings", Core::Core0, 5, task::Stack::Psram(32 * 1024), move || {
        opened.send(settings::Store::open(partition)).ok();
    })?;
    let store = store.recv().map_err(|_| anyhow::anyhow!("the settings thread stopped"))??;
    let settings = settings::current();
    clock::set_time_zone(&settings.time.tz);
    let bus = I2cBus::new(board::I2C_SDA, board::I2C_SCL)?;
    let mut expander = Expander::new(&bus)?;
    internal_ram("start");
    let network = net::Network::init(peripherals.modem, EspSystemEventLoop::take()?)?;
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
            Some(card)
        }
        Err(e) => {
            log::warn!("SD card: {e:#}");
            None
        }
    };
    let touch = Gt911::new(&bus, &mut expander)?;
    let battery = Battery::new(&bus);
    internal_ram("touch + SD");
    let lcd = Lcd::new()?;
    internal_ram("panel");
    let audio = match Codec::new(&bus, settings.audio.volume.get()).and_then(|codec| {
        internal_ram("codec");
        audio::start(codec)
    }) {
        Ok(audio) => Some(audio),
        Err(e) => {
            log::error!("audio unavailable: {e:#}");
            None
        }
    };
    if let Some(audio) = &audio {
        timers::start(audio.player().clone())?;
        agent::start(audio.clone())?;
    }
    lists::load();
    views::load();
    usage::load();
    reminders::start(audio.as_ref().map(|a| a.player().clone()))?;
    if let Err(e) = live::start(audio.as_ref().map(|a| a.player().clone())) {
        log::warn!("live programs: {e:#}");
    }
    #[cfg(feature = "dev-console")]
    console::start()?;
    internal_ram("audio threads");
    network.start(UiHandle)?;

    // The UI renders on core 1: core 0 (where the panel was created) services the RGB driver's
    // bounce-buffer interrupt, which copies framebuffer lines out of PSRAM ~39 times a second.
    // The I2C bus stays alive in this frame while the UI thread runs.
    task::spawn(c"ui", Core::Core1, 5, task::Stack::Internal(24 * 1024), move || {
        // Slint's item trees and models are many small blocks: in internal RAM, one card of
        // widgets cost ~14 KB. Rendering's hot buffers are statics, so PSRAM is fine here.
        alloc::prefer_psram();
        if let Err(e) = ui::run(lcd, touch, expander, battery, audio, settings) {
            log::error!("UI stopped: {e:#}");
        }
    })?;
    // The main task has an internal-RAM stack, which flash writes need: it stores settings.
    store.run()
}
