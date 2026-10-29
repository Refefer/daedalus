//! Waveshare ESP32-S3-Touch-LCD-7C firmware (M0/S1: toolchain spike).

use std::thread;
use std::time::Duration;

use esp_idf_svc::sys;

fn free(caps: u32) -> usize {
    // SAFETY: plain query of the heap allocator.
    unsafe { sys::heap_caps_get_free_size(caps) }
}

fn main() {
    sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();

    log::info!("w7c firmware {} starting", env!("CARGO_PKG_VERSION"));
    loop {
        log::info!(
            "free heap: internal {} KB, PSRAM {} KB",
            free(sys::MALLOC_CAP_INTERNAL) / 1024,
            free(sys::MALLOC_CAP_SPIRAM) / 1024
        );
        thread::sleep(Duration::from_secs(5));
    }
}
