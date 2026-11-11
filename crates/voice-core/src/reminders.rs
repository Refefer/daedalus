//! Reminders at a local date and time, once or repeating, kept on the memory card.
//!
//! Everything is in local wall-clock time: a reminder for 9:00 fires when the local clock reads
//! 9:00, whatever the time zone or daylight saving does in between (a time skipped when the
//! clocks go forward fires as soon as it has passed).

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::prompt::{MONTHS, WEEKDAYS};

/// A local date and time to the minute. Ordered chronologically.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct LocalDateTime {
    year: u16,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
}

fn is_leap(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: u8) -> u8 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 (Howard Hinnant's `days_from_civil`).
fn days_from_civil(year: i64, month: u8, day: u8) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, u8, u8) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

impl LocalDateTime {
    /// `None` unless it's a real date and time (years 2000–2199).
    pub fn new(year: u16, month: u8, day: u8, hour: u8, minute: u8) -> Option<Self> {
        let valid = (2000..2200).contains(&year)
            && (1..=12).contains(&month)
            && day >= 1
            && day <= days_in_month(i64::from(year), month)
            && hour < 24
            && minute < 60;
        valid.then_some(Self { year, month, day, hour, minute })
    }

    /// `"2026-11-02 09:00"` (also with a `T`, or seconds, which are ignored).
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let (date, time) = text.split_once([' ', 'T'])?;
        let mut d = date.split('-').map(|p| p.parse::<u16>().ok());
        let (year, month, day) = (d.next()??, d.next()??, d.next()??);
        let mut t = time.trim().split(':');
        let hour: u8 = t.next()?.parse().ok()?;
        let minute: u8 = t.next()?.parse().ok()?;
        if d.next().is_some() {
            return None;
        }
        Self::new(year, u8::try_from(month).ok()?, u8::try_from(day).ok()?, hour, minute)
    }

    pub fn hour(self) -> u8 {
        self.hour
    }

    pub fn minute(self) -> u8 {
        self.minute
    }

    fn days(self) -> i64 {
        days_from_civil(i64::from(self.year), self.month, self.day)
    }

    /// 0 = Sunday.
    pub fn weekday(self) -> u8 {
        (self.days() + 4).rem_euclid(7) as u8
    }

    /// Minutes from `earlier` to this (negative if `earlier` is later).
    pub fn minutes_since(self, earlier: LocalDateTime) -> i64 {
        let minutes = |t: LocalDateTime| t.days() * 1440 + i64::from(t.hour) * 60 + i64::from(t.minute);
        minutes(self) - minutes(earlier)
    }

    /// The same time `n` days later.
    pub fn plus_days(self, n: i64) -> Self {
        let (year, month, day) = civil_from_days(self.days() + n);
        Self { year: year as u16, month, day, ..self }
    }

    /// "Monday, November 2 at 9:00" (or "9:00 AM"); the year only when it isn't `this_year`.
    pub fn describe(self, clock_24h: bool, this_year: u16) -> String {
        let weekday = WEEKDAYS[usize::from(self.weekday())];
        let month = MONTHS[usize::from(self.month - 1)];
        let year = if self.year == this_year { String::new() } else { format!(", {}", self.year) };
        let time = if clock_24h {
            format!("{}:{:02}", self.hour, self.minute)
        } else {
            let h = match self.hour % 12 {
                0 => 12,
                h => h,
            };
            format!("{h}:{:02} {}", self.minute, if self.hour < 12 { "AM" } else { "PM" })
        };
        format!("{weekday}, {month} {}{year} at {time}", self.day)
    }

    pub fn year(self) -> u16 {
        self.year
    }

    /// `"2026-11-02T09:00"`.
    pub fn iso(self) -> String {
        format!("{:04}-{:02}-{:02}T{:02}:{:02}", self.year, self.month, self.day, self.hour, self.minute)
    }

    /// The same day at `time`.
    pub fn at(self, time: crate::live::TimeOfDay) -> Self {
        Self { hour: time.hour(), minute: time.minute(), ..self }
    }
}

impl fmt::Display for LocalDateTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02} {:02}:{:02}", self.year, self.month, self.day, self.hour, self.minute)
    }
}

impl TryFrom<String> for LocalDateTime {
    type Error = String;
    fn try_from(text: String) -> Result<Self, String> {
        Self::parse(&text).ok_or_else(|| format!("{text:?} isn't a date and time like 2026-11-02 09:00"))
    }
}

impl From<LocalDateTime> for String {
    fn from(t: LocalDateTime) -> String {
        t.to_string()
    }
}

/// A local date (a list item's due date). Ordered chronologically.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct LocalDate {
    year: u16,
    month: u8,
    day: u8,
}

impl LocalDate {
    /// `None` unless it's a real date (years 2000–2199).
    pub fn new(year: u16, month: u8, day: u8) -> Option<Self> {
        LocalDateTime::new(year, month, day, 0, 0).map(LocalDateTime::date)
    }

    /// `"2026-11-06"`.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.trim().split('-').map(|p| p.parse::<u16>().ok());
        let (year, month, day) = (parts.next()??, parts.next()??, parts.next()??);
        if parts.next().is_some() {
            return None;
        }
        Self::new(year, u8::try_from(month).ok()?, u8::try_from(day).ok()?)
    }

    fn days(self) -> i64 {
        days_from_civil(i64::from(self.year), self.month, self.day)
    }

    /// 0 = Sunday.
    pub fn weekday(self) -> u8 {
        (self.days() + 4).rem_euclid(7) as u8
    }

    /// Days from `today` to this (negative when it has passed).
    pub fn days_from(self, today: LocalDate) -> i64 {
        self.days() - today.days()
    }

    /// The time `hour:minute` on this day.
    pub fn at(self, hour: u8, minute: u8) -> Option<LocalDateTime> {
        LocalDateTime::new(self.year, self.month, self.day, hour, minute)
    }

    /// "today", "tomorrow", "yesterday", or "Fri Nov 6" (", 2027" when it isn't this year).
    pub fn describe(self, today: LocalDate) -> String {
        match self.days_from(today) {
            0 => return "today".into(),
            1 => return "tomorrow".into(),
            -1 => return "yesterday".into(),
            _ => {}
        }
        let weekday = &WEEKDAYS[usize::from(self.weekday())][..3];
        let month = &MONTHS[usize::from(self.month - 1)][..3];
        let year = if self.year == today.year { String::new() } else { format!(", {}", self.year) };
        format!("{weekday} {month} {}{year}", self.day)
    }

    pub fn year(self) -> u16 {
        self.year
    }
}

impl LocalDateTime {
    /// The day it falls on.
    pub fn date(self) -> LocalDate {
        LocalDate { year: self.year, month: self.month, day: self.day }
    }
}

impl fmt::Display for LocalDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

impl TryFrom<String> for LocalDate {
    type Error = String;
    fn try_from(text: String) -> Result<Self, String> {
        Self::parse(&text).ok_or_else(|| format!("{text:?} isn't a date like 2026-11-06"))
    }
}

impl From<LocalDate> for String {
    fn from(d: LocalDate) -> String {
        d.to_string()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Repeat {
    #[default]
    Once,
    Daily,
    /// Monday to Friday.
    Weekdays,
    Weekly,
}

impl Repeat {
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "" | "once" | "none" | "no" => Some(Self::Once),
            "daily" | "every day" | "day" => Some(Self::Daily),
            "weekdays" | "every weekday" | "weekday" => Some(Self::Weekdays),
            "weekly" | "every week" | "week" => Some(Self::Weekly),
            _ => None,
        }
    }

    pub fn words(self) -> &'static str {
        match self {
            Self::Once => "",
            Self::Daily => "every day",
            Self::Weekdays => "every weekday",
            Self::Weekly => "every week",
        }
    }
}

fn is_weekend(t: LocalDateTime) -> bool {
    matches!(t.weekday(), 0 | 6)
}

/// The text of a reminder: 1–60 characters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Label(String);

impl TryFrom<String> for Label {
    type Error = String;
    fn try_from(text: String) -> Result<Self, String> {
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        match text.chars().count() {
            1..=60 => Ok(Self(text)),
            _ => Err("a reminder needs a label of 1–60 characters".into()),
        }
    }
}

impl From<Label> for String {
    fn from(l: Label) -> String {
        l.0
    }
}

impl Label {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reminder {
    pub id: u32,
    pub label: Label,
    /// The next time it fires.
    pub at: LocalDateTime,
    #[serde(default)]
    pub repeat: Repeat,
}

impl Reminder {
    /// The first time after `now` it fires again; `None` for a one-off.
    pub fn next_after(&self, now: LocalDateTime) -> Option<LocalDateTime> {
        let step = match self.repeat {
            Repeat::Once => return None,
            Repeat::Daily | Repeat::Weekdays => 1,
            Repeat::Weekly => 7,
        };
        let mut next = self.at;
        // Jump close to now first, so a reminder from long ago doesn't loop for years.
        let behind = now.days() - next.days();
        if behind > 7 {
            next = next.plus_days((behind - 7) / 7 * 7);
        }
        while next <= now || (self.repeat == Repeat::Weekdays && is_weekend(next)) {
            next = next.plus_days(step);
        }
        Some(next)
    }

    /// "Call Jessie, Monday, November 2 at 9:00, every weekday".
    pub fn describe(&self, clock_24h: bool, this_year: u16) -> String {
        let mut text = format!("{}: {}", self.label.as_str(), self.at.describe(clock_24h, this_year));
        if self.repeat != Repeat::Once {
            text.push_str(", ");
            text.push_str(self.repeat.words());
        }
        text
    }
}

/// The reminders (at most [`Reminders::MAX`]), as saved in `reminders.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reminders {
    #[serde(default)]
    next_id: u32,
    #[serde(default)]
    reminders: Vec<Reminder>,
}

impl Reminders {
    pub const MAX: usize = 32;

    /// Sets a reminder (replacing one with the same label). A one-off must be in the future; a
    /// repeating one in the past starts at its next time (and a weekdays one on a weekday).
    pub fn add(&mut self, label: &str, at: LocalDateTime, repeat: Repeat, now: LocalDateTime) -> Result<&Reminder, String> {
        let label = Label::try_from(label.to_owned())?;
        let mut reminder = Reminder { id: 0, label, at, repeat };
        if at <= now || (repeat == Repeat::Weekdays && is_weekend(at)) {
            match reminder.next_after(now.max(at.plus_days(-1))) {
                Some(next) if repeat != Repeat::Once => reminder.at = next,
                _ => return Err(format!("{} has already passed", at.describe(true, now.year))),
            }
        }
        self.reminders.retain(|r| !r.label.as_str().eq_ignore_ascii_case(reminder.label.as_str()));
        if self.reminders.len() >= Self::MAX {
            return Err(format!("at most {} reminders; cancel one first", Self::MAX));
        }
        self.next_id = self.next_id.wrapping_add(1).max(1);
        reminder.id = self.next_id;
        self.reminders.push(reminder);
        self.reminders.sort_by_key(|r| r.at);
        Ok(self.reminders.iter().find(|r| r.id == self.next_id).expect("just added"))
    }

    /// Cancels the reminder labelled `label` (or, failing that, the only one whose label contains
    /// it); returns it.
    pub fn cancel(&mut self, label: &str) -> Result<Reminder, String> {
        let at = self.find(label)?;
        Ok(self.reminders.remove(at))
    }

    pub fn cancel_id(&mut self, id: u32) -> Option<Reminder> {
        let at = self.reminders.iter().position(|r| r.id == id)?;
        Some(self.reminders.remove(at))
    }

    fn find(&self, label: &str) -> Result<usize, String> {
        let wanted = label.trim().to_lowercase();
        if let Some(i) = self.reminders.iter().position(|r| r.label.as_str().to_lowercase() == wanted) {
            return Ok(i);
        }
        let partial: Vec<usize> =
            (0..self.reminders.len()).filter(|&i| self.reminders[i].label.as_str().to_lowercase().contains(&wanted)).collect();
        match partial.as_slice() {
            [i] => Ok(*i),
            [] => Err(format!("no reminder called {label:?}")),
            many => Err(format!(
                "{label:?} matches several reminders: {}",
                many.iter().map(|&i| self.reminders[i].label.as_str()).collect::<Vec<_>>().join(", ")
            )),
        }
    }

    /// Fires every reminder due at `now`: one-offs are removed, repeating ones move to their next
    /// time (missed repeats don't pile up). Returns what fired.
    pub fn fire_due(&mut self, now: LocalDateTime) -> Vec<Reminder> {
        let mut fired = Vec::new();
        self.reminders.retain_mut(|r| {
            if r.at > now {
                return true;
            }
            fired.push(r.clone());
            match r.next_after(now) {
                Some(next) => {
                    r.at = next;
                    true
                }
                None => false,
            }
        });
        self.reminders.sort_by_key(|r| r.at);
        fired
    }

    /// Soonest first.
    pub fn iter(&self) -> impl Iterator<Item = &Reminder> {
        self.reminders.iter()
    }

    pub fn is_empty(&self) -> bool {
        self.reminders.is_empty()
    }

    pub fn next(&self) -> Option<&Reminder> {
        self.reminders.first()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> LocalDateTime {
        LocalDateTime::parse(text).unwrap()
    }

    #[test]
    fn dates_parse_validate_and_count() {
        assert_eq!(at("2026-11-02T09:00:30").to_string(), "2026-11-02 09:00");
        assert!(LocalDateTime::parse("2026-02-29 09:00").is_none(), "not a leap year");
        assert!(LocalDateTime::parse("2028-02-29 09:00").is_some());
        assert!(LocalDateTime::parse("2026-13-01 09:00").is_none());
        assert!(LocalDateTime::parse("2026-11-02 24:00").is_none());
        assert!(LocalDateTime::parse("Monday 9am").is_none());
        assert_eq!(at("2026-10-30 12:00").weekday(), 5, "a Friday");
        assert_eq!(at("2000-01-01 00:00").weekday(), 6, "a Saturday");
        assert_eq!(at("2026-12-31 23:59").plus_days(1).to_string(), "2027-01-01 23:59");
        assert_eq!(at("2028-02-28 08:00").plus_days(1).to_string(), "2028-02-29 08:00");
        assert_eq!(at("2026-03-01 08:00").plus_days(-1).to_string(), "2026-02-28 08:00");
        assert_eq!(at("2026-11-01 00:05").minutes_since(at("2026-10-31 23:50")), 15);
        assert_eq!(at("2026-11-02 09:00").describe(true, 2026), "Monday, November 2 at 9:00");
        assert_eq!(at("2027-01-04 15:05").describe(false, 2026), "Monday, January 4, 2027 at 3:05 PM");
        assert_eq!(serde_json::to_string(&at("2026-11-02 09:00")).unwrap(), "\"2026-11-02 09:00\"");
    }

    #[test]
    fn days_parse_and_read_relative_to_today() {
        let day = |text: &str| LocalDate::parse(text).unwrap();
        let today = day("2026-11-02");
        assert_eq!(day(" 2026-11-06 ").to_string(), "2026-11-06");
        assert!(LocalDate::parse("2026-02-29").is_none());
        assert!(LocalDate::parse("2026-11-06 09:00").is_none());
        assert!(LocalDate::parse("Friday").is_none());
        assert_eq!(at("2026-11-02 23:59").date(), today);
        assert_eq!(day("2026-11-06").weekday(), 5);
        assert_eq!(day("2026-11-06").days_from(today), 4);
        assert_eq!(day("2026-11-06").at(9, 0), Some(at("2026-11-06 09:00")));
        assert_eq!(today.describe(today), "today");
        assert_eq!(day("2026-11-03").describe(today), "tomorrow");
        assert_eq!(day("2026-11-01").describe(today), "yesterday");
        assert_eq!(day("2026-11-06").describe(today), "Fri Nov 6");
        assert_eq!(day("2027-01-04").describe(today), "Mon Jan 4, 2027");
        assert_eq!(serde_json::to_string(&today).unwrap(), "\"2026-11-02\"");
        assert_eq!(serde_json::from_str::<LocalDate>("\"2026-11-06\"").unwrap(), day("2026-11-06"));
        assert!(serde_json::from_str::<LocalDate>("\"next Friday\"").is_err());
    }

    #[test]
    fn repeats_move_on_and_one_offs_go() {
        let now = at("2026-10-30 17:00"); // a Friday
        let mut list = Reminders::default();
        list.add("Call Jessie", at("2026-11-02 09:00"), Repeat::Once, now).unwrap();
        list.add("Standup", at("2026-10-30 09:30"), Repeat::Weekdays, now).unwrap();
        list.add("Bins", at("2026-10-29 19:00"), Repeat::Weekly, now).unwrap();
        list.add("Pills", at("2026-10-30 08:00"), Repeat::Daily, now).unwrap();
        assert!(list.add("Too late", at("2026-10-30 16:00"), Repeat::Once, now).is_err());
        let shown = |list: &Reminders| list.iter().map(|r| format!("{} {}", r.label.as_str(), r.at)).collect::<Vec<_>>();
        assert_eq!(shown(&list), [
            "Pills 2026-10-31 08:00",
            "Call Jessie 2026-11-02 09:00",
            "Standup 2026-11-02 09:30",
            "Bins 2026-11-05 19:00",
        ]);
        // Monday 9:40, after the device was off all weekend: each fires once.
        let fired: Vec<String> = list.fire_due(at("2026-11-02 09:40")).into_iter().map(|r| r.label.0).collect();
        assert_eq!(fired, ["Pills", "Call Jessie", "Standup"]);
        assert_eq!(shown(&list), ["Pills 2026-11-03 08:00", "Standup 2026-11-03 09:30", "Bins 2026-11-05 19:00"]);
        // A weekdays reminder set for a Saturday starts on Monday; same label replaces.
        list.add("standup", at("2026-11-07 09:00"), Repeat::Weekdays, now).unwrap();
        assert_eq!(list.iter().filter(|r| r.label.as_str().eq_ignore_ascii_case("standup")).count(), 1);
        assert_eq!(list.iter().find(|r| r.label.as_str() == "standup").unwrap().at.to_string(), "2026-11-09 09:00");
        assert_eq!(list.cancel("pill").unwrap().label.as_str(), "Pills");
        assert!(list.cancel("nothing").is_err());
        let json = serde_json::to_string(&list).unwrap();
        assert_eq!(serde_json::from_str::<Reminders>(&json).unwrap(), list);
        assert_eq!(
            list.next().unwrap().describe(false, 2026),
            "Bins: Thursday, November 5 at 7:00 PM, every week"
        );
    }
}
