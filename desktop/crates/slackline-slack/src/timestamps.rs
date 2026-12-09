//! Slack timestamps: `seconds.fraction` text, kept at full precision.

use chrono::{DateTime, Utc};

/// Parses a Slack `ts`. Returns `None` for anything malformed or non-positive.
pub fn parse_ts(ts: &str) -> Option<DateTime<Utc>> {
    let (seconds, fraction) = ts.split_once('.')?;
    if !seconds.bytes().all(|b| b.is_ascii_digit()) || fraction.is_empty() || fraction.len() > 9 {
        return None;
    }
    let seconds: i64 = seconds.parse().ok()?;
    if seconds <= 0 || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut nanos = fraction.to_string();
    while nanos.len() < 9 {
        nanos.push('0');
    }
    DateTime::<Utc>::from_timestamp(seconds, nanos.parse().ok()?)
}

/// The current time in Slack's timestamp format.
pub fn now_ts() -> String {
    let now = Utc::now();
    format!("{}.{:06}", now.timestamp(), now.timestamp_subsec_micros())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_parse_at_sub_second_precision() {
        let at = parse_ts("1700000000.123456").unwrap();
        assert_eq!(at.timestamp(), 1_700_000_000);
        assert_eq!(at.timestamp_subsec_nanos(), 123_456_000);
        assert_eq!(
            parse_ts("1700000000.1").unwrap().timestamp_subsec_nanos(),
            100_000_000
        );
        assert_eq!(
            parse_ts("1700000000.000000001")
                .unwrap()
                .timestamp_subsec_nanos(),
            1
        );
    }

    #[test]
    fn malformed_timestamps_are_rejected() {
        for bad in [
            "",
            "1700000000",
            "1700000000.",
            ".5",
            "0.5",
            "-1.5",
            "1e9.5",
            "1700000000.1234567890",
            "1700000000.12a",
            "abc.def",
            " 1700000000.5",
        ] {
            assert!(parse_ts(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn now_has_the_same_shape() {
        let now = now_ts();
        assert!(parse_ts(&now).is_some(), "{now}");
        assert_eq!(now.split('.').next().unwrap().len(), 10);
    }
}
