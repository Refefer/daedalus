//! Development console (`--features dev-console`): each line typed on the USB serial port
//! becomes a question to the agent, so the conversation pipeline can be tested without speaking.
//! `/wake` and `/stop` act like the wake word and the stop button; `/token` prints the web
//! page's access code (for scripted tests); `/say <text>` makes the device speak, for its own
//! microphone to hear (testing recordings and notes). Silently instead: `/notes-text <title>`
//! starts note taking that ignores the microphone, `/line <text>` adds a line to its transcript,
//! and `/stopcap` ends it.

use anyhow::Result;
use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::sys;

use crate::agent::{self, Request};
use crate::task::{Stack, spawn};

pub fn start() -> Result<()> {
    // SAFETY: installs the USB-Serial-JTAG driver once and routes the console through it (so
    // logging and reading share it).
    unsafe {
        let mut config = sys::usb_serial_jtag_driver_config_t { tx_buffer_size: 1024, rx_buffer_size: 512 };
        sys::esp!(sys::usb_serial_jtag_driver_install(&mut config))?;
        sys::usb_serial_jtag_vfs_use_driver();
    }
    spawn(c"console", Core::Core0, 2, Stack::Psram(4 * 1024), run)?;
    log::warn!("dev console: type a question and press Enter");
    Ok(())
}

fn run() {
    let mut line = Vec::new();
    let mut buf = [0u8; 64];
    loop {
        // SAFETY: reads into `buf`, waiting up to 100 ticks.
        let n = unsafe { sys::usb_serial_jtag_read_bytes(buf.as_mut_ptr().cast(), buf.len() as u32, 100) };
        for &b in buf.iter().take(n.max(0) as usize) {
            match b {
                b'\r' | b'\n' => {
                    let text = String::from_utf8_lossy(&line).trim().to_owned();
                    line.clear();
                    log::info!("console: {text:?}");
                    match text.as_str() {
                        "" => {}
                        "/wake" => agent::send(Request::Wake),
                        "/stop" => agent::send(Request::Stop),
                        // For testing the web page from a script (this console is for development).
                        "/token" => match crate::settings::web_keys() {
                            Some(keys) => println!("web token {}", keys.token.as_str()),
                            None => println!("no web token yet"),
                        },
                        "/stopcap" => crate::capture::request_stop(),
                        _ if text.starts_with("/notes-text ") => {
                            if let Err(e) = crate::capture::notes::typed::start(&text[12..]) {
                                println!("notes-text: {e:#}");
                            }
                        }
                        _ if text.starts_with("/line ") => crate::capture::notes::typed::line(&text[6..]),
                        _ if text.starts_with("/say ") => agent::send(Request::Say(text[5..].to_owned())),
                        _ => agent::send(Request::Text(text)),
                    }
                }
                _ if line.len() < 512 => line.push(b),
                _ => {}
            }
        }
    }
}
