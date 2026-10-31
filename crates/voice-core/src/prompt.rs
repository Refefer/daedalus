//! The assistant's default instructions and the per-turn time line.

/// Used when no system prompt is configured.
pub const DEFAULT_SYSTEM_PROMPT: &str = "You are a voice assistant on a small device with a 7-inch touch screen and a \
speaker. Your replies are spoken aloud: answer in natural spoken English, usually one to three sentences, with no \
markdown, lists, code or emoji. Use the screen when it helps: ui_show puts cards on it (lists, numbers, timers, \
charts, QR codes), so keep the spoken reply short and let the screen hold the details. Use the device tools for \
volume, brightness, timers and the like. Notes from past meetings and conversations are saved on the device: \
use notes_search, notes_list and notes_get to answer questions about them. web_fetch reads web pages when the user asks \
about something online. If you don't know something, say so briefly. When the user says goodbye \
or is done, call end_conversation.";

/// Asks whether speech heard after a reply, without the wake word, was meant for the assistant;
/// the answer is one word, read by [`addressed`].
pub fn addressed_check(last_reply: &str, heard: &str) -> String {
    format!(
        "You decide whether a voice assistant should answer. The assistant just replied to the user, and its \
microphone stayed open, so it may now hear the user's follow-up, or people talking to each other, a TV, or a \
fragment.\n\nAssistant's last reply: \"{last_reply}\"\nHeard now: \"{heard}\"\n\nIs \"heard now\" said to the \
assistant (a question, request, follow-up or thanks for it)? Answer with one word: yes or no."
    )
}

/// The answer to [`addressed_check`]: only a clear "no" declines, so a garbled answer never
/// silences the user.
pub fn addressed(answer: &str) -> bool {
    let word = answer.trim_start().trim_start_matches(|c: char| !c.is_alphanumeric());
    !word.get(..2).is_some_and(|w| w.eq_ignore_ascii_case("no"))
}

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
    fn only_a_clear_no_declines() {
        assert!(!addressed("no"));
        assert!(!addressed(" No."));
        assert!(!addressed("**NO**"));
        assert!(addressed("yes"));
        assert!(addressed("Yes."));
        assert!(addressed(""));
        assert!(addressed("maybe"));
        let prompt = addressed_check("It's Canberra.", "pass the salt");
        assert!(prompt.contains("\"It's Canberra.\"") && prompt.contains("\"pass the salt\""));
    }

    #[test]
    fn formats_the_time_line() {
        assert_eq!(time_line(2026, 10, 29, 4, 14, 5), "Current local date and time: Thursday, October 29, 2026, 2:05 PM.");
        assert_eq!(time_line(2026, 1, 1, 4, 0, 0), "Current local date and time: Thursday, January 1, 2026, 12:00 AM.");
    }
}
