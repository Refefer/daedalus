//! Playback: a bounded queue of mono 24 kHz audio (and markers) played by one thread.
//!
//! `play` blocks while the queue is full, which paces whoever streams speech in. Markers run a
//! callback when playback reaches them (the agent shows each sentence as it starts). `flush`
//! drops everything queued, at once: items carry the generation they were queued in, and the
//! playback thread skips old generations, even mid-clip.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::{Duration, Instant};

use anyhow::Result;
use esp_idf_svc::hal::cpu::Core;

use super::READ_FRAMES;
use crate::board::codec::Codec;
use crate::task::{Stack, spawn};

/// Queued items; with ~100 ms chunks of speech, about 3 s of audio.
const QUEUE: usize = 32;

enum Item {
    Audio(Vec<i16>),
    Mark(Box<dyn FnOnce() + Send>),
}

#[derive(Clone)]
pub struct Player {
    tx: SyncSender<(u32, Item)>,
    generation: Arc<AtomicU32>,
    /// Items queued or playing.
    pending: Arc<AtomicUsize>,
}

pub fn start(codec: Arc<Codec>) -> Result<Player> {
    let (tx, rx) = mpsc::sync_channel(QUEUE);
    let player = Player { tx, generation: Arc::default(), pending: Arc::default() };
    let p = player.clone();
    spawn(c"playback", Core::Core1, 6, Stack::Psram(6 * 1024), move || run(&codec, &p, rx))?;
    Ok(player)
}

/// Adds `delta` to `counter` (compare-exchange: see the note in audio/mod.rs).
fn adjust(counter: &AtomicUsize, delta: isize) {
    let mut current = counter.load(Ordering::Acquire);
    loop {
        let new = current.wrapping_add_signed(delta);
        match counter.compare_exchange_weak(current, new, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return,
            Err(actual) => current = actual,
        }
    }
}

impl Player {
    fn queue(&self, item: Item) {
        adjust(&self.pending, 1);
        if self.tx.send((self.generation.load(Ordering::Acquire), item)).is_err() {
            adjust(&self.pending, -1);
        }
    }

    /// Queues mono 24 kHz samples; blocks while the queue is full.
    pub fn play(&self, samples: Vec<i16>) {
        if !samples.is_empty() {
            self.queue(Item::Audio(samples));
        }
    }

    /// Runs `f` on the playback thread when everything queued before it has played.
    pub fn mark(&self, f: impl FnOnce() + Send + 'static) {
        self.queue(Item::Mark(Box::new(f)));
    }

    /// Drops everything queued and stops what is playing.
    pub fn flush(&self) {
        // Only the agent's threads flush, and a lost race still changes the generation.
        let g = self.generation.load(Ordering::Acquire);
        let _ = self.generation.compare_exchange(g, g.wrapping_add(1), Ordering::AcqRel, Ordering::Acquire);
    }

    pub fn is_idle(&self) -> bool {
        self.pending.load(Ordering::Acquire) == 0
    }

    /// Waits until everything queued has played (or `timeout`); returns whether it did.
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let until = Instant::now() + timeout;
        while !self.is_idle() {
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        true
    }
}

fn run(codec: &Codec, player: &Player, rx: Receiver<(u32, Item)>) {
    let mut stereo = Vec::with_capacity(READ_FRAMES * 2);
    for (generation, item) in rx {
        let current = || player.generation.load(Ordering::Acquire) == generation;
        match item {
            Item::Audio(samples) => {
                for chunk in samples.chunks(READ_FRAMES) {
                    if !current() {
                        break;
                    }
                    stereo.clear();
                    stereo.extend(chunk.iter().flat_map(|&s| [s, s]));
                    if let Err(e) = codec.write(&stereo) {
                        log::warn!("speaker write failed: {e:#}");
                        break;
                    }
                }
            }
            Item::Mark(f) => {
                if current() {
                    f();
                }
            }
        }
        adjust(&player.pending, -1);
    }
}
