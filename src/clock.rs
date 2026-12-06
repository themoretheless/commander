//! Wall-clock readings as Unix-epoch offsets; a clock set before the epoch reads as zero.

use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

pub fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis())
}

/// A timestamp with the recorded numeric offset retained for route exports.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OffsetTimestamp {
    pub instant: jiff::Timestamp,
    offset: jiff::tz::Offset,
}

impl OffsetTimestamp {
    pub fn parse(text: &str) -> Option<Self> {
        // Temporal also accepts basic ISO forms and zone annotations. Search and
        // route imports promise an explicit RFC 3339 offset and explicit seconds.
        static RFC3339: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"\A[0-9]{4}-[0-9]{2}-[0-9]{2}[Tt ][0-9]{2}:[0-9]{2}:[0-5][0-9](?:\.[0-9]+)?(?:[Zz]|[+-](?:[01][0-9]|2[0-3]):[0-5][0-9])\z").expect("constant RFC 3339 pattern")
        });
        if !RFC3339.is_match(text) {
            return None;
        }
        // Longer RFC 3339 fractions retain the first nine digits in stored
        // timestamps. Keep the offset when trimming sub-nanosecond digits.
        let shortened;
        let text = if text.as_bytes().get(19) == Some(&b'.') {
            let fraction_end = text[20..].find(|ch: char| !ch.is_ascii_digit())? + 20;
            if fraction_end > 29 {
                shortened = format!("{}{}", &text[..29], &text[fraction_end..]);
                shortened.as_str()
            } else {
                text
            }
        } else {
            text
        };
        let pieces = jiff::fmt::temporal::Pieces::parse(text).ok()?;
        let offset = pieces.to_numeric_offset()?;
        Some(Self {
            instant: offset
                .to_timestamp(pieces.date().to_datetime(pieces.time()?))
                .ok()?,
            offset,
        })
    }

    pub fn to_rfc3339(self) -> String {
        let precision = fractional_digits(self.instant);
        format!(
            "{:.precision$}",
            self.instant.display_with_offset(self.offset)
        )
    }
}

fn fractional_digits(time: jiff::Timestamp) -> usize {
    let nanos = time.subsec_nanosecond().unsigned_abs();
    if nanos == 0 {
        0
    } else if nanos.is_multiple_of(1_000_000) {
        3
    } else if nanos.is_multiple_of(1_000) {
        6
    } else {
        9
    }
}

pub fn precise_utc(time: jiff::Timestamp) -> String {
    let precision = fractional_digits(time);
    format!("{time:.precision$}")
}

pub fn utc_midnight(date: jiff::civil::Date) -> Option<SystemTime> {
    let elapsed = jiff::civil::Date::constant(1970, 1, 1).duration_until(date);
    if elapsed.is_negative() {
        UNIX_EPOCH.checked_sub(elapsed.unsigned_abs())
    } else {
        UNIX_EPOCH.checked_add(elapsed.unsigned_abs())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_preserve_offset_and_truncate_only_subnanosecond_digits() {
        let stamp = OffsetTimestamp::parse("1970-01-01T01:29:59.999000123987+01:30").unwrap();
        assert_eq!(stamp.to_rfc3339(), "1970-01-01T01:29:59.999000123+01:30");
        assert_eq!(precise_utc(stamp.instant), "1969-12-31T23:59:59.999000123Z");
        for invalid in [
            "2020-01-01T12:00:00+24:00",
            "2020-01-01T12:00:00",
            "2020-01-01T12:00:00Z[UTC]",
        ] {
            assert!(OffsetTimestamp::parse(invalid).is_none());
        }
    }
}
