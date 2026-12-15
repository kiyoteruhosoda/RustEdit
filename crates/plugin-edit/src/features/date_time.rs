//! Today's date and the time of day at the cursor, with Excel's keys: Ctrl+; and
//! Ctrl+Shift+;.

use desk_shell::{CommandSpec, Cx, Plugin, PluginInfo, Shortcut};
use desk_ui::icons;
use egui::{Key, Modifiers};
use time::OffsetDateTime;

use crate::document::TextDocument;

/// `2026/12/15`, as Excel puts it in on a Japanese system.
#[must_use]
pub fn format_date(at: OffsetDateTime) -> String {
    format!(
        "{:04}/{:02}/{:02}",
        at.year(),
        u8::from(at.month()),
        at.day()
    )
}

/// `09:05`: 24-hour, without seconds.
#[must_use]
pub fn format_time(at: OffsetDateTime) -> String {
    format!("{:02}:{:02}", at.hour(), at.minute())
}

/// Now, in the computer's own time zone. UTC when the zone cannot be read.
fn now() -> OffsetDateTime {
    let local = OffsetDateTime::now_local();
    local.unwrap_or_else(|_| OffsetDateTime::now_utc())
}

#[derive(Default)]
pub struct DateTimePlugin;

impl DateTimePlugin {
    pub fn new() -> Self {
        Self
    }
}

impl Plugin for DateTimePlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "date-time",
            name: "Insert date and time",
            description: "Ctrl+; puts in today's date, Ctrl+Shift+; the time, as in Excel.",
            default_enabled: true,
            required: false,
        }
    }

    fn commands(&self) -> Vec<CommandSpec> {
        let ctrl_shift = Modifiers::COMMAND.plus(Modifiers::SHIFT);
        vec![
            CommandSpec::new("datetime.date", "Insert date")
                .icon(icons::CALENDAR)
                .menu("Edit")
                .shortcut(Shortcut::ctrl(Key::Semicolon).at_position()),
            CommandSpec::new("datetime.time", "Insert time")
                .icon(icons::CLOCK)
                .menu("Edit")
                .shortcut(Shortcut::new(ctrl_shift, Key::Semicolon).at_position()),
        ]
    }

    fn applies(&self, _id: &str, cx: &mut Cx<'_>) -> bool {
        cx.document::<TextDocument>().is_some()
    }

    /// In place of the selection, if there is one.
    fn run_command(&mut self, id: &str, cx: &mut Cx<'_>) {
        let text = match id {
            "datetime.date" => format_date(now()),
            "datetime.time" => format_time(now()),
            _ => return,
        };
        if let Some(doc) = cx.document::<TextDocument>() {
            doc.replace_selection(&text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::{Date, Month, PrimitiveDateTime, Time, UtcOffset};

    fn at(y: i32, m: Month, d: u8, h: u8, min: u8) -> OffsetDateTime {
        let date = Date::from_calendar_date(y, m, d).unwrap();
        let time = Time::from_hms(h, min, 59).unwrap();
        let tokyo = UtcOffset::from_hms(9, 0, 0).unwrap();
        PrimitiveDateTime::new(date, time).assume_offset(tokyo)
    }

    #[test]
    fn the_date_is_year_month_day_with_slashes() {
        assert_eq!(
            format_date(at(2026, Month::December, 15, 0, 0)),
            "2026/12/15"
        );
        assert_eq!(format_date(at(2027, Month::January, 5, 0, 0)), "2027/01/05");
    }

    #[test]
    fn the_time_is_24_hour_without_seconds() {
        assert_eq!(format_time(at(2026, Month::December, 15, 9, 5)), "09:05");
        assert_eq!(format_time(at(2026, Month::December, 15, 23, 59)), "23:59");
        assert_eq!(format_time(at(2026, Month::December, 15, 0, 0)), "00:00");
    }
}
