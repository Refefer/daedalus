//! Network time (SNTP). Server 0 is whatever the DHCP server announces (if anything); server 1
//! is the configured one. lwIP polls them once the network is up.

use std::ffi::CString;

use esp_idf_svc::sys;
use voice_core::settings::Hostname;
use w7c_ui::{UiEvent, UiHandle};

/// Starts SNTP; call before the first DHCP lease so the DHCP-provided server is picked up.
pub fn start(server: &Hostname) {
    // lwIP keeps the pointer: the name must live for the rest of the program.
    let Ok(name) = CString::new(server.as_str()) else { return };
    let name: &'static std::ffi::CStr = Box::leak(name.into_boxed_c_str());
    // SAFETY: lwIP SNTP setup before the network is up; `name` is 'static; the callback is a
    // plain function.
    unsafe {
        sys::esp_sntp_setoperatingmode(sys::esp_sntp_operatingmode_t_ESP_SNTP_OPMODE_POLL);
        sys::esp_sntp_servermode_dhcp(true);
        sys::esp_sntp_setservername(1, name.as_ptr());
        sys::sntp_set_time_sync_notification_cb(Some(synced));
        sys::esp_sntp_init();
    }
    log::info!("SNTP: DHCP-provided server, then {:?}", server.as_str());
}

extern "C" fn synced(_tv: *mut sys::timeval) {
    log::info!("clock set by SNTP: {:?}", crate::clock::local_time());
    UiHandle.send(UiEvent::TimeSynced);
}
