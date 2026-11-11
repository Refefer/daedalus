//! Desktop simulator for the 7C's UI.
//!
//! - `w7c-sim [STATE]` (built with `--features window`) opens an 800 × 480 window (the mouse is
//!   the touch screen), starting in STATE (default `home`). The microphone button plays a
//!   scripted conversation.
//! - `w7c-sim --screenshots DIR [STATE...]` renders states headlessly to `DIR/<state>.png`,
//!   through the same software renderer and embedded fonts as the device. A STATE `scene:FILE`
//!   is a scene's JSON file (as `ui_show` takes it), drawn to `DIR/<file's name>.png`.
//! - `w7c-sim --list` prints the state names.
//! - `w7c-sim --bench SCENE.json [FRAMES]` draws a scene (as a live home screen) line by line, as
//!   the device does, and prints the time per frame: for comparing what layouts cost to draw.
//! - `w7c-sim --probe` prints Slint's own height for every guide example widget at spans 1, 2 and
//!   4 (and for each widget JSON in `W7C_PROBE`, one a line): for checking the scene layout's
//!   measurements.

mod backend;
mod headless;
mod states;

use std::path::PathBuf;

use anyhow::{Context, Result, bail};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--list") => {
            for (name, about) in states::ALL {
                println!("{name:20} {about}");
            }
            Ok(())
        }
        Some("--screenshots") => {
            let dir = PathBuf::from(args.get(1).context("--screenshots needs a directory")?);
            let names: Vec<&str> = match &args[2..] {
                [] => states::ALL.iter().map(|(name, _)| *name).collect(),
                some => some.iter().map(String::as_str).collect(),
            };
            headless::screenshots(&dir, &names)
        }
        Some("--probe") => headless::probe(),
        Some("--bench") => {
            let file = PathBuf::from(args.get(1).context("--bench needs a scene JSON file")?);
            let frames = args.get(2).map_or(Ok(30), |n| n.parse()).context("frame count")?;
            headless::bench(&file, frames)
        }
        Some(flag) if flag.starts_with('-') => bail!("unknown option {flag}; see the module docs"),
        #[cfg(not(feature = "window"))]
        _ => bail!("this build has no window: rebuild with --features window, or use --screenshots"),
        #[cfg(feature = "window")]
        state => {
            use w7c_ui::slint::ComponentHandle;
            let state = state.unwrap_or("home");
            let backend = std::rc::Rc::new(backend::FakeBackend::live());
            let app = w7c_ui::App::new(backend.clone(), states::settings(), states::home())?;
            backend.attach(&app);
            states::apply(&app, state)?;
            app.window().run()?;
            Ok(())
        }
    }
}
