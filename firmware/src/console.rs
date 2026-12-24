//! Development console (`--features dev-console`): each line typed on the USB serial port
//! becomes a question to the agent, so the conversation pipeline can be tested without speaking.
//! `/wake` and `/stop` act like the wake word and the stop button; `/token` prints the web
//! page's access code (for scripted tests); `/say <text>` makes the device speak, for its own
//! microphone to hear (testing recordings and notes). Silently instead: `/notes-text <title>`
//! starts note taking that ignores the microphone, `/line <text>` adds a line to its transcript,
//! and `/stopcap` ends it. `/renote <session id>` writes a finished session's notes again from
//! its transcript, and `/renote over <KB>` those of every session with a transcript longer than
//! that. `/fail chat|speech|none` makes a model's requests fail as if its server were down, and
//! `/forget <session id>` deletes a session.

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
    spawn(c"console", Core::Core0, 2, Stack::Psram(12 * 1024), run)?;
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
                        "/mcp-token" => match crate::settings::web_keys().and_then(|keys| keys.mcp) {
                            Some(code) => println!("mcp token {}", code.as_str()),
                            None => println!("no mcp token yet"),
                        },
                        "/stopcap" => crate::capture::request_stop(),
                        _ if text.starts_with("/notes-text ") => {
                            if let Err(e) = crate::capture::notes::typed::start(&text[12..]) {
                                println!("notes-text: {e:#}");
                            }
                        }
                        _ if text.starts_with("/renote ") => crate::capture::notes::rewrite_from_console(&text[8..]),
                        _ if text.starts_with("/fail ") => crate::health::pretend::set(&text[6..]),
                        // Only what a console test made: `/notes-text` sessions are typed, not heard.
                        _ if text.starts_with("/forget ") => {
                            let done = voice_core::web::RecordingId::parse(text[8..].trim()).map(|id| crate::capture::delete(&id));
                            println!("forget: {done:?}");
                        }
                        _ if text.starts_with("/line ") => crate::capture::notes::typed::line(&text[6..]),
                        _ if text.starts_with("/say ") => agent::send(Request::Say(text[5..].to_owned())),
                        _ if text.starts_with("/js ") => js_spike(text[4..].to_owned()),
                        "/confirm yes" | "/confirm no" => {
                            println!("confirm: {}", crate::confirm::answer_pending(text.ends_with("yes")));
                        }
                        "/approve home" | "/approve save" | "/approve none" => {
                            let verdict = match &text[9..] {
                                "home" => voice_core::live::Verdict::Home,
                                "save" => voice_core::live::Verdict::Save,
                                _ => voice_core::live::Verdict::Dismiss,
                            };
                            println!("approve: {}", crate::live::approve_pending(verdict));
                        }
                        _ => agent::send(Request::Text(text)),
                    }
                }
                _ if line.len() < 512 => line.push(b),
                _ => {}
            }
        }
    }
}

/// Runs a program's `render()` on a thread of its own and logs time and memory (the runtime
/// spike). Host calls: `echo`, `wait` (300 ms, like a network call) and `calendar` (canned data).
fn js_spike(source: String) {
    use std::time::{Duration, Instant};
    let spawned = crate::task::spawn(c"js-spike", esp_idf_svc::hal::cpu::Core::Core1, 2, crate::task::Stack::Psram(64 * 1024), move || {
        crate::alloc::prefer_psram();
        crate::internal_ram("before js");
        let started = Instant::now();
        let host = |name: &str, args: &serde_json::Value| -> Result<serde_json::Value, String> {
            match name {
                "echo" => Ok(args.clone()),
                "wait" => {
                    std::thread::sleep(Duration::from_millis(300));
                    Ok(serde_json::json!({ "waited_ms": 300 }))
                }
                "calendar" => Ok(serde_json::json!({ "events": [
                    { "title": "Standup", "start": "2026-10-31T09:00", "end": "2026-10-31T09:15" },
                    { "title": "Dentist", "start": "2026-10-31T15:30", "end": "2026-10-31T16:30" },
                    { "title": "Dinner with Sam", "start": "2026-10-31T19:00", "end": "2026-10-31T21:00" },
                ] })),
                other => Err(format!("no host function {other}")),
            }
        };
        let mut js = match crate::live::js::Js::new(1024 * 1024, 40 * 1024, host) {
            Ok(js) => js,
            Err(e) => return println!("js: {e:#}"),
        };
        let created = started.elapsed();
        let run = Instant::now();
        let result = js.run(&source, "render", &serde_json::json!([{ "now": "2026-10-31T14:00" }]), Duration::from_millis(250));
        let ran = run.elapsed();
        log::info!(
            "js: created in {} ms, ran in {} ms, {} KB held: {}",
            created.as_millis(),
            ran.as_millis(),
            js.memory() / 1024,
            match &result {
                Ok(v) => format!("ok {v}"),
                Err(e) => format!("error {e}"),
            }
        );
        drop(js);
        crate::internal_ram("after js");
        // SAFETY: plain query of the running task, which is about to end.
        crate::alloc::release_task(unsafe { sys::xTaskGetCurrentTaskHandle() }.cast());
    });
    if let Err(e) = spawned {
        println!("js: {e:#}");
    }
}
