//! HTTP caching helpers shared by filesystem and asset serving: validators,
//! RFC 9110 conditional request evaluation, and HTTP-date handling.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use http::{HeaderMap, HeaderValue, Method, header};

use crate::error::{WebError, WebResult};
use crate::response::{Results, WebResponse};

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Cache validators and policy for one representation.
pub(crate) struct Validators<'a> {
    pub(crate) etag: Option<&'a str>,
    pub(crate) last_modified: Option<SystemTime>,
    pub(crate) cache_control: Option<&'a str>,
}

impl Validators<'_> {
    /// Evaluates `If-None-Match` / `If-Modified-Since` per RFC 9110 §13.2.2.
    ///
    /// Returns `true` when the request should be answered with
    /// `304 Not Modified`. Only `GET` and `HEAD` are considered.
    pub(crate) fn is_not_modified(&self, method: &Method, headers: &HeaderMap) -> bool {
        if method != Method::GET && method != Method::HEAD {
            return false;
        }

        let mut if_none_match = headers.get_all(header::IF_NONE_MATCH).iter().peekable();
        if if_none_match.peek().is_some() {
            // If-None-Match takes precedence; If-Modified-Since is ignored.
            return if_none_match.any(|value| {
                value
                    .to_str()
                    .is_ok_and(|value| none_match_contains(value, self.etag))
            });
        }

        let Some(last_modified) = self.last_modified else {
            return false;
        };
        let mut values = headers.get_all(header::IF_MODIFIED_SINCE).iter();
        let (Some(value), None) = (values.next(), values.next()) else {
            return false;
        };
        let Some(since) = value.to_str().ok().and_then(parse_http_date) else {
            return false;
        };

        truncate_to_secs(last_modified) <= since
    }

    /// Writes `ETag`, `Last-Modified`, and `Cache-Control` headers.
    pub(crate) fn apply(&self, headers: &mut HeaderMap) -> WebResult<()> {
        if let Some(etag) = self.etag {
            headers.insert(header::ETAG, header_value(etag)?);
        }
        if let Some(last_modified) = self.last_modified {
            headers.insert(
                header::LAST_MODIFIED,
                header_value(&format_http_date(last_modified))?,
            );
        }
        if let Some(cache_control) = self.cache_control {
            headers.insert(header::CACHE_CONTROL, header_value(cache_control)?);
        }
        Ok(())
    }

    /// Builds a bodiless `304 Not Modified` response carrying the validators.
    pub(crate) fn not_modified(&self) -> WebResult<WebResponse> {
        let mut response = Results::not_modified();
        self.apply(response.headers_mut())?;
        Ok(response)
    }
}

fn header_value(value: &str) -> WebResult<HeaderValue> {
    HeaderValue::from_str(value).map_err(|error| WebError::Internal(error.to_string()))
}

/// Weak comparison of `etag` against an `If-None-Match` field value.
fn none_match_contains(value: &str, etag: Option<&str>) -> bool {
    let value = value.trim();
    if value == "*" {
        return true;
    }
    let Some(target) = etag.and_then(opaque_tag) else {
        return false;
    };

    let mut rest = value;
    loop {
        rest = rest.trim_start_matches(|c: char| c == ',' || c.is_ascii_whitespace());
        if rest.is_empty() {
            return false;
        }
        let candidate = rest.strip_prefix("W/").unwrap_or(rest);
        let Some(after_quote) = candidate.strip_prefix('"') else {
            return false;
        };
        let Some(end) = after_quote.find('"') else {
            return false;
        };
        if &after_quote[..end] == target {
            return true;
        }
        rest = &after_quote[end + 1..];
    }
}

fn opaque_tag(etag: &str) -> Option<&str> {
    etag.strip_prefix("W/")
        .unwrap_or(etag)
        .strip_prefix('"')?
        .strip_suffix('"')
}

pub(crate) fn truncate_to_secs(time: SystemTime) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(unix_secs(time))
}

fn unix_secs(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    out
}

/// Formats `time` as an IMF-fixdate (`Sun, 06 Nov 1994 08:49:37 GMT`).
pub(crate) fn format_http_date(time: SystemTime) -> String {
    let secs = unix_secs(time);
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let (year, month, day) = civil_from_days(days as i64);
    let weekday = WEEKDAYS[((days + 4) % 7) as usize];

    format!(
        "{weekday}, {day:02} {} {year:04} {:02}:{:02}:{:02} GMT",
        MONTHS[month as usize - 1],
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Parses IMF-fixdate, obsolete RFC 850, and asctime HTTP dates.
pub(crate) fn parse_http_date(value: &str) -> Option<SystemTime> {
    let parts: Vec<&str> = value.split_ascii_whitespace().collect();
    let (day, month, year, time) = match parts.as_slice() {
        [weekday, day, month, year, time, "GMT"] if weekday.ends_with(',') => (
            parse_digits(day, 2)?,
            parse_month(month)?,
            i64::from(parse_digits(year, 4)?),
            *time,
        ),
        [weekday, date, time, "GMT"] if weekday.ends_with(',') => {
            let mut fields = date.split('-');
            let (Some(day), Some(month), Some(year), None) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                return None;
            };
            let year = i64::from(parse_digits(year, 2)?);
            let year = if year < 70 { 2000 + year } else { 1900 + year };
            (parse_digits(day, 2)?, parse_month(month)?, year, *time)
        }
        [_weekday, month, day, time, year] => {
            let day = if day.len() == 1 {
                parse_digits(day, 1)?
            } else {
                parse_digits(day, 2)?
            };
            (
                day,
                parse_month(month)?,
                i64::from(parse_digits(year, 4)?),
                *time,
            )
        }
        _ => return None,
    };

    let mut clock = time.split(':');
    let (Some(hour), Some(minute), Some(second), None) =
        (clock.next(), clock.next(), clock.next(), clock.next())
    else {
        return None;
    };
    let (hour, minute, second) = (
        parse_digits(hour, 2)?,
        parse_digits(minute, 2)?,
        parse_digits(second, 2)?,
    );

    if !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 || year < 1970 {
        return None;
    }

    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + i64::from(hour * 3600 + minute * 60 + second);
    u64::try_from(secs)
        .ok()
        .map(|secs| UNIX_EPOCH + Duration::from_secs(secs))
}

fn parse_digits(value: &str, len: usize) -> Option<u32> {
    if value.len() != len || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

fn parse_month(value: &str) -> Option<u32> {
    MONTHS
        .iter()
        .position(|month| *month == value)
        .map(|index| index as u32 + 1)
}

// Howard Hinnant's civil calendar algorithms.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month as u32, day as u32)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let month = i64::from(month);
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_and_parses_http_dates() {
        let time = UNIX_EPOCH + Duration::from_secs(784_111_777);
        assert_eq!(format_http_date(time), "Sun, 06 Nov 1994 08:49:37 GMT");
        assert_eq!(parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"), Some(time));
        assert_eq!(
            parse_http_date("Sunday, 06-Nov-94 08:49:37 GMT"),
            Some(time)
        );
        assert_eq!(parse_http_date("Sun Nov  6 08:49:37 1994"), Some(time));
        assert_eq!(
            format_http_date(UNIX_EPOCH),
            "Thu, 01 Jan 1970 00:00:00 GMT"
        );
        assert_eq!(
            format_http_date(UNIX_EPOCH + Duration::from_secs(951_782_400)),
            "Tue, 29 Feb 2000 00:00:00 GMT"
        );
        assert_eq!(parse_http_date("not a date"), None);
        assert_eq!(parse_http_date("Sun, 06 Nov 1994 25:49:37 GMT"), None);
        assert_eq!(parse_http_date("Sun, 06 Foo 1994 08:49:37 GMT"), None);
    }

    #[test]
    fn round_trips_many_dates() {
        for secs in (0..4_102_444_800u64).step_by(86_400 * 37 + 3_601) {
            let time = UNIX_EPOCH + Duration::from_secs(secs);
            assert_eq!(parse_http_date(&format_http_date(time)), Some(time));
        }
    }

    #[test]
    fn if_none_match_uses_weak_comparison() {
        let etag = Some("\"abc\"");
        assert!(none_match_contains("\"abc\"", etag));
        assert!(none_match_contains("W/\"abc\"", etag));
        assert!(none_match_contains("\"x\", W/\"abc\"", etag));
        assert!(none_match_contains("*", etag));
        assert!(none_match_contains("*", None));
        assert!(!none_match_contains("\"abcd\"", etag));
        assert!(!none_match_contains("abc", etag));
        assert!(!none_match_contains("\"abc\"", None));
        assert!(none_match_contains("\"abc\"", Some("W/\"abc\"")));
        assert!(none_match_contains("\"a,b\", \"c\"", Some("\"c\"")));
    }
}
