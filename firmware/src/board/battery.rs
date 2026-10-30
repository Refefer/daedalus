//! The bq27220 fuel gauge (I2C 0x55), read-only: battery present, state of charge, current.
//!
//! Its readings need care (learned on the xiaozhi firmware): a failed read returns zeros, and a
//! full battery on USB draws 0 mA. So an implausible reading keeps the last good level, and only
//! a positive current counts as charging.

use std::sync::Mutex;

use anyhow::Result;
use w7c_ui::BatteryLevel;

use super::i2c::{I2cBus, I2cDevice};

const ADDRESS: u16 = 0x55;
const REG_VOLTAGE: u8 = 0x08;
const REG_BATTERY_STATUS: u8 = 0x0A;
const REG_CURRENT: u8 = 0x0C;
const REG_STATE_OF_CHARGE: u8 = 0x2C;
/// `BatteryStatus` bit: a battery is present.
const BATTPRES: u16 = 1 << 3;

/// The last reading, for the agent.
static LAST: Mutex<Option<BatteryLevel>> = Mutex::new(None);

pub fn last() -> Option<BatteryLevel> {
    *LAST.lock().expect("battery lock")
}

pub struct Battery {
    dev: I2cDevice,
    last_level: Option<u8>,
}

impl Battery {
    /// `None` if no gauge answers.
    pub fn new(bus: &I2cBus) -> Option<Self> {
        // The gauge runs from the battery: without one it doesn't answer.
        // SAFETY: plain bus probe.
        let found = unsafe { esp_idf_svc::sys::i2c_master_probe(bus.raw(), ADDRESS, 50) };
        if found != esp_idf_svc::sys::ESP_OK {
            log::info!("no battery gauge at 0x{ADDRESS:02x} (probe: {found}); is a battery connected?");
            return None;
        }
        // Register reads at 400 kHz were NACKed on this board; 100 kHz works.
        let dev = bus.device(ADDRESS, 100_000).ok()?;
        let mut gauge = Self { dev, last_level: None };
        match gauge.register(REG_VOLTAGE) {
            Ok(mv) => {
                log::info!("battery gauge found ({mv} mV)");
                Some(gauge)
            }
            Err(e) => {
                log::warn!("battery gauge answers a probe but not reads: {e:#}");
                None
            }
        }
    }

    fn register(&mut self, reg: u8) -> Result<u16> {
        let mut bytes = [0u8; 2];
        self.dev.write_read(&[reg], &mut bytes)?;
        Ok(u16::from_le_bytes(bytes))
    }

    /// The battery's level, or `None` when no battery is fitted (or no good reading yet).
    pub fn read(&mut self) -> Option<BatteryLevel> {
        if let Ok(status) = self.register(REG_BATTERY_STATUS)
            && status & BATTPRES == 0
        {
            self.last_level = None;
            *LAST.lock().expect("battery lock") = None;
            return None;
        }
        let voltage = self.register(REG_VOLTAGE).unwrap_or(0);
        let soc = self.register(REG_STATE_OF_CHARGE).unwrap_or(0);
        let current = self.register(REG_CURRENT).map(|c| c as i16).unwrap_or(0);
        let plausible = voltage != 0 && soc <= 100 && !(soc == 0 && voltage > 3600);
        if plausible {
            self.last_level = Some(soc as u8);
        }
        let level = self.last_level.map(|percent| BatteryLevel { percent, charging: current > 0 });
        *LAST.lock().expect("battery lock") = level;
        level
    }
}
