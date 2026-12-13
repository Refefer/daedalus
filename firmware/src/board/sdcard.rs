//! The microSD slot: SPI on GPIO 11 (MOSI) / 12 (SCK) / 13 (MISO). Chip select is EXIO4 on the IO
//! expander, which is too slow to toggle per transfer, so it is held low (the card is the only
//! device on this bus) and the SPI driver gets no CS pin. Same as Waveshare's own demo.

use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result};
use esp_idf_svc::fs::fatfs::Fatfs;
use esp_idf_svc::hal::gpio::{AnyIOPin, Gpio11, Gpio12, Gpio13};
use esp_idf_svc::hal::sd::spi::SdSpiHostDriver;
use esp_idf_svc::hal::sd::{SdCardConfiguration, SdCardDriver};
use esp_idf_svc::hal::gpio::AnyOutputPin;
use esp_idf_svc::hal::spi::{SPI2, SpiDeviceDriver, SpiDriver, config::{Config, DriverConfig}, Dma};
use esp_idf_svc::hal::units::FromValueType;
use esp_idf_svc::sys;
use esp_idf_svc::io::vfs::MountedFatfs;

use super::expander::{Expander, PIN_SD_CS};

pub const MOUNT_POINT: &str = "/sdcard";

/// A card is mounted at [`MOUNT_POINT`].
static MOUNTED: AtomicBool = AtomicBool::new(false);

pub fn mounted() -> bool {
    MOUNTED.load(Ordering::Relaxed)
}

/// The card's size and free space in bytes.
pub fn space() -> Option<(u64, u64)> {
    if !mounted() {
        return None;
    }
    let (mut total, mut free) = (0u64, 0u64);
    let path = c"/sdcard";
    // SAFETY: a NUL-terminated mount point and two out-parameters.
    let rc = unsafe { sys::esp_vfs_fat_info(path.as_ptr(), &mut total, &mut free) };
    (rc == sys::ESP_OK).then_some((total, free))
}

type Card = SdCardDriver<SdSpiHostDriver<'static, SpiDriver<'static>>>;

/// A mounted card; unmounted on drop.
pub struct SdCard {
    _mounted: MountedFatfs<Fatfs<Card>>,
}

/// What was found in the slot.
pub struct CardInfo {
    pub name: String,
    pub capacity_bytes: u64,
    pub speed_khz: u32,
}

impl SdCard {
    /// Initialises the card and mounts its FAT filesystem at [`MOUNT_POINT`]. Never formats.
    pub fn mount(
        spi: SPI2<'static>,
        sck: Gpio12<'static>,
        mosi: Gpio11<'static>,
        miso: Gpio13<'static>,
        expander: &mut Expander,
    ) -> Result<(Self, CardInfo)> {
        let spi = SpiDriver::new(spi, sck, mosi, Some(miso), &DriverConfig::default().dma(Dma::Auto(4096)))
            .context("SD SPI bus")?;
        // SAFETY: plain pad configuration of the MISO pin, which the SPI driver now owns.
        unsafe { sys::gpio_pullup_en(13) };

        // The card enters SPI mode on CMD0 with CS low, after at least 74 clocks with CS high.
        // The SD host can't drive our CS, so send those clocks here first.
        expander.set_outputs(PIN_SD_CS, true)?;
        {
            let mut wake = SpiDeviceDriver::new(&spi, None::<AnyOutputPin>, &Config::new().baudrate(400.kHz().into()))?;
            wake.write(&[0xFF; 10])?;
            expander.set_outputs(PIN_SD_CS, false)?;
        }
        let host = SdSpiHostDriver::new(spi, None::<AnyIOPin>, AnyIOPin::none(), AnyIOPin::none(), AnyIOPin::none(), None)
            .context("SD SPI host")?;
        let card = SdCardDriver::new_spi(host, &SdCardConfiguration::new()).context("no card answered")?;

        let raw = card.card();
        // SAFETY: for SD (not MMC) cards the init decodes the CID into this union variant.
        let raw_name = unsafe { raw.__bindgen_anon_1.cid.name };
        let name: String =
            raw_name.iter().map(|&c| c as u8).take_while(|&c| c != 0).map(char::from).collect();
        let info = CardInfo {
            name,
            capacity_bytes: raw.csd.capacity as u64 * raw.csd.sector_size as u64,
            speed_khz: raw.real_freq_khz as u32,
        };

        // Open files: a recording's audio and transcript, the web page's downloads, spare.
        let mounted = MountedFatfs::mount(Fatfs::new_sdcard(0, card)?, MOUNT_POINT, 8).context("mounting FAT")?;
        MOUNTED.store(true, Ordering::Relaxed);
        Ok((Self { _mounted: mounted }, info))
    }
}

/// Writes beside, then swaps in, so a crash mid-write keeps the previous version. (FAT can't
/// rename over a file, so the old one goes first.)
pub fn write_replacing(target: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    let fresh = target.with_extension("new");
    std::fs::write(&fresh, bytes)?;
    match std::fs::remove_file(target) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    std::fs::rename(&fresh, target)
}

/// Reads a file written by [`write_replacing`], also when a crash came between removing the old
/// version and renaming the new one into place.
pub fn read_replaced(target: &std::path::Path) -> std::io::Result<Vec<u8>> {
    match std::fs::read(target) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => std::fs::read(target.with_extension("new")),
        other => other,
    }
}

/// The device's own files on the card (lists, reminders): `/sdcard/w7c/<name>`, the folder
/// created when needed. An error without a card.
pub fn data_file(name: &str) -> std::io::Result<std::path::PathBuf> {
    if !mounted() {
        return Err(std::io::Error::other("there's no memory card"));
    }
    let dir = std::path::Path::new(MOUNT_POINT).join("w7c");
    std::fs::create_dir_all(&dir)?;
    Ok(dir.join(name))
}

/// A buffer in DMA-capable internal RAM, freed on drop. Read the card into one: the SD driver then
/// reads whole runs of sectors per transfer, where into PSRAM it reads one 512-byte sector at a
/// time (about 4x slower).
pub struct DmaBuffer {
    ptr: *mut u8,
    len: usize,
}

impl DmaBuffer {
    /// A buffer of `len` bytes, or of half that, and so on down to [`Self::LEAST`], when internal
    /// RAM has no block that big left (a long turn fragments it): reading in smaller pieces is
    /// slower, where failing would lose what the user said.
    pub fn up_to(len: usize) -> Result<Self> {
        let mut len = len.max(Self::LEAST);
        loop {
            // SAFETY: plain allocation; checked for null.
            let ptr = unsafe { sys::heap_caps_malloc(len, sys::MALLOC_CAP_DMA | sys::MALLOC_CAP_INTERNAL) }.cast::<u8>();
            if !ptr.is_null() {
                return Ok(Self { ptr, len });
            }
            if len <= Self::LEAST {
                anyhow::bail!("no internal memory for a {len}-byte card buffer");
            }
            log::warn!("no internal memory for a {len}-byte card buffer; trying half");
            len = (len / 2).max(Self::LEAST);
        }
    }

    /// The smallest buffer worth reading into: two sectors.
    const LEAST: usize = 1024;

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn as_mut(&mut self) -> &mut [u8] {
        // SAFETY: `ptr` points to `len` bytes owned by this buffer.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}

impl Drop for DmaBuffer {
    fn drop(&mut self) {
        // SAFETY: allocated by `heap_caps_malloc` in `new`.
        unsafe { sys::heap_caps_free(self.ptr.cast()) };
    }
}
