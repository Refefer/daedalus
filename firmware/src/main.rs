//! Waveshare ESP32-S3-Touch-LCD-7C firmware: a local voice assistant.

// Reading the cycle counter (`perf.rs`).
#![cfg_attr(feature = "perf", feature(asm_experimental_arch))]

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
mod health;
mod lists;
mod logbook;
mod live;
mod mcp;
mod net;
mod oauth;
#[cfg(feature = "perf")]
mod perf;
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
    // Not PSRAM's largest block: finding it walks thousands of blocks with interrupts off, which
    // the panel's can't wait for (`board::lcd`). Internal RAM has few.
    let (psram, psram_min) = unsafe {
        (
            sys::heap_caps_get_free_size(sys::MALLOC_CAP_SPIRAM),
            sys::heap_caps_get_minimum_free_size(sys::MALLOC_CAP_SPIRAM),
        )
    };
    log::info!(
        "internal RAM after {step}: {} KB free (min {} KB), largest block {} KB | PSRAM {} KB free (min {} KB) | {}/{} tasks on PSRAM",
        free / 1024,
        min / 1024,
        largest / 1024,
        psram / 1024,
        psram_min / 1024,
        alloc::psram_tasks().0,
        alloc::psram_tasks().1
    );
}

/// Blocks up to this size stay in internal RAM once everything has started.
const SMALLEST_BLOCKS: usize = 64;

fn main() -> Result<()> {
    sys::link_patches();
    logbook::init();
    log::info!("w7c firmware {} starting", env!("CARGO_PKG_VERSION"));

    // What this task sets up lives as long as the device runs, in many small blocks: 78 KB of
    // internal RAM. Audio and the drivers place their own buffers.
    alloc::prefer_psram();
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
    if let Err(e) = chatlog::init() {
        log::warn!("chat log: {e:#}");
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
    // The drivers and the speech front end have what they need. From here on, C code's small
    // blocks (`malloc` puts those up to 1 KB in internal RAM) go to PSRAM too, but for the
    // smallest.
    // SAFETY: sets a limit that later calls to `malloc` read.
    unsafe { sys::heap_caps_malloc_extmem_enable(SMALLEST_BLOCKS) };
    network.start(UiHandle)?;
    health::start()?;
    #[cfg(feature = "perf")]
    perf::start()?;

    // The UI renders on core 1, where the panel's interrupts are too (`Lcd::new`): core 0 is for
    // the speech front end, which falls behind when it has to share.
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
