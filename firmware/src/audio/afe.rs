//! Espressif's speech front end (esp-sr AFE): echo cancellation against the speaker reference,
//! neural voice activity detection and WakeNet, on 16 kHz (mic, reference) frames. Configured
//! like the xiaozhi 7C build that worked on this board. `feed` and `fetch` are meant to run on
//! separate threads.

use std::ffi::CStr;

use anyhow::{Result, bail};
use esp_idf_svc::sys;

pub struct Afe {
    iface: &'static sys::esp_afe_sr_iface_t,
    data: *mut sys::esp_afe_sr_data_t,
    feed_samples: usize,
}

// SAFETY: esp-sr supports one feeding and one fetching thread on the same instance.
unsafe impl Send for Afe {}
unsafe impl Sync for Afe {}

/// One processed frame.
pub struct Fetched<'a> {
    pub audio: &'a [i16],
    pub speech: bool,
    pub wake_word: bool,
    /// Free space left in the AFE's input ring, 0..=1: near 0 means fetching falls behind.
    pub ring_free: f32,
}

fn model_name(name: *const core::ffi::c_char) -> String {
    // SAFETY: model names are NUL-terminated strings owned by the model list.
    unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned()
}

impl Afe {
    pub fn new() -> Result<Self> {
        // SAFETY: plain esp-sr calls; the model list and the config are only used here, and the
        // created instance lives for the process.
        unsafe {
            let models = sys::esp_srmodel_init(c"model".as_ptr());
            if models.is_null() {
                bail!("no speech models found: flash srmodels.bin to the `model` partition");
            }
            let wakenet = sys::esp_srmodel_filter(models, sys::ESP_WN_PREFIX.as_ptr().cast(), std::ptr::null());
            let vadnet = sys::esp_srmodel_filter(models, sys::ESP_VADN_PREFIX.as_ptr().cast(), std::ptr::null());
            if wakenet.is_null() || vadnet.is_null() {
                bail!("speech models incomplete (need WakeNet and VADNet)");
            }
            log::info!("speech models: {} + {}", model_name(wakenet), model_name(vadnet));

            let config = sys::afe_config_init(
                c"MR".as_ptr(),
                models,
                sys::afe_type_t_AFE_TYPE_FD,
                sys::afe_mode_t_AFE_MODE_LOW_COST,
            );
            if config.is_null() {
                bail!("afe_config_init failed");
            }
            let c = &mut *config;
            c.aec_init = true;
            c.aec_mode = sys::aec_mode_t_AEC_MODE_FD_LOW_COST;
            c.aec_nlp_level = sys::aec_nlp_level_t_AEC_NLP_LEVEL_VERYAGGR;
            c.ns_init = false;
            c.vad_init = true;
            c.vad_mode = sys::vad_mode_t_VAD_MODE_0;
            c.vad_min_noise_ms = 100;
            c.vad_model_name = vadnet;
            c.wakenet_init = true;
            c.wakenet_model_name = wakenet;
            c.wakenet_model_name_2 = std::ptr::null_mut();
            c.wakenet_mode = sys::det_mode_t_DET_MODE_95;
            c.agc_init = false;
            c.memory_alloc_mode = sys::afe_memory_alloc_mode_t_AFE_MEMORY_ALLOC_MORE_PSRAM;

            let iface = sys::esp_afe_handle_from_config(config);
            let data = match iface.as_ref().and_then(|i| i.create_from_config) {
                Some(create) => create(config),
                None => std::ptr::null_mut(),
            };
            sys::afe_config_free(config);
            let Some(iface) = iface.as_ref() else { bail!("no AFE for this configuration") };
            if data.is_null() {
                bail!("creating the AFE failed");
            }
            if let Some(print) = iface.print_pipeline {
                print(data);
            }
            let feed_samples = iface.get_feed_chunksize.map_or(0, |f| f(data)) as usize;
            let channels = iface.get_feed_channel_num.map_or(0, |f| f(data)) as usize;
            if feed_samples == 0 || channels != 2 {
                bail!("unexpected AFE feed shape: {feed_samples} samples x {channels} channels");
            }
            Ok(Self { iface, data, feed_samples })
        }
    }

    /// Samples per channel each `feed` takes.
    pub fn feed_samples(&self) -> usize {
        self.feed_samples
    }

    /// Feeds exactly `feed_samples()` interleaved (mic, reference) frames.
    pub fn feed(&self, frames: &[i16]) {
        assert_eq!(frames.len(), self.feed_samples * 2, "AFE feed size");
        if let Some(feed) = self.iface.feed {
            // SAFETY: the buffer has the size the AFE asked for; it's copied before returning.
            unsafe { feed(self.data, frames.as_ptr()) };
        }
    }

    /// Turns voice activity detection on or off (call from the fetching thread).
    pub fn set_vad(&self, on: bool) {
        let f = if on { self.iface.enable_vad } else { self.iface.disable_vad };
        // SAFETY: valid instance; toggles a pipeline stage.
        if let Some(f) = f {
            unsafe { f(self.data) };
        }
    }

    /// Turns echo cancellation on or off (call from the fetching thread).
    pub fn set_aec(&self, on: bool) {
        let f = if on { self.iface.enable_aec } else { self.iface.disable_aec };
        // SAFETY: valid instance; toggles a pipeline stage.
        if let Some(f) = f {
            unsafe { f(self.data) };
        }
    }

    /// Blocks until the next processed frame.
    pub fn fetch(&self) -> Option<Fetched<'_>> {
        let fetch = self.iface.fetch?;
        // SAFETY: the result (and its audio) stays valid until the next fetch on this thread;
        // `&self` borrows tie the returned slice to that.
        unsafe {
            let result = fetch(self.data).as_ref()?;
            if result.ret_value == sys::ESP_FAIL || result.data.is_null() {
                return None;
            }
            let len = result.data_size as usize / 2;
            Some(Fetched {
                audio: std::slice::from_raw_parts(result.data, len),
                speech: result.vad_state == sys::vad_state_t_VAD_SPEECH,
                wake_word: result.wakeup_state == sys::wakenet_state_t_WAKENET_DETECTED,
                ring_free: result.ringbuff_free_pct,
            })
        }
    }
}
