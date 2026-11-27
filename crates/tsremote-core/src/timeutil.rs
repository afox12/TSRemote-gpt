//! Small helpers around wall-clock time.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use time::format_description::BorrowedFormatItem;
use time::macros::format_description;
use time::{OffsetDateTime, UtcOffset};

const DISPLAY_FORMAT: &[BorrowedFormatItem<'static>] =
    format_description!("[year]-[month]-[day] [hour]:[minute]:[second]");

/// Seconds since the Unix epoch.
pub fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs()
}

/// Milliseconds since the Unix epoch.
pub fn unix_now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_millis() as u64
}

/// Local UTC offset of this machine, falling back to UTC when it cannot be
/// determined.
pub fn local_offset() -> UtcOffset {
    UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC)
}

/// Formats a Unix timestamp (seconds) in local time as `YYYY-MM-DD HH:MM:SS`.
/// Returns `"-"` for zero, which is used throughout the project as "never".
pub fn format_unix_local(secs: u64) -> String {
    if secs == 0 {
        return "-".to_owned();
    }
    let Ok(utc) = OffsetDateTime::from_unix_timestamp(secs as i64) else {
        return "-".to_owned();
    };
    utc.to_offset(local_offset())
        .format(DISPLAY_FORMAT)
        .unwrap_or_else(|_| "-".to_owned())
}

/// Formats a duration as a compact human readable string (`1h 02m`, `35s`, `120 ms`).
pub fn format_duration(d: Duration) -> String {
    let secs = d.as_secs();
    if secs >= 3600 {
        format!("{}h {:02}m", secs / 3600, (secs % 3600) / 60)
    } else if secs >= 60 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else if secs >= 1 {
        format!("{secs}s")
    } else {
        format!("{} ms", d.as_millis())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn now_is_after_2026() {
        assert!(unix_now_secs() > 1_767_225_600); // 2026-01-01T00:00:00Z
        assert!(unix_now_millis() / 1000 >= unix_now_secs() - 1);
    }

    #[test]
    fn zero_formats_as_dash() {
        assert_eq!(format_unix_local(0), "-");
    }

    #[test]
    fn formats_known_timestamp() {
        let text = format_unix_local(1_767_225_600);
        assert_eq!(text.len(), 19, "unexpected format: {text}");
        assert!(text.starts_with("2026-01-01") || text.starts_with("2025-12-31"));
    }

    #[test]
    fn duration_formatting() {
        assert_eq!(format_duration(Duration::from_millis(120)), "120 ms");
        assert_eq!(format_duration(Duration::from_secs(35)), "35s");
        assert_eq!(format_duration(Duration::from_secs(125)), "2m 05s");
        assert_eq!(format_duration(Duration::from_secs(3725)), "1h 02m");
    }
}
