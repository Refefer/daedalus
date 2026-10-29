//! Spawning std threads with FreeRTOS placement: core, priority, and where the stack lives.

use anyhow::Result;
use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::hal::task::thread::{MallocCap, ThreadSpawnConfiguration};
use esp_idf_svc::sys;

/// Where a thread's stack is allocated.
#[derive(Clone, Copy, Debug)]
pub enum Stack {
    /// Internal RAM: for compute-heavy threads and anything that must run while flash is written.
    Internal(usize),
    /// PSRAM: slower, and the thread must not run while the flash cache is off. For light threads.
    Psram(usize),
}

pub fn spawn(
    name: &'static std::ffi::CStr,
    core: Core,
    priority: u8,
    stack: Stack,
    f: impl FnOnce() + Send + 'static,
) -> Result<std::thread::JoinHandle<()>> {
    let (size, caps) = match stack {
        Stack::Internal(size) => (size, MallocCap::Internal | MallocCap::Cap8bit),
        Stack::Psram(size) => (size, MallocCap::Spiram | MallocCap::Cap8bit),
    };
    ThreadSpawnConfiguration {
        name: Some(name),
        priority,
        pin_to_core: Some(core),
        stack_size: size,
        stack_alloc_caps: caps,
        ..Default::default()
    }
    .set()?;
    let spawned = std::thread::Builder::new().stack_size(size).spawn(f);
    ThreadSpawnConfiguration::default().set()?;
    Ok(spawned?)
}

/// Unused stack of the calling thread, in bytes.
pub fn stack_left() -> u32 {
    // SAFETY: queries the calling task.
    unsafe { sys::uxTaskGetStackHighWaterMark(std::ptr::null_mut()) }
}
