//! The global allocator: the default `malloc` (small blocks in internal RAM, as configured),
//! except on tasks that opted into PSRAM with [`prefer_psram`].
//!
//! Internal RAM is scarce (about 68 KB free while everything runs), and `malloc` puts every
//! block of 1 KB or less there. The agent's conversation history, JSON and HTTP buffers are
//! mostly small blocks that don't need fast memory, so those tasks allocate from PSRAM.
//! Freeing works the same for both (ESP-IDF's `free` accepts either region).
//!
//! It also counts what Rust holds ([`report`], `GET /api/memory`): the live bytes, by allocation
//! size and by task (each task's allocations less its frees, so memory handed to another task
//! shows as the giver's plus and the taker's minus; one that only grows holds on to something).
//! The rest of the heap in use is C's (the speech models, QuickJS, TLS, lwIP, Slint's renderer).

use std::alloc::{GlobalAlloc, Layout, System};
use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, AtomicPtr, AtomicU8, AtomicUsize, Ordering};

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

/// Tasks counted separately; the rest add up as "other".
const COUNTED_TASKS: usize = 28;
const NAME_LEN: usize = 16;
static COUNTED: [AtomicPtr<c_void>; COUNTED_TASKS] = [const { AtomicPtr::new(std::ptr::null_mut()) }; COUNTED_TASKS];
static NAMES: [[AtomicU8; NAME_LEN]; COUNTED_TASKS] = [const { [const { AtomicU8::new(0) }; NAME_LEN] }; COUNTED_TASKS];
/// Each counted task's allocations less its frees, in bytes.
static NET: [AtomicIsize; COUNTED_TASKS] = [const { AtomicIsize::new(0) }; COUNTED_TASKS];
static OTHER_NET: AtomicIsize = AtomicIsize::new(0);
/// Live allocations by size: bucket `b` holds sizes below 2^(b+4) (16 B, 32 B, …, 4 MB and up).
const BUCKETS: usize = 19;
static LIVE_COUNT: [AtomicIsize; BUCKETS] = [const { AtomicIsize::new(0) }; BUCKETS];
static LIVE_BYTES: [AtomicIsize; BUCKETS] = [const { AtomicIsize::new(0) }; BUCKETS];
static LIVE_TOTAL: AtomicUsize = AtomicUsize::new(0);

fn bucket(size: usize) -> usize {
    ((usize::BITS - (size >> 4).leading_zeros()) as usize).min(BUCKETS - 1)
}

/// The calling task's counter (claimed on its first allocation).
fn task_net() -> &'static AtomicIsize {
    // SAFETY: plain query of the running task.
    let me = unsafe { sys::xTaskGetCurrentTaskHandle() } as *mut c_void;
    if me.is_null() {
        return &OTHER_NET;
    }
    for (i, slot) in COUNTED.iter().enumerate() {
        let task = slot.load(Ordering::Acquire);
        if task == me {
            return &NET[i];
        }
        if task.is_null() && slot.compare_exchange(std::ptr::null_mut(), me, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            // SAFETY: the running task's own name, NUL-terminated in its control block.
            let name = unsafe { std::ffi::CStr::from_ptr(sys::pcTaskGetName(std::ptr::null_mut())) }.to_bytes();
            for (byte, c) in NAMES[i].iter().zip(name.iter().chain(std::iter::repeat(&0))) {
                byte.store(*c, Ordering::Relaxed);
            }
            return &NET[i];
        }
    }
    &OTHER_NET
}

fn counted(size: usize, live: isize) {
    let b = bucket(size);
    LIVE_COUNT[b].fetch_add(live.signum(), Ordering::Relaxed);
    LIVE_BYTES[b].fetch_add(live, Ordering::Relaxed);
    if live >= 0 {
        LIVE_TOTAL.fetch_add(size, Ordering::Relaxed);
    } else {
        LIVE_TOTAL.fetch_sub(size, Ordering::Relaxed);
    }
    task_net().fetch_add(live, Ordering::Relaxed);
}

/// What Rust holds: live bytes in all, by allocation size, and each task's allocations less its
/// frees; and the heap in use (Rust's and C's) in each region.
pub fn report() -> serde_json::Value {
    let tasks: serde_json::Map<String, serde_json::Value> = COUNTED
        .iter()
        .enumerate()
        .filter(|(_, slot)| !slot.load(Ordering::Relaxed).is_null())
        .map(|(i, _)| {
            let name: Vec<u8> = NAMES[i].iter().map(|b| b.load(Ordering::Relaxed)).take_while(|&b| b != 0).collect();
            (format!("{} #{i}", String::from_utf8_lossy(&name)), NET[i].load(Ordering::Relaxed).into())
        })
        .chain([("other".to_owned(), OTHER_NET.load(Ordering::Relaxed).into())])
        .collect();
    let sizes: Vec<serde_json::Value> = (0..BUCKETS)
        .filter(|&b| LIVE_COUNT[b].load(Ordering::Relaxed) != 0)
        .map(|b| {
            serde_json::json!({
                "below": 16usize << b,
                "count": LIVE_COUNT[b].load(Ordering::Relaxed),
                "bytes": LIVE_BYTES[b].load(Ordering::Relaxed),
            })
        })
        .collect();
    // SAFETY: plain heap queries.
    let used = |caps: u32| unsafe { sys::heap_caps_get_total_size(caps) - sys::heap_caps_get_free_size(caps) };
    serde_json::json!({
        "rust_live": LIVE_TOTAL.load(Ordering::Relaxed),
        "heap_used": { "internal": used(sys::MALLOC_CAP_INTERNAL), "psram": used(sys::MALLOC_CAP_SPIRAM) },
        "by_task": tasks,
        "by_size": sizes,
    })
}

const PSRAM: u32 = sys::MALLOC_CAP_SPIRAM | sys::MALLOC_CAP_8BIT;
/// Blocks from this size on are grown by hand. ESP-IDF's `realloc` copies a block with interrupts
/// off, and the panel's must not wait half a millisecond (`board::lcd`): a growing text of some
/// tens of kilobytes put wrong lines on the screen.
const GROW_BY_HAND: usize = 4096;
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
                counted(layout.size(), layout.size() as isize);
                return p.cast();
            }
        }
        // SAFETY: forwarded unchanged.
        let p = unsafe { System.alloc(layout) };
        if p.is_null() {
            crate::logbook::keep_alloc_failure(layout.size());
        } else {
            counted(layout.size(), layout.size() as isize);
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        counted(layout.size(), -(layout.size() as isize));
        // SAFETY: `free` (used by System) releases blocks from either heap region.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if in_psram_task() {
            let by_hand = new_size > layout.size() && layout.size() >= GROW_BY_HAND;
            if layout.align() <= HEAP_ALIGN && !by_hand {
                // SAFETY: `ptr` came from this allocator with this layout.
                let p = unsafe { sys::heap_caps_realloc(ptr.cast(), new_size, PSRAM) };
                if !p.is_null() {
                    counted(layout.size(), -(layout.size() as isize));
                    counted(new_size, new_size as isize);
                    return p.cast();
                }
            } else {
                // No aligned realloc in the heap API, and `System.realloc` would move the block
                // with plain `malloc`, which puts small blocks in internal RAM: so every growing
                // Vec or map of 8-aligned values (serde_json's `Value`, anything holding a u64)
                // ended up there. Move it within PSRAM instead.
                // SAFETY: a valid size and power-of-two alignment.
                let p = unsafe { sys::heap_caps_aligned_alloc(layout.align().max(HEAP_ALIGN), new_size, PSRAM) }.cast::<u8>();
                if !p.is_null() {
                    // SAFETY: both blocks hold at least the bytes copied, and are distinct;
                    // `ptr` came from this allocator with this layout, and `free` (used by
                    // System) releases blocks from either region, aligned or not.
                    unsafe {
                        std::ptr::copy_nonoverlapping(ptr, p, layout.size().min(new_size));
                        System.dealloc(ptr, layout);
                    }
                    counted(layout.size(), -(layout.size() as isize));
                    counted(new_size, new_size as isize);
                    return p;
                }
                if layout.align() <= HEAP_ALIGN {
                    // No room for both: perhaps it can grow where it is.
                    // SAFETY: `ptr` came from this allocator with this layout.
                    let p = unsafe { sys::heap_caps_realloc(ptr.cast(), new_size, PSRAM) };
                    if !p.is_null() {
                        counted(layout.size(), -(layout.size() as isize));
                        counted(new_size, new_size as isize);
                        return p.cast();
                    }
                }
            }
        }
        // SAFETY: forwarded unchanged.
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if p.is_null() {
            crate::logbook::keep_alloc_failure(new_size);
        } else {
            counted(layout.size(), -(layout.size() as isize));
            counted(new_size, new_size as isize);
        }
        p
    }
}
