//! What the UI asks of the device.

use std::cell::{Cell, RefCell};

use voice_core::scene::Widget;
use voice_core::settings::{Percent, Settings};
use w7c_ui::{Backend, Change, LocalTime, WidgetInput};

use crate::audio::Audio;
use crate::board::expander::Expander;

pub struct FirmwareBackend {
    expander: RefCell<Expander>,
    audio: Option<Audio>,
    /// The saved brightness, restored when the screen wakes.
    brightness: Cell<Percent>,
}

impl FirmwareBackend {
    pub fn new(expander: Expander, audio: Option<Audio>, settings: &Settings) -> Self {
        let backend = Self { expander: RefCell::new(expander), audio, brightness: Cell::new(settings.display.brightness) };
        backend.set_backlight(settings.display.brightness);
        backend
    }

    fn set_backlight(&self, brightness: Percent) {
        if let Err(e) = self.expander.borrow().set_backlight(brightness.get()) {
            log::warn!("setting the backlight: {e:#}");
        }
    }
}

impl Backend for FirmwareBackend {
    fn local_time(&self) -> Option<LocalTime> {
        crate::clock::local_time()
    }

    fn preview_brightness(&self, brightness: Percent) {
        self.set_backlight(brightness);
    }

    fn settings_changed(&self, settings: &Settings, change: Change) {
        log::info!("setting changed: {change:?}");
        match change {
            Change::Brightness => {
                self.brightness.set(settings.display.brightness);
                self.set_backlight(settings.display.brightness);
            }
            Change::Volume => {
                if let Some(audio) = &self.audio {
                    audio.set_volume(settings.audio.volume);
                }
            }
            Change::TimeZone => crate::clock::set_time_zone(&settings.time.tz),
            Change::Theme | Change::SleepAfter | Change::HourFormat | Change::ForgetNetwork(_) => {}
        }
        // Apply just this change to the shared settings: another thread (Wi-Fi setup) may have
        // changed something else since the UI's copy was made.
        crate::settings::update(|stored| match &change {
            Change::Brightness => stored.display.brightness = settings.display.brightness,
            Change::Volume => stored.audio.volume = settings.audio.volume,
            Change::Theme => stored.display.theme = settings.display.theme,
            Change::SleepAfter => stored.display.sleep_after = settings.display.sleep_after,
            Change::TimeZone => stored.time.tz = settings.time.tz.clone(),
            Change::HourFormat => stored.time.clock_24h = settings.time.clock_24h,
            Change::ForgetNetwork(ssid) => {
                stored.wifi.remove(ssid);
            }
        });
        if matches!(change, Change::ForgetNetwork(_)) {
            crate::net::networks_changed();
        }
    }

    fn start_setup(&self) {
        crate::net::start_setup();
    }

    fn cancel_setup(&self) {
        crate::net::cancel_setup();
    }

    fn talk(&self) {
        if let Some(audio) = &self.audio {
            audio.listen();
        }
    }

    fn interrupt(&self) {
        if let Some(audio) = &self.audio {
            audio.stop();
        }
    }

    fn screen_power(&self, on: bool) {
        log::info!("screen {}", if on { "on" } else { "off" });
        self.set_backlight(if on { self.brightness.get() } else { Percent::saturating(0) });
    }

    fn widget_input(&self, widget: &Widget, input: WidgetInput) {
        // The agent handles these from M2.
        log::info!("widget {:?}: {input:?}", widget.id().map(|id| id.as_str()));
    }
}
