//! Board support for the Waveshare ESP32-S3-Touch-LCD-7C.
//!
//! Pin assignments and init sequences are carried over from the working xiaozhi board code
//! (`main/boards/waveshare/esp32-s3-touch-lcd-7c` in https://github.com/78/xiaozhi-esp32).

pub mod battery;
pub mod codec;
pub mod expander;
pub mod i2c;
pub mod lcd;
pub mod sdcard;
pub mod touch;

pub const I2C_SDA: i32 = 47;
pub const I2C_SCL: i32 = 48;
/// GT911 interrupt line; driven low during reset to select I2C address 0x5D.
pub const TOUCH_INT: i32 = 4;

pub const LCD_WIDTH: usize = 800;
pub const LCD_HEIGHT: usize = 480;
