//! The shared I2C bus (ESP-IDF's i2c_master driver). Every device on it — IO expander, touch,
//! audio codecs, battery gauge — goes through this one bus handle, so C components that take an
//! `i2c_master_bus_handle_t` can share it later.

use anyhow::{Context, Result};
use esp_idf_svc::sys::{self, esp};

const TIMEOUT_MS: i32 = 100;

pub struct I2cBus {
    handle: sys::i2c_master_bus_handle_t,
}

// SAFETY: the i2c_master driver serialises transactions internally; the handle is only an
// opaque pointer passed back to it.
unsafe impl Send for I2cBus {}
unsafe impl Sync for I2cBus {}

impl I2cBus {
    pub fn new(sda: i32, scl: i32) -> Result<Self> {
        let mut config: sys::i2c_master_bus_config_t = Default::default();
        config.i2c_port = 0;
        config.sda_io_num = sda;
        config.scl_io_num = scl;
        config.__bindgen_anon_1.clk_source = sys::soc_periph_i2c_clk_src_t_I2C_CLK_SRC_DEFAULT;
        config.glitch_ignore_cnt = 7;
        config.flags.set_enable_internal_pullup(1);
        let mut handle = std::ptr::null_mut();
        // SAFETY: config is fully initialised; handle receives the new bus.
        esp!(unsafe { sys::i2c_new_master_bus(&config, &mut handle) }).context("creating the I2C bus")?;
        Ok(Self { handle })
    }

    /// For C components that take the bus handle (the audio codecs, from S3).
    #[allow(dead_code)]
    pub fn raw(&self) -> sys::i2c_master_bus_handle_t {
        self.handle
    }

    pub fn device(&self, address: u16, speed_hz: u32) -> Result<I2cDevice> {
        let mut config: sys::i2c_device_config_t = Default::default();
        config.dev_addr_length = sys::i2c_addr_bit_len_t_I2C_ADDR_BIT_LEN_7;
        config.device_address = address;
        config.scl_speed_hz = speed_hz;
        let mut handle = std::ptr::null_mut();
        // SAFETY: the bus handle is valid for the lifetime of `self`.
        esp!(unsafe { sys::i2c_master_bus_add_device(self.handle, &config, &mut handle) })
            .with_context(|| format!("adding I2C device 0x{address:02x}"))?;
        Ok(I2cDevice { handle, address })
    }
}

pub struct I2cDevice {
    handle: sys::i2c_master_dev_handle_t,
    address: u16,
}

unsafe impl Send for I2cDevice {}

impl I2cDevice {
    pub fn write(&self, bytes: &[u8]) -> Result<()> {
        // SAFETY: bytes outlives the blocking call.
        esp!(unsafe { sys::i2c_master_transmit(self.handle, bytes.as_ptr(), bytes.len(), TIMEOUT_MS) })
            .with_context(|| format!("I2C write to 0x{:02x}", self.address))
    }

    pub fn write_read(&self, write: &[u8], read: &mut [u8]) -> Result<()> {
        // SAFETY: both buffers outlive the blocking call.
        esp!(unsafe {
            sys::i2c_master_transmit_receive(
                self.handle,
                write.as_ptr(),
                write.len(),
                read.as_mut_ptr(),
                read.len(),
                TIMEOUT_MS,
            )
        })
        .with_context(|| format!("I2C read from 0x{:02x}", self.address))
    }
}
