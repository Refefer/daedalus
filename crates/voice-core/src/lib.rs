//! Pure logic shared by the 7C firmware, its desktop simulator and the TinCan gateway. Nothing here
//! touches hardware, Slint or the network, so all of it is tested on the host.
// The widget schema is one large `json!`.
#![recursion_limit = "256"]

pub mod audio;
pub mod capture;
pub mod chat;
pub mod checks;
pub mod display_text;
pub mod health;
pub mod html_text;
pub mod http;
pub mod lists;
pub mod live;
pub mod mcp;
pub mod mcp_server;
pub mod notes;
pub mod oauth;
pub mod page;
pub mod png;
pub mod portal;
pub mod prompt;
pub mod reminders;
pub mod scene;
pub mod search;
pub mod settings;
pub mod settings_web;
pub mod sse;
pub mod structured;
pub mod text;
pub mod tool_markup;
pub mod url_guard;
pub mod usage;
pub mod views;
pub mod web;
