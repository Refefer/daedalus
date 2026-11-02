//! The global allocator: the default `malloc` (small blocks in internal RAM, as configured),
//! except on tasks that opted into PSRAM with [`prefer_psram`].
//!
//! Internal RAM is scarce (about 68 KB free while everything runs), and `malloc` puts every
//! block of 1 KB or less there. The agent's conversation history, JSON and HTTP buffers are
//! mostly small blocks that don't need fast memory, so those tasks allocate from PSRAM.
//! Freeing works the same for both (ESP-IDF's `free` accepts either region).

use std::alloc::{GlobalAlloc, Layout, System};
use std::ffi::c_void;
use std::sync::atomic::{AtomicPtr, Ordering};

use esp_idf_svc::sys;

/// Tasks that allocate from PSRAM.
static PSRAM_TASKS: [AtomicPtr<c_void>; 16] = [const { AtomicPtr::new(std::ptr::null_mut()) }; 16];

/// How many tasks allocate from PSRAM, and how many could.
pub fn psram_tasks() -> (usize, usize) {
    let used = PSRAM_TASKS.iter().filter(|slot| !slot.load(Ordering::Relaxed).is_null()).count();
    (used, PSRAM_TASKS.len())
}

/// Makes the calling task's allocations come from PSRAM (falling back to internal RAM). Calling
/// it again from the same task changes nothing.
pub fn prefer_psram() {
    // SAFETY: plain query of the running task.
    let me = unsafe { sys::xTaskGetCurrentTaskHandle() } as *mut c_void;
    if PSRAM_TASKS.iter().any(|slot| slot.load(Ordering::Relaxed) == me) {
        return;
    }
    for slot in &PSRAM_TASKS {
        if slot.compare_exchange(std::ptr::null_mut(), me, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            return;
        }
    }
    log::warn!("no slot left to route this task's allocations to PSRAM");
}

/// Frees the slot of a task that has ended (or is about to), such as a stopped server's.
pub fn release_task(task: *mut c_void) {
    if task.is_null() {
        return;
    }
    for slot in &PSRAM_TASKS {
        if slot.compare_exchange(task, std::ptr::null_mut(), Ordering::AcqRel, Ordering::Acquire).is_ok() {
            return;
        }
    }
}

fn in_psram_task() -> bool {
    // SAFETY: plain query of the running task (allocation never happens in interrupts).
    let me = unsafe { sys::xTaskGetCurrentTaskHandle() } as *mut c_void;
    !me.is_null() && PSRAM_TASKS.iter().any(|slot| slot.load(Ordering::Relaxed) == me)
}

const PSRAM: u32 = sys::MALLOC_CAP_SPIRAM | sys::MALLOC_CAP_8BIT;
/// Alignment `heap_caps_malloc` guarantees.
const HEAP_ALIGN: usize = 4;

pub struct RoutingAlloc;

unsafe impl GlobalAlloc for RoutingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if in_psram_task() {
            // SAFETY: plain heap calls with a valid size and power-of-two alignment.
            let p = unsafe {
                if layout.align() <= HEAP_ALIGN {
                    sys::heap_caps_malloc(layout.size(), PSRAM)
                } else {
                    sys::heap_caps_aligned_alloc(layout.align(), layout.size(), PSRAM)
                }
            };
            if !p.is_null() {
                return p.cast();
            }
        }
        // SAFETY: forwarded unchanged.
        let p = unsafe { System.alloc(layout) };
        if p.is_null() {
            crate::logbook::keep_alloc_failure(layout.size());
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `free` (used by System) releases blocks from either heap region.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if in_psram_task() && layout.align() <= HEAP_ALIGN {
            // SAFETY: `ptr` came from this allocator with this layout.
            let p = unsafe { sys::heap_caps_realloc(ptr.cast(), new_size, PSRAM) };
            if !p.is_null() {
                return p.cast();
            }
        }
        // SAFETY: forwarded unchanged.
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if p.is_null() {
            crate::logbook::keep_alloc_failure(new_size);
        }
        p
    }
}
