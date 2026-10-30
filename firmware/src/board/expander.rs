//! The CH32V003 IO expander (I2C 0x24): backlight PWM, touch reset, speaker amplifier.
//! Protocol (Waveshare custom_io_expander_ch32v003): two-byte register writes.

use anyhow::Result;

use super::i2c::{I2cBus, I2cDevice};

const ADDRESS: u16 = 0x24;
const REG_DIRECTION: u8 = 0x02; // bit = 1: output
const REG_OUTPUT: u8 = 0x03;
const REG_PWM: u8 = 0x05; // backlight, 0..=255

pub const PIN_TOUCH_RST: u8 = 1 << 1;
pub const PIN_BACKLIGHT: u8 = 1 << 2;
pub const PIN_SPEAKER_AMP: u8 = 1 << 3;
/// microSD chip select, active low.
pub const PIN_SD_CS: u8 = 1 << 4;
/// Driven high by the vendor init; purpose undocumented (likely panel power).
pub const PIN_6: u8 = 1 << 6;

pub struct Expander {
    dev: I2cDevice,
    output: u8,
}

impl Expander {
    pub fn new(bus: &I2cBus) -> Result<Self> {
        let dev = bus.device(ADDRESS, 400_000)?;
        dev.write(&[REG_DIRECTION, PIN_TOUCH_RST | PIN_BACKLIGHT | PIN_SPEAKER_AMP | PIN_SD_CS | PIN_6])?;
        let mut expander = Self { dev, output: 0 };
        // SD chip select starts high (deselected) until the card is set up.
        expander.set_outputs(PIN_TOUCH_RST | PIN_BACKLIGHT | PIN_SPEAKER_AMP | PIN_SD_CS | PIN_6, true)?;
        Ok(expander)
    }

    pub fn set_outputs(&mut self, mask: u8, high: bool) -> Result<()> {
        let value = if high { self.output | mask } else { self.output & !mask };
        self.dev.write(&[REG_OUTPUT, value])?;
        self.output = value;
        Ok(())
    }

    /// Switches the backlight on or off (PWM 0 alone leaves this panel faintly lit).
    pub fn set_backlight_enabled(&mut self, on: bool) -> Result<()> {
        self.set_outputs(PIN_BACKLIGHT, on)
    }

    /// Backlight brightness, 0..=100 %.
    pub fn set_backlight(&self, percent: u8) -> Result<()> {
        let value = (u16::from(percent.min(100)) * 255 / 100) as u8;
        self.dev.write(&[REG_PWM, value])
    }
}
