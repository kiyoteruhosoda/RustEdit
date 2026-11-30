use std::fmt::Write as _;

use time::{Date, Month, OffsetDateTime, PrimitiveDateTime, Time, UtcOffset};

// The parsing rules below reproduce what `chrono` 0.4 accepted before the
// switch to `time` (RUSTSEC-2026-0543: chrono is unmaintained), so a log
// that filtered one way before still filters the same way:
// * `chrono::DateTime::parse_from_rfc3339` for offset-bearing values, and
// * `chrono`'s strftime parser for `%Y-%m-%d %H:%M:%S`,
//   `%Y-%m-%dT%H:%M:%S` and `%Y-%m-%d`.
// One representational difference remains: `time` has no leap seconds, so a
// `:60` second is read as the last nanosecond of `:59`. It still sorts after
// every other instant of that minute, as it did under chrono.

/// Parse a datetime that appeared as a **value in the log**.
///
/// A value without an offset has no timezone information anywhere, so it is
/// read as UTC (`+00:00`). Bare *literals* in a query are NOT parsed here —
/// see [`parse_datetime_literal`] and N-25: they follow the offset of the
/// value they are compared with.
pub fn parse_datetime_relaxed(input: &str) -> Option<OffsetDateTime> {
    match parse_datetime_literal(input)? {
        DateTimeLiteral::Fixed(dt) => Some(dt),
        DateTimeLiteral::Local(naive) => resolve_local(naive, utc()),
    }
}

/// A datetime literal written in a query.
///
/// N-25: the two forms mean different things. `"2026-04-01T00:00:00+09:00"`
/// names an absolute instant; `"2026-04-01"` names a wall-clock reading whose
/// timezone is only decided once we know which side of the log it is compared
/// against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateTimeLiteral {
    /// The literal carried an explicit UTC offset.
    Fixed(OffsetDateTime),
    /// The literal had no offset — resolved against the compared value's
    /// offset at evaluation time.
    Local(PrimitiveDateTime),
}

impl DateTimeLiteral {
    /// Turn the literal into an absolute instant, reading a bare literal in
    /// `offset` — the offset of the log-side value it is being compared with.
    pub fn resolve(self, offset: UtcOffset) -> Option<OffsetDateTime> {
        match self {
            Self::Fixed(dt) => Some(dt),
            Self::Local(naive) => resolve_local(naive, offset),
        }
    }

    /// The instant this literal denotes when nothing constrains its
    /// timezone (display, diagnostics, comparison against a non-datetime).
    pub fn resolve_utc(self) -> Option<OffsetDateTime> {
        self.resolve(utc())
    }
}

/// Parse a datetime literal, remembering whether it carried an offset.
///
/// Accepted forms:
/// * RFC 3339 (`2026-04-01T12:00:00+09:00`, `…Z`) — absolute.
/// * `YYYY-MM-DD HH:MM:SS` — wall clock.
/// * `YYYY-MM-DD` — wall clock, midnight at the START of that day.
pub fn parse_datetime_literal(input: &str) -> Option<DateTimeLiteral> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }

    if let Some(dt) = parse_rfc3339(s) {
        return Some(DateTimeLiteral::Fixed(dt));
    }

    if let Some(dt) = parse_wall_clock(s, b' ') {
        return Some(DateTimeLiteral::Local(dt));
    }

    // `2026-04-01T12:00:00` — ISO shape without an offset. RFC 3339 rejects
    // it (no offset), but it is the spelling most log tooling emits.
    if let Some(dt) = parse_wall_clock(s, b'T') {
        return Some(DateTimeLiteral::Local(dt));
    }

    if let Some(d) = parse_date(s) {
        return Some(DateTimeLiteral::Local(d.midnight()));
    }

    None
}

/// The offset a datetime value carries, for resolving a bare literal
/// against it (N-25). Non-datetime values have none.
pub fn offset_of(value: &crate::types::TypedValue) -> Option<UtcOffset> {
    match value {
        crate::types::TypedValue::DateTime(dt) => Some(dt.offset()),
        _ => None,
    }
}

fn resolve_local(naive: PrimitiveDateTime, offset: UtcOffset) -> Option<OffsetDateTime> {
    Some(naive.assume_offset(offset))
}

/// The UTC offset (`+00:00`), used when nothing else decides the timezone.
pub fn utc() -> UtcOffset {
    UtcOffset::UTC
}

/// Render a datetime as RFC 3339, in the shape `chrono`'s `to_rfc3339` used:
/// the value's own offset as `±HH:MM` (never `Z`), and fractional seconds
/// only when non-zero, as 3, 6 or 9 digits — whichever is shortest exact.
pub fn format_rfc3339(dt: &OffsetDateTime) -> String {
    let mut out = String::with_capacity(32);
    let year = dt.year();
    if (0..=9999).contains(&year) {
        let _ = write!(out, "{year:04}");
    } else {
        // ISO 8601 requires an explicit sign outside 0000..=9999.
        let _ = write!(out, "{year:+05}");
    }
    let _ = write!(
        out,
        "-{:02}-{:02}T{:02}:{:02}:{:02}",
        u8::from(dt.month()),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second()
    );
    let nano = dt.nanosecond();
    if nano.is_multiple_of(1_000_000) {
        if nano != 0 {
            let _ = write!(out, ".{:03}", nano / 1_000_000);
        }
    } else if nano.is_multiple_of(1_000) {
        let _ = write!(out, ".{:06}", nano / 1_000);
    } else {
        let _ = write!(out, ".{nano:09}");
    }
    let minutes = dt.offset().whole_minutes();
    let sign = if minutes < 0 { '-' } else { '+' };
    let minutes = minutes.unsigned_abs();
    let _ = write!(out, "{sign}{:02}:{:02}", minutes / 60, minutes % 60);
    out
}

/// Nanoseconds that stand in for a leap second (`:60`), which `time` cannot
/// represent: the last instant of second `:59`.
const LEAP_SECOND_NANOS: u32 = 999_999_999;

/// Build a time of day, reading second 60 as a leap second.
fn time_of_day(hour: i64, minute: i64, second: i64, nano: u32) -> Option<Time> {
    let hour = u8::try_from(hour).ok()?;
    let minute = u8::try_from(minute).ok()?;
    let (second, nano) = match second {
        60 => (59, LEAP_SECOND_NANOS),
        s => (u8::try_from(s).ok()?, nano),
    };
    Time::from_hms_nano(hour, minute, second, nano).ok()
}

fn calendar_date(year: i64, month: i64, day: i64) -> Option<Date> {
    let year = i32::try_from(year).ok()?;
    let month = Month::try_from(u8::try_from(month).ok()?).ok()?;
    let day = u8::try_from(day).ok()?;
    Date::from_calendar_date(year, month, day).ok()
}

/// RFC 3339 with an offset, as `chrono::DateTime::parse_from_rfc3339` read
/// it: a fixed `YYYY-MM-DD` / `HH:MM:SS` layout, `T`, `t` or a space between
/// date and time, any number of fractional digits (the first nine count),
/// and `Z`, `z` or `±HH:MM` (also U+2212 MINUS SIGN) with |offset| < 24h.
fn parse_rfc3339(s: &str) -> Option<OffsetDateTime> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let digit = |i: usize| b[i].is_ascii_digit().then(|| i64::from(b[i] - b'0'));
    let pair = |i: usize| Some(digit(i)? * 10 + digit(i + 1)?);

    let year = pair(0)? * 100 + pair(2)?;
    if b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let date = calendar_date(year, pair(5)?, pair(8)?)?;
    if !matches!(b[10], b'T' | b't' | b' ') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let (hour, minute, second) = (pair(11)?, pair(14)?, pair(17)?);

    let mut rest = &s[19..];
    let mut nano = 0;
    if let Some(frac) = rest.strip_prefix('.') {
        (rest, nano) = scan_nanosecond(frac)?;
    }
    let time = time_of_day(hour, minute, second, nano)?;

    let (rest, offset_secs) = scan_offset(rest)?;
    if !rest.is_empty() || offset_secs.abs() >= 86_400 {
        return None;
    }
    let offset = UtcOffset::from_whole_seconds(offset_secs).ok()?;
    Some(PrimitiveDateTime::new(date, time).assume_offset(offset))
}

/// One or more fractional-second digits; the first nine are kept, any
/// further digits are skipped.
fn scan_nanosecond(s: &str) -> Option<(&str, u32)> {
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let kept = digits.min(9);
    let value: u32 = s[..kept].parse().ok()?;
    Some((&s[digits..], value * 10u32.pow((9 - kept) as u32)))
}

/// `Z`, `z` or `±HH:MM`, returned as seconds east of UTC.
fn scan_offset(s: &str) -> Option<(&str, i32)> {
    if let Some(rest) = s.strip_prefix(['Z', 'z']) {
        return Some((rest, 0));
    }
    let (negative, rest) = if let Some(r) = s.strip_prefix('+') {
        (false, r)
    } else {
        (true, s.strip_prefix(['-', '\u{2212}'])?)
    };
    let b = rest.as_bytes();
    if b.len() < 5 || b[2] != b':' {
        return None;
    }
    let (h1, h2, m1, m2) = (b[0], b[1], b[3], b[4]);
    if !(h1.is_ascii_digit()
        && h2.is_ascii_digit()
        && (b'0'..=b'5').contains(&m1)
        && m2.is_ascii_digit())
    {
        return None;
    }
    let hours = i32::from((h1 - b'0') * 10 + (h2 - b'0'));
    let minutes = i32::from((m1 - b'0') * 10 + (m2 - b'0'));
    let seconds = hours * 3600 + minutes * 60;
    Some((&rest[5..], if negative { -seconds } else { seconds }))
}

/// `%Y-%m-%d<sep>%H:%M:%S` as `chrono`'s strftime parser read it.
/// `sep` is `b' '` (any run of whitespace, possibly empty) or `b'T'`.
fn parse_wall_clock(s: &str, sep: u8) -> Option<PrimitiveDateTime> {
    let mut c = Cursor(s);
    let date = c.date()?;
    if sep == b' ' {
        c.space();
    } else {
        c.literal(char::from(sep))?;
    }
    let hour = c.number(2)?;
    c.literal(':')?;
    let minute = c.number(2)?;
    c.literal(':')?;
    let second = c.number(2)?;
    c.end()?;
    Some(PrimitiveDateTime::new(
        date,
        time_of_day(hour, minute, second, 0)?,
    ))
}

/// `%Y-%m-%d` as `chrono`'s strftime parser read it.
fn parse_date(s: &str) -> Option<Date> {
    let mut c = Cursor(s);
    let date = c.date()?;
    c.end()?;
    Some(date)
}

/// The subset of `chrono`'s strftime parser the formats above need: each
/// number may be preceded by whitespace and has 1 up to `width` digits; a
/// year may instead carry an explicit sign and then any number of digits.
struct Cursor<'a>(&'a str);

impl Cursor<'_> {
    fn date(&mut self) -> Option<Date> {
        let year = self.year()?;
        self.literal('-')?;
        let month = self.number(2)?;
        self.literal('-')?;
        let day = self.number(2)?;
        calendar_date(year, month, day)
    }

    fn year(&mut self) -> Option<i64> {
        self.0 = self.0.trim_start();
        if let Some(rest) = self.0.strip_prefix('-') {
            self.0 = rest;
            return self.digits(usize::MAX)?.checked_neg();
        }
        if let Some(rest) = self.0.strip_prefix('+') {
            self.0 = rest;
            return self.digits(usize::MAX);
        }
        self.digits(4)
    }

    fn number(&mut self, width: usize) -> Option<i64> {
        self.0 = self.0.trim_start();
        self.digits(width)
    }

    fn digits(&mut self, width: usize) -> Option<i64> {
        let len = self
            .0
            .bytes()
            .take(width)
            .take_while(u8::is_ascii_digit)
            .count();
        if len == 0 {
            return None;
        }
        let mut n = 0i64;
        for b in self.0[..len].bytes() {
            n = n.checked_mul(10)?.checked_add(i64::from(b - b'0'))?;
        }
        self.0 = &self.0[len..];
        Some(n)
    }

    fn literal(&mut self, c: char) -> Option<()> {
        self.0 = self.0.strip_prefix(c)?;
        Some(())
    }

    fn space(&mut self) {
        self.0 = self.0.trim_start();
    }

    fn end(&self) -> Option<()> {
        self.0.is_empty().then_some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_rfc3339() {
        assert!(parse_datetime_relaxed("2026-04-01T12:00:00+09:00").is_some());
    }

    #[test]
    fn parse_legacy_space_separated() {
        assert!(parse_datetime_relaxed("2026-04-01 12:00:00").is_some());
    }

    #[test]
    fn parse_legacy_date_only() {
        assert!(parse_datetime_relaxed("2026-04-01").is_some());
    }

    #[test]
    fn an_offset_bearing_literal_is_absolute() {
        let lit = parse_datetime_literal("2026-04-01T00:00:00+09:00").unwrap();
        assert!(matches!(lit, DateTimeLiteral::Fixed(_)));
        // Resolving against a different offset must NOT move it.
        let jst = UtcOffset::from_whole_seconds(9 * 3600).unwrap();
        let utc_off = UtcOffset::from_whole_seconds(0).unwrap();
        assert_eq!(lit.resolve(jst).unwrap(), lit.resolve(utc_off).unwrap());
    }

    #[test]
    fn a_bare_literal_follows_the_offset_it_is_resolved_in() {
        // N-25: `"2026-04-01"` is midnight IN THE LOG'S timezone, so against
        // a +09:00 log it is 2026-03-31T15:00:00Z, not 2026-04-01T00:00:00Z.
        let lit = parse_datetime_literal("2026-04-01").unwrap();
        let jst = UtcOffset::from_whole_seconds(9 * 3600).unwrap();
        let resolved = lit.resolve(jst).unwrap();
        assert_eq!(format_rfc3339(&resolved), "2026-04-01T00:00:00+09:00");
        assert_eq!(
            resolved.to_offset(UtcOffset::UTC),
            parse_datetime_relaxed("2026-03-31T15:00:00Z")
                .unwrap()
                .to_offset(UtcOffset::UTC)
        );
    }

    #[test]
    fn a_bare_literal_defaults_to_utc_when_nothing_constrains_it() {
        let lit = parse_datetime_literal("2026-04-01 12:00:00").unwrap();
        assert_eq!(
            format_rfc3339(&lit.resolve_utc().unwrap()),
            "2026-04-01T12:00:00+00:00"
        );
    }

    #[test]
    fn iso_without_an_offset_is_a_wall_clock_reading() {
        assert!(matches!(
            parse_datetime_literal("2026-04-01T12:00:00").unwrap(),
            DateTimeLiteral::Local(_)
        ));
    }

    // ── Parity with the chrono-based reader this module replaced ────────

    fn fixed(input: &str) -> String {
        match parse_datetime_literal(input) {
            Some(DateTimeLiteral::Fixed(dt)) => format_rfc3339(&dt),
            other => panic!("{input:?} should be offset-bearing, got {other:?}"),
        }
    }

    fn local(input: &str) -> String {
        match parse_datetime_literal(input) {
            Some(DateTimeLiteral::Local(naive)) => format_rfc3339(&naive.assume_offset(utc())),
            other => panic!("{input:?} should be a wall-clock reading, got {other:?}"),
        }
    }

    #[test]
    fn rfc3339_accepts_lowercase_and_space_separators() {
        assert_eq!(fixed("2026-04-01t12:00:00z"), "2026-04-01T12:00:00+00:00");
        assert_eq!(fixed("2026-04-01T12:00:00Z"), "2026-04-01T12:00:00+00:00");
        assert_eq!(
            fixed("2026-04-01 12:00:00+09:00"),
            "2026-04-01T12:00:00+09:00"
        );
    }

    #[test]
    fn rfc3339_keeps_the_written_offset() {
        assert_eq!(
            fixed("2026-04-01T12:00:00-05:30"),
            "2026-04-01T12:00:00-05:30"
        );
        // U+2212 MINUS SIGN is accepted as a negative sign.
        assert_eq!(
            fixed("2026-04-01T12:00:00\u{2212}05:30"),
            "2026-04-01T12:00:00-05:30"
        );
    }

    #[test]
    fn rfc3339_fractional_seconds_use_the_shortest_exact_width() {
        assert_eq!(
            fixed("2026-04-01T12:00:00.5Z"),
            "2026-04-01T12:00:00.500+00:00"
        );
        assert_eq!(
            fixed("2026-04-01T12:00:00.000250Z"),
            "2026-04-01T12:00:00.000250+00:00"
        );
        assert_eq!(
            fixed("2026-04-01T12:00:00.000000007Z"),
            "2026-04-01T12:00:00.000000007+00:00"
        );
        // Digits past the ninth are skipped, not rounded.
        assert_eq!(
            fixed("2026-04-01T12:00:00.1234567899Z"),
            "2026-04-01T12:00:00.123456789+00:00"
        );
        assert_eq!(
            fixed("2026-04-01T12:00:00.000Z"),
            "2026-04-01T12:00:00+00:00"
        );
    }

    #[test]
    fn rfc3339_rejects_malformed_offsets_and_out_of_range_fields() {
        for input in [
            "2026-04-01T12:00:00+0900",
            "2026-04-01T12:00:00+09",
            "2026-04-01T12:00:00+24:00",
            "2026-04-01T12:00:00+09:60",
            "2026-04-01T12:00:00+09:00 trailing",
            "2026-04-01T12:00:00.Z",
            "2026-04-01T24:00:00Z",
            "2026-02-30T00:00:00Z",
            "2026/04/01T12:00:00Z",
        ] {
            assert_eq!(parse_datetime_literal(input), None, "{input:?}");
        }
    }

    #[test]
    fn wall_clock_forms_accept_unpadded_numbers() {
        assert_eq!(local("2026-4-1"), "2026-04-01T00:00:00+00:00");
        assert_eq!(local("2026-04-01 1:2:3"), "2026-04-01T01:02:03+00:00");
        assert_eq!(local("2026-04-01T1:2:3"), "2026-04-01T01:02:03+00:00");
        assert_eq!(local("2026-04-01   12:00:00"), "2026-04-01T12:00:00+00:00");
    }

    #[test]
    fn wall_clock_forms_reject_what_chrono_rejected() {
        for input in [
            // No fractional seconds without an offset.
            "2026-04-01 12:00:00.5",
            "2026-04-01T12:00:00.5",
            // The ISO separator is case-sensitive without an offset.
            "2026-04-01t12:00:00",
            "2026-04-01 12:00",
            "2026-13-01",
            "2026-04-31",
            "2026-04-01x",
            "20260401",
            "",
            "   ",
        ] {
            assert_eq!(parse_datetime_literal(input), None, "{input:?}");
        }
    }

    #[test]
    fn a_leap_second_sorts_after_the_rest_of_its_minute() {
        let leap = parse_datetime_relaxed("2026-12-31T23:59:60Z").unwrap();
        let before = parse_datetime_relaxed("2026-12-31T23:59:59.999Z").unwrap();
        let after = parse_datetime_relaxed("2027-01-01T00:00:00Z").unwrap();
        assert!(before < leap && leap < after);
        assert!(parse_datetime_relaxed("2026-12-31 23:59:60").is_some());
        assert_eq!(parse_datetime_relaxed("2026-12-31T23:59:61Z"), None);
    }

    #[test]
    fn the_same_instant_in_two_offsets_compares_equal() {
        let jst = parse_datetime_relaxed("2026-04-01T09:00:00+09:00").unwrap();
        let utc = parse_datetime_relaxed("2026-04-01T00:00:00Z").unwrap();
        assert_eq!(jst, utc);
        assert_eq!(
            crate::types::TypedValue::DateTime(jst),
            crate::types::TypedValue::DateTime(utc)
        );
        // Each keeps its own offset for display.
        assert_eq!(format_rfc3339(&jst), "2026-04-01T09:00:00+09:00");
        assert_eq!(
            offset_of(&crate::types::TypedValue::DateTime(jst))
                .unwrap()
                .whole_hours(),
            9
        );
    }

    #[test]
    fn surrounding_whitespace_is_ignored() {
        assert_eq!(
            parse_datetime_literal("  2026-04-01T12:00:00Z \n"),
            parse_datetime_literal("2026-04-01T12:00:00Z")
        );
    }
}
