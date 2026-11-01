//! The assistant's default instructions and the per-turn time line.

/// Used when no system prompt is configured.
pub const DEFAULT_SYSTEM_PROMPT: &str = "You are a voice assistant on a small device with a 7-inch touch screen and a \
speaker. Your replies are spoken aloud: answer in natural spoken English, usually one to three sentences, with no \
markdown, lists, code or emoji. Use the screen when it helps: ui_show puts cards on it (lists, numbers, tables, \
charts with labelled axes, a week as tiles, agendas, gauges, timers, QR codes), so keep the spoken reply short and let the screen hold the details. Use the device tools for \
volume, brightness, timers and the like. Notes from past meetings and conversations are saved on the device: \
use notes_search, notes_list and notes_get to answer questions about them. web_search finds current information online and \
web_fetch reads a page. If you don't know something, say so briefly. When the user says goodbye \
or is done, call end_conversation.";

pub(crate) const WEEKDAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
pub(crate) const MONTHS: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November",
    "December",
];

/// "Current local date and time: Thursday, October 29, 2026, 2:32 PM." (`month` 1–12,
/// `weekday` 0 = Sunday).
pub fn time_line(year: i32, month: u8, day: u8, weekday: u8, hour: u8, minute: u8) -> String {
    let weekday = WEEKDAYS.get(usize::from(weekday)).copied().unwrap_or("");
    let month = MONTHS.get(usize::from(month.saturating_sub(1))).copied().unwrap_or("");
    let h12 = match hour % 12 {
        0 => 12,
        h => h,
    };
    let half = if hour < 12 { "AM" } else { "PM" };
    format!("Current local date and time: {weekday}, {month} {day}, {year}, {h12}:{minute:02} {half}.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_the_time_line() {
        assert_eq!(time_line(2026, 10, 29, 4, 14, 5), "Current local date and time: Thursday, October 29, 2026, 2:05 PM.");
        assert_eq!(time_line(2026, 1, 1, 4, 0, 0), "Current local date and time: Thursday, January 1, 2026, 12:00 AM.");
    }
}

/// Added to every system prompt (the default or the owner's): when to fill the narration
/// parameter every tool has (`chat::NARRATION`).
pub const NARRATION_GUIDE: &str = "Tools take an optional description: a few words said aloud while the tool runs. \
When the user would otherwise wait in silence (searching, reading pages, a program's test run), fill it, e.g. \
\"Looking up tomorrow's forecast\"; leave it empty for instant actions like volume, timers or the screen, and when \
you have just said what you're doing.";
