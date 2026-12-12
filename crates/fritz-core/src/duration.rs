//! Durations as people write them, like `500ms`, `5s` or `2m`.

use std::time::Duration;

/// The longest duration [`parse`] accepts.
pub const LONGEST: Duration = Duration::from_hours(1);

/// Parses a duration like `500ms`, `5s` or `2m`; a bare number is seconds.
/// It has to be between 1 ms and [`LONGEST`].
///
/// # Errors
///
/// A message for people if the text is no such duration.
pub fn parse(value: &str) -> Result<Duration, String> {
    let (number, unit) = value
        .find(|c: char| !c.is_ascii_digit())
        .map_or((value, "s"), |i| value.split_at(i));
    let number: u64 = number
        .parse()
        .map_err(|_| format!("{value:?} is not a duration like 5s"))?;
    let duration = match unit {
        "ms" => Duration::from_millis(number),
        "s" => Duration::from_secs(number),
        "m" => Duration::from_secs(number.saturating_mul(60)),
        _ => return Err(format!("{value:?} has an unknown unit, use ms, s or m")),
    };
    if duration.is_zero() || duration > LONGEST {
        return Err(format!("{value:?} is not between 1ms and 1h"));
    }
    Ok(duration)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_durations() {
        assert_eq!(parse("10ms"), Ok(Duration::from_millis(10)));
        assert_eq!(parse("5s"), Ok(Duration::from_secs(5)));
        assert!(parse("18446744073709551615m").is_err());
        assert_eq!(parse("7"), Ok(Duration::from_secs(7)));
        assert_eq!(parse("2m"), Ok(Duration::from_mins(2)));
        assert_eq!(parse("60m"), Ok(LONGEST));
        for wrong in ["", "s", "5h", "0s", "61m", "-1s"] {
            assert!(parse(wrong).is_err(), "{wrong}");
        }
    }
}
