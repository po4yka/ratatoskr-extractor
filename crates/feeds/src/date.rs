//! Dates of feeds: RFC 3339, RFC 822 and what is written in their place.

/// Reads a date and gives it as RFC 3339 in UTC with whole seconds.
///
/// A time without a zone counts as UTC. The result is `None` for a text that names no real day
/// from 1970 to 2100.
pub(crate) fn to_utc(raw: &str) -> Option<String> {
    let raw = raw.trim();
    // Every known form is shorter, and a longer text is no date.
    if raw.len() > 64 || !raw.is_ascii() {
        return None;
    }
    let moment = iso(raw).or_else(|| spelled(raw))?;
    moment.format()
}

#[derive(Debug, Clone, Copy, Default)]
struct Moment {
    year: i64,
    month: i64,
    day: i64,
    /// Seconds after midnight, before the offset is taken away.
    seconds: i64,
    /// Seconds east of UTC.
    offset: i64,
}

impl Moment {
    fn format(self) -> Option<String> {
        let leap = self.year % 4 == 0 && (self.year % 100 != 0 || self.year % 400 == 0);
        let days = match self.month {
            2 => 28 + i64::from(leap),
            4 | 6 | 9 | 11 => 30,
            1..=12 => 31,
            _ => return None,
        };
        if !(1970..=2100).contains(&self.year) || !(1..=days).contains(&self.day) {
            return None;
        }
        let total =
            days_from_civil(self.year, self.month, self.day) * 86_400 + self.seconds - self.offset;
        let (day, second) = (total.div_euclid(86_400), total.rem_euclid(86_400));
        let (year, month, day_of_month) = civil_from_days(day);
        Some(format!(
            "{year:04}-{month:02}-{day_of_month:02}T{:02}:{:02}:{:02}Z",
            second / 3_600,
            second / 60 % 60,
            second % 60
        ))
    }
}

/// `2024-12-10`, with an optional time after a `T` or a space, and an optional zone.
fn iso(raw: &str) -> Option<Moment> {
    let (date, rest) = raw.split_at_checked(10)?;
    let mut parts = date.split('-');
    let (year, month, day) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || year.len() != 4 {
        return None;
    }
    let mut moment = Moment {
        year: number(year)?,
        month: number(month)?,
        day: number(day)?,
        ..Moment::default()
    };
    let rest = rest.trim_start_matches(['T', 't', ' ']);
    if rest.is_empty() {
        return Some(moment);
    }
    let end = rest
        .find(|ch: char| !ch.is_ascii_digit() && !matches!(ch, ':' | '.' | ','))
        .unwrap_or(rest.len());
    let (time, zone_text) = rest.split_at(end);
    moment.seconds = clock(time)?;
    moment.offset = zone(zone_text.trim()).unwrap_or(0);
    Some(moment)
}

/// `Tue, 10 Dec 2024 10:00:00 +0300` and the same parts in another order.
fn spelled(raw: &str) -> Option<Moment> {
    let mut month = None;
    let mut numbers = Vec::new();
    let mut seconds = None;
    let mut offset = 0;
    let mut afternoon = None;
    for word in raw
        .split([' ', ',', '\t', '\n', '\r'])
        .filter(|word| !word.is_empty())
    {
        if word.contains(':') && !word.starts_with(['+', '-']) {
            seconds = Some(clock(word)?);
        } else if let Some(found) = month_of(word) {
            month = Some(found);
        } else if word.eq_ignore_ascii_case("pm") || word.eq_ignore_ascii_case("am") {
            afternoon = Some(word.eq_ignore_ascii_case("pm"));
        } else if word.bytes().all(|byte| byte.is_ascii_digit()) {
            numbers.push(word);
        } else if let Some(found) = zone(word) {
            offset = found;
        }
        // Anything else is the name of a weekday or a zone that nobody can know.
    }
    let [day, year] = numbers.as_slice() else {
        return None;
    };
    let mut seconds = seconds.unwrap_or(0);
    if let Some(afternoon) = afternoon {
        seconds = seconds % 43_200 + if afternoon { 43_200 } else { 0 };
    }
    let full_year = match (year.len(), number(year)?) {
        (2, short @ 70..) => 1_900 + short,
        (2, short) => 2_000 + short,
        (_, full) => full,
    };
    Some(Moment {
        year: full_year,
        month: month?,
        day: number(day)?,
        seconds,
        offset,
    })
}

/// `10:00` or `10:00:00`, with a fraction that is dropped.
fn clock(raw: &str) -> Option<i64> {
    let whole = raw.split(['.', ',']).next()?;
    let mut parts = whole.split(':');
    let hour = number(parts.next()?)?;
    let minute = number(parts.next()?)?;
    let second = match parts.next() {
        Some(second) => number(second)?,
        None => 0,
    };
    // 60 is a leap second.
    (parts.next().is_none() && hour < 24 && minute < 60 && second <= 60)
        .then_some(hour * 3_600 + minute * 60 + second)
}

fn zone(raw: &str) -> Option<i64> {
    let hours = match raw.to_ascii_uppercase().as_str() {
        "Z" | "UT" | "UTC" | "GMT" => 0,
        "EST" | "CDT" => -5,
        "EDT" => -4,
        "CST" | "MDT" => -6,
        "MST" | "PDT" => -7,
        "PST" => -8,
        "CET" => 1,
        "CEST" => 2,
        "MSK" => 3,
        _ => return numeric_zone(raw),
    };
    Some(hours * 3_600)
}

/// `+0300`, `+03:00` or `+03`.
fn numeric_zone(raw: &str) -> Option<i64> {
    let (sign, digits) = match raw.strip_prefix('-') {
        Some(digits) => (-1, digits),
        None => (1, raw.strip_prefix('+')?),
    };
    let digits = digits.replace(':', "");
    let (hours, minutes) = digits.split_at_checked(2)?;
    let minutes = if minutes.is_empty() {
        0
    } else {
        number(minutes)?
    };
    let hours = number(hours)?;
    (hours <= 14 && minutes < 60).then_some(sign * (hours * 3_600 + minutes * 60))
}

fn month_of(word: &str) -> Option<i64> {
    const NAMES: [&str; 12] = [
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
    ];
    let word = word.trim_end_matches('.').to_ascii_lowercase();
    if word.len() < 3 {
        return None;
    }
    let position = NAMES.iter().position(|name| name.starts_with(&word))?;
    i64::try_from(position + 1).ok()
}

fn number(raw: &str) -> Option<i64> {
    (!raw.is_empty() && raw.len() <= 4 && raw.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| raw.parse().ok())
        .flatten()
}

/// Days from 1970-01-01, by the algorithm of Howard Hinnant for the Gregorian calendar.
const fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The inverse of [`days_from_civil`].
const fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = (shifted_month + 2) % 12 + 1;
    let year = year_of_era + era * 400 + if month <= 2 { 1 } else { 0 };
    (year, month, day)
}
