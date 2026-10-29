//! GT911 capacitive touch controller over I2C.
//!
//! The GT911 latches its I2C address from the INT pin on the rising edge of reset: INT must be
//! driven low during reset to select 0x5D (the expander drives reset).

use std::time::Duration;

use anyhow::{Context, Result};
use esp_idf_svc::sys::{self, esp};

use super::expander::{Expander, PIN_TOUCH_RST};
use super::i2c::{I2cBus, I2cDevice};
use super::TOUCH_INT;

const ADDRESS: u16 = 0x5D;
const REG_PRODUCT_ID: u16 = 0x8140;
const REG_STATUS: u16 = 0x814E;
const REG_POINT1: u16 = 0x814F;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Point {
    pub x: u16,
    pub y: u16,
}

pub struct Gt911 {
    dev: I2cDevice,
}

impl Gt911 {
    /// Reset the controller (selecting address 0x5D) and open it.
    pub fn new(bus: &I2cBus, expander: &mut Expander) -> Result<Self> {
        // SAFETY: plain GPIO configuration of the INT pin.
        unsafe {
            esp!(sys::gpio_reset_pin(TOUCH_INT))?;
            esp!(sys::gpio_set_direction(TOUCH_INT, sys::gpio_mode_t_GPIO_MODE_OUTPUT))?;
        }
        expander.set_outputs(PIN_TOUCH_RST, false)?;
        std::thread::sleep(Duration::from_millis(100));
        // SAFETY: as above.
        esp!(unsafe { sys::gpio_set_level(TOUCH_INT, 0) })?;
        std::thread::sleep(Duration::from_millis(100));
        expander.set_outputs(PIN_TOUCH_RST, true)?;
        std::thread::sleep(Duration::from_millis(200));
        // Release INT so the controller can drive it.
        esp!(unsafe { sys::gpio_set_direction(TOUCH_INT, sys::gpio_mode_t_GPIO_MODE_INPUT) })?;

        let touch = Self { dev: bus.device(ADDRESS, 400_000)? };
        let mut id = [0u8; 4];
        touch.read_reg(REG_PRODUCT_ID, &mut id).context("reading the GT911 product id")?;
        log::info!("GT911 product id: {}", String::from_utf8_lossy(&id).trim_end_matches('\0'));
        Ok(touch)
    }

    fn read_reg(&self, reg: u16, buf: &mut [u8]) -> Result<()> {
        self.dev.write_read(&reg.to_be_bytes(), buf)
    }

    /// The current touch state: `Ok(None)` when there's no new report since the last read,
    /// `Ok(Some(None))` when the finger was lifted, `Ok(Some(Some(point)))` while touching.
    pub fn poll(&mut self) -> Result<Option<Option<Point>>> {
        let mut status = [0u8; 1];
        self.read_reg(REG_STATUS, &mut status)?;
        if status[0] & 0x80 == 0 {
            return Ok(None);
        }
        let touches = status[0] & 0x0F;
        let point = if touches > 0 && touches <= 5 {
            let mut p = [0u8; 8];
            self.read_reg(REG_POINT1, &mut p)?;
            Some(Point { x: u16::from_le_bytes([p[1], p[2]]), y: u16::from_le_bytes([p[3], p[4]]) })
        } else {
            None
        };
        let clear = REG_STATUS.to_be_bytes();
        self.dev.write(&[clear[0], clear[1], 0])?;
        Ok(Some(point))
    }
}
