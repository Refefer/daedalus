//! Audio codecs through esp_codec_dev: ES7210 (4-channel mic ADC, TDM) and ES8389 (DAC), sharing
//! one duplex I2S port at 24 kHz. Setup follows the working xiaozhi 7C board code: the ES7210
//! delivers the microphone on slot 0 and the DAC loopback (the echo reference) on slot 1.

use std::sync::atomic::{AtomicU32, Ordering};

use anyhow::{Result, bail};
use esp_idf_svc::sys::{self, esp};

use super::i2c::I2cBus;

pub const SAMPLE_RATE: u32 = 24_000;

const PIN_MCLK: i32 = 6;
const PIN_BCLK: i32 = 44;
const PIN_WS: i32 = 16;
const PIN_DOUT: i32 = 15; // to ES8389
const PIN_DIN: i32 = 43; // from ES7210

/// esp_codec_dev takes 8-bit (shifted) I2C addresses.
const ES8389_ADDR: u8 = 0x20;
const ES7210_ADDR: u8 = sys::ES7210_CODEC_DEFAULT_ADDR as u8;
/// ES7210_SEL_MIC1..4 (cast macros, not bound).
const ES7210_ALL_MICS: u8 = 0x0F;
/// The ES7210's PGA maximum; the board's mics are quiet even here.
const MIC_GAIN_DB: f32 = 37.5;

const DMA_DESC_NUM: u32 = 6;
const DMA_FRAME_NUM: u32 = 240;

/// Times the I2S receive queue overflowed: microphone audio lost because the capture thread
/// didn't read in time (the S4 "audio deadline" check).
static RX_OVERFLOWS: AtomicU32 = AtomicU32::new(0);

unsafe extern "C" fn on_rx_overflow(
    _handle: sys::i2s_chan_handle_t,
    _event: *mut sys::i2s_event_data_t,
    _ctx: *mut core::ffi::c_void,
) -> bool {
    RX_OVERFLOWS.fetch_add(1, Ordering::Relaxed);
    false
}

/// Microphone overflows since boot.
pub fn rx_overflows() -> u32 {
    RX_OVERFLOWS.load(Ordering::Relaxed)
}

fn channel_mask(channel: u16) -> u16 {
    1 << channel
}

pub struct Codec {
    input: sys::esp_codec_dev_handle_t,
    output: sys::esp_codec_dev_handle_t,
}

// SAFETY: esp_codec_dev handles are used from one thread per direction; reads (input) and writes
// (output) go to separate devices.
unsafe impl Send for Codec {}
unsafe impl Sync for Codec {}

impl Codec {
    /// Sets up I2S and both codecs, and opens input (mic + reference) and output (stereo).
    pub fn new(bus: &I2cBus, volume: u8) -> Result<Self> {
        let (tx, rx) = duplex_i2s()?;

        // SAFETY: each config is fully initialised and outlives the call; the returned interface
        // pointers are owned by esp_codec_dev for the life of the process.
        unsafe {
            let mut i2s_cfg = sys::audio_codec_i2s_cfg_t { port: 0, rx_handle: rx.cast(), tx_handle: tx.cast(), ..Default::default() };
            let data_if = sys::audio_codec_new_i2s_data(&mut i2s_cfg);
            let gpio_if = sys::audio_codec_new_gpio();

            let ctrl = |addr| {
                let mut cfg = sys::audio_codec_i2c_cfg_t { port: 0, addr, bus_handle: bus.raw().cast(), ..Default::default() };
                sys::audio_codec_new_i2c_ctrl(&mut cfg)
            };

            let mut out_cfg = sys::es8389_codec_cfg_t {
                ctrl_if: ctrl(ES8389_ADDR),
                gpio_if,
                codec_mode: sys::esp_codec_dec_work_mode_t_ESP_CODEC_DEV_WORK_MODE_DAC,
                pa_pin: -1, // the amplifier is switched by the IO expander
                use_mclk: true,
                ..Default::default()
            };
            out_cfg.hw_gain.pa_voltage = 5.0;
            out_cfg.hw_gain.codec_dac_voltage = 3.3;
            let out_codec = sys::es8389_codec_new(&mut out_cfg);

            let mut in_cfg = sys::es7210_codec_cfg_t {
                ctrl_if: ctrl(ES7210_ADDR),
                mic_selected: ES7210_ALL_MICS,
                ..Default::default()
            };
            let in_codec = sys::es7210_codec_new(&mut in_cfg);
            if data_if.is_null() || gpio_if.is_null() || out_codec.is_null() || in_codec.is_null() {
                bail!("creating the codec interfaces failed");
            }

            let output = sys::esp_codec_dev_new(&mut sys::esp_codec_dev_cfg_t {
                dev_type: sys::esp_codec_dev_type_t_ESP_CODEC_DEV_TYPE_OUT,
                codec_if: out_codec,
                data_if,
            });
            let input = sys::esp_codec_dev_new(&mut sys::esp_codec_dev_cfg_t {
                dev_type: sys::esp_codec_dev_type_t_ESP_CODEC_DEV_TYPE_IN,
                codec_if: in_codec,
                data_if,
            });
            if output.is_null() || input.is_null() {
                bail!("creating the codec devices failed");
            }
            codec_ok(sys::esp_codec_set_disable_when_closed(output, false))?;
            codec_ok(sys::esp_codec_set_disable_when_closed(input, false))?;

            let mut in_fs = sys::esp_codec_dev_sample_info_t {
                bits_per_sample: 16,
                channel: 4,
                channel_mask: channel_mask(0) | channel_mask(1),
                sample_rate: SAMPLE_RATE,
                mclk_multiple: 0,
            };
            codec_ok(sys::esp_codec_dev_open(input, &mut in_fs))?;
            codec_ok(sys::esp_codec_dev_set_in_channel_gain(input, channel_mask(0), MIC_GAIN_DB))?;

            let mut out_fs =
                sys::esp_codec_dev_sample_info_t { bits_per_sample: 16, channel: 2, channel_mask: 0, sample_rate: SAMPLE_RATE, mclk_multiple: 0 };
            codec_ok(sys::esp_codec_dev_open(output, &mut out_fs))?;

            let codec = Self { input, output };
            codec.set_volume(volume)?;
            log::info!("audio codecs ready: {SAMPLE_RATE} Hz, mic + reference in, stereo out");
            Ok(codec)
        }
    }

    /// Output volume, 0..=100.
    pub fn set_volume(&self, volume: u8) -> Result<()> {
        // SAFETY: valid open device.
        codec_ok(unsafe { sys::esp_codec_dev_set_out_vol(self.output, i32::from(volume.min(100))) })
    }

    /// Reads interleaved (mic, reference) frames; blocks until `frames` is full.
    pub fn read(&self, frames: &mut [i16]) -> Result<()> {
        // SAFETY: the buffer is valid for its length in bytes.
        codec_ok(unsafe {
            sys::esp_codec_dev_read(self.input, frames.as_mut_ptr().cast(), (frames.len() * 2) as i32)
        })
    }

    /// Writes interleaved stereo frames; blocks while the DMA queue is full.
    pub fn write(&self, frames: &[i16]) -> Result<()> {
        // SAFETY: the buffer is valid for its length in bytes; the driver only reads it.
        codec_ok(unsafe {
            sys::esp_codec_dev_write(self.output, frames.as_ptr().cast_mut().cast(), (frames.len() * 2) as i32)
        })
    }
}

fn codec_ok(code: i32) -> Result<()> {
    if code == sys::ESP_CODEC_DEV_OK as i32 { Ok(()) } else { bail!("esp_codec_dev error {code}") }
}

/// I2S0 as master: TX in standard (Philips) stereo to the DAC, RX as 4-slot TDM from the ADC.
fn duplex_i2s() -> Result<(sys::i2s_chan_handle_t, sys::i2s_chan_handle_t)> {
    let chan_cfg = sys::i2s_chan_config_t {
        id: sys::i2s_port_t_I2S_NUM_0,
        role: sys::i2s_role_t_I2S_ROLE_MASTER,
        dma_desc_num: DMA_DESC_NUM,
        dma_frame_num: DMA_FRAME_NUM,
        __bindgen_anon_1: sys::i2s_chan_config_t__bindgen_ty_1 { auto_clear_after_cb: true },
        auto_clear_before_cb: false,
        intr_priority: 0,
        ..Default::default()
    };
    let mut tx = std::ptr::null_mut();
    let mut rx = std::ptr::null_mut();
    // SAFETY: plain driver calls with fully initialised configs.
    unsafe {
        esp!(sys::i2s_new_channel(&chan_cfg, &mut tx, &mut rx))?;

        let mut std_cfg: sys::i2s_std_config_t = Default::default();
        std_cfg.clk_cfg.sample_rate_hz = SAMPLE_RATE;
        std_cfg.clk_cfg.clk_src = sys::soc_periph_i2s_clk_src_t_I2S_CLK_SRC_DEFAULT;
        std_cfg.clk_cfg.mclk_multiple = sys::i2s_mclk_multiple_t_I2S_MCLK_MULTIPLE_256;
        std_cfg.slot_cfg.data_bit_width = sys::i2s_data_bit_width_t_I2S_DATA_BIT_WIDTH_16BIT;
        std_cfg.slot_cfg.slot_bit_width = sys::i2s_slot_bit_width_t_I2S_SLOT_BIT_WIDTH_AUTO;
        std_cfg.slot_cfg.slot_mode = sys::i2s_slot_mode_t_I2S_SLOT_MODE_STEREO;
        std_cfg.slot_cfg.slot_mask = sys::i2s_std_slot_mask_t_I2S_STD_SLOT_BOTH;
        std_cfg.slot_cfg.ws_width = 16;
        std_cfg.slot_cfg.ws_pol = false;
        std_cfg.slot_cfg.bit_shift = true;
        std_cfg.slot_cfg.left_align = true;
        std_cfg.gpio_cfg.mclk = PIN_MCLK;
        std_cfg.gpio_cfg.bclk = PIN_BCLK;
        std_cfg.gpio_cfg.ws = PIN_WS;
        std_cfg.gpio_cfg.dout = PIN_DOUT;
        std_cfg.gpio_cfg.din = -1;
        esp!(sys::i2s_channel_init_std_mode(tx, &std_cfg))?;

        let mut tdm_cfg: sys::i2s_tdm_config_t = Default::default();
        tdm_cfg.clk_cfg.sample_rate_hz = SAMPLE_RATE;
        tdm_cfg.clk_cfg.clk_src = sys::soc_periph_i2s_clk_src_t_I2S_CLK_SRC_DEFAULT;
        tdm_cfg.clk_cfg.mclk_multiple = sys::i2s_mclk_multiple_t_I2S_MCLK_MULTIPLE_256;
        tdm_cfg.clk_cfg.bclk_div = 8;
        tdm_cfg.slot_cfg.data_bit_width = sys::i2s_data_bit_width_t_I2S_DATA_BIT_WIDTH_16BIT;
        tdm_cfg.slot_cfg.slot_bit_width = sys::i2s_slot_bit_width_t_I2S_SLOT_BIT_WIDTH_AUTO;
        tdm_cfg.slot_cfg.slot_mode = sys::i2s_slot_mode_t_I2S_SLOT_MODE_STEREO;
        tdm_cfg.slot_cfg.slot_mask = sys::i2s_tdm_slot_mask_t_I2S_TDM_SLOT0
            | sys::i2s_tdm_slot_mask_t_I2S_TDM_SLOT1
            | sys::i2s_tdm_slot_mask_t_I2S_TDM_SLOT2
            | sys::i2s_tdm_slot_mask_t_I2S_TDM_SLOT3;
        tdm_cfg.slot_cfg.ws_width = 0; // I2S_TDM_AUTO_WS_WIDTH
        tdm_cfg.slot_cfg.ws_pol = false;
        tdm_cfg.slot_cfg.bit_shift = true;
        tdm_cfg.slot_cfg.left_align = false;
        tdm_cfg.slot_cfg.total_slot = 0; // I2S_TDM_AUTO_SLOT_NUM
        tdm_cfg.gpio_cfg.mclk = PIN_MCLK;
        tdm_cfg.gpio_cfg.bclk = PIN_BCLK;
        tdm_cfg.gpio_cfg.ws = PIN_WS;
        tdm_cfg.gpio_cfg.dout = -1;
        tdm_cfg.gpio_cfg.din = PIN_DIN;
        esp!(sys::i2s_channel_init_tdm_mode(rx, &tdm_cfg))?;
        let callbacks = sys::i2s_event_callbacks_t { on_recv_q_ovf: Some(on_rx_overflow), ..Default::default() };
        esp!(sys::i2s_channel_register_event_callback(rx, &callbacks, std::ptr::null_mut()))?;

        esp!(sys::i2s_channel_enable(tx))?;
        esp!(sys::i2s_channel_enable(rx))?;
    }
    Ok((tx, rx))
}
