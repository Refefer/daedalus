//! The UI thread: the shared `w7c_ui` app on the RGB panel.

mod backend;
mod bench;
mod damage;
mod line_copy;
mod platform;
pub use platform::last_frame;
pub mod membench;
pub mod remote;
pub mod snapshot;

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::{Result, anyhow};
use esp_idf_svc::sys;
use voice_core::scene::Scene;
use voice_core::settings::Settings;
use w7c_ui::slint::{self, ComponentHandle};
use w7c_ui::{App, Front, UiEvent};

use crate::audio::Audio;
use crate::board::battery::Battery;
use crate::board::expander::Expander;
use crate::board::lcd::Lcd;
use crate::board::touch::Gt911;
use backend::FirmwareBackend;
use platform::{EspPlatform, Stats};

/// The app, once created; the platform consults it for touches (screen wake) and the benchmark.
pub type AppSlot = Rc<RefCell<Weak<App>>>;

/// What the user is looking at, as the UI last reported it.
static FRONT: Mutex<Front> = Mutex::new(Front::Home { page: 0 });
/// The home screen's page shown, or last shown.
static HOME_PAGE: AtomicUsize = AtomicUsize::new(0);

fn set_front(front: Front) {
    if let Front::Home { page } = front {
        HOME_PAGE.store(page, Ordering::Relaxed);
    }
    *FRONT.lock().expect("front lock") = front;
}

/// What the user is looking at.
pub fn front() -> Front {
    *FRONT.lock().expect("front lock")
}

/// The home screen's page shown, or last shown, as `voice_core::live::pages` counts them.
pub fn home_page() -> usize {
    HOME_PAGE.load(Ordering::Relaxed)
}

/// The screen the user has open over the home screen and the assistant's scene, if any, as the
/// assistant is told of it.
pub fn covering() -> Option<&'static str> {
    match front() {
        Front::Scene | Front::Home { .. } => None,
        Front::Notes => Some("the notes screen"),
        Front::Lists => Some("the lists screen"),
        Front::Settings => Some("settings"),
        Front::Setup => Some("Wi-Fi setup"),
    }
}

/// [`front`] for the status page.
pub fn front_name() -> String {
    match front() {
        Front::Scene => "scene".to_owned(),
        Front::Home { page } => format!("home/{page}"),
        Front::Notes => "notes".to_owned(),
        Front::Lists => "lists".to_owned(),
        Front::Settings => "settings".to_owned(),
        Front::Setup => "setup".to_owned(),
    }
}

/// How often render statistics are logged.
const STATS_EVERY: Duration = Duration::from_secs(10);
/// How often the battery gauge is read.
const BATTERY_EVERY: Duration = Duration::from_secs(30);

fn internal_free_kb() -> (usize, usize) {
    // SAFETY: plain heap queries.
    unsafe {
        (
            sys::heap_caps_get_free_size(sys::MALLOC_CAP_INTERNAL) / 1024,
            sys::heap_caps_get_minimum_free_size(sys::MALLOC_CAP_INTERNAL) / 1024,
        )
    }
}

/// Runs the UI until the process ends; call from the thread that owns the display.
pub fn run(
    lcd: Lcd,
    touch: Gt911,
    expander: Expander,
    battery: Option<Battery>,
    audio: Option<Audio>,
    settings: Settings,
) -> Result<()> {
    let stats = Rc::new(RefCell::new(Stats::default()));
    let slot = AppSlot::default();
    slint::platform::set_platform(Box::new(EspPlatform::new(lcd, touch, stats.clone(), slot.clone())))
        .map_err(|e| anyhow!("setting the Slint platform: {e:?}"))?;

    let backend = Rc::new(FirmwareBackend::new(expander, audio, &settings));
    // The pinned home scene, if one was saved.
    let home = crate::settings::home().unwrap_or_else(Scene::default_home);
    let app = App::new(backend, settings, home).map_err(|e| anyhow!("creating the UI: {e:?}"))?;
    *slot.borrow_mut() = Rc::downgrade(&app);
    app.handle(UiEvent::About(vec![("Firmware".into(), env!("CARGO_PKG_VERSION").into())]));

    let battery_timer = slint::Timer::default();
    if let Some(mut battery) = battery {
        let weak = Rc::downgrade(&app);
        let mut poll = move || {
            if let Some(app) = weak.upgrade() {
                app.handle(UiEvent::Battery(battery.read()));
            }
        };
        poll();
        battery_timer.start(slint::TimerMode::Repeated, BATTERY_EVERY, poll);
    }

    let timer = slint::Timer::default();
    let mut irregular_logged = 0;
    timer.start(slint::TimerMode::Repeated, STATS_EVERY, move || {
        let mut s = stats.borrow_mut();
        let frames = s.frames.max(1);
        let (free, min_free) = internal_free_kb();
        // SAFETY: queries the calling task's own stack watermark.
        let stack_left = unsafe { sys::uxTaskGetStackHighWaterMark(std::ptr::null_mut()) };
        let touch = s.last_touch_latency.map_or("-".to_string(), |d| format!("{} ms", d.as_millis()));
        log::info!(
            "UI: {} frames in {} s | render {:.1} ms, copy {:.1} ms, wait {:.1} ms | touch to frame {touch} | internal RAM {free} KB (min {min_free} KB) | UI stack left {stack_left} B",
            s.frames,
            STATS_EVERY.as_secs(),
            s.render_time.as_secs_f32() * 1000.0 / frames as f32,
            s.copy_time.as_secs_f32() * 1000.0 / frames as f32,
            s.wait_time.as_secs_f32() * 1000.0 / frames as f32,
        );
        let irregular = crate::board::lcd::irregular_frames();
        if irregular != irregular_logged {
            log::warn!("the panel showed {} frames wrong (its data came late), {irregular} since start", irregular.wrapping_sub(irregular_logged));
            irregular_logged = irregular;
        }
        let touch_errors = s.touch_errors;
        *s = Stats { touch_errors, ..Stats::default() };
    });
    app.window().run().map_err(|e| anyhow!("UI event loop: {e:?}"))?;
    Ok(())
}
