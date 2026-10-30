//! Pure logic shared by the 7C firmware, its desktop simulator and the xzl gateway. Nothing here
//! touches hardware, Slint or the network, so all of it is tested on the host.

pub mod display_text;
pub mod portal;
pub mod scene;
pub mod settings;
