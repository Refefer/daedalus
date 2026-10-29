//! Audio plumbing: Opus framing, resampling and real-time pacing toward the device.

pub mod codec;
pub mod container;
pub mod pacer;
pub mod resample;

use std::time::Duration;

/// Opus frame duration used in both directions.
pub const FRAME: Duration = Duration::from_millis(60);
/// Sample rate of the audio sent to the device (announced in the server hello).
pub const DOWNLINK_RATE: u32 = 24_000;
/// Sample rate the VAD and STT engines receive.
pub const STT_RATE: u32 = 16_000;
