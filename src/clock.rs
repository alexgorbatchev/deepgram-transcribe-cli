//! Local time, as it is stored and shown in job history.

use chrono::{DateTime, FixedOffset};
use jiff::{Timestamp, ZonedDateTime, tz::TimeZone};

/// The current time in the system's time zone, or in UTC when it has none.
pub fn now() -> ZonedDateTime {
    Timestamp::now().to_zoned_datetime(TimeZone::try_system().unwrap_or(TimeZone::UTC))
}

/// The timestamp a job record stores for a moment.
pub fn stored(moment: &ZonedDateTime) -> Option<DateTime<FixedOffset>> {
    let timestamp = moment.timestamp();
    let nanosecond = u32::try_from(timestamp.subsec_nanosecond()).ok()?;
    let offset = FixedOffset::east_opt(moment.offset().seconds())?;
    Some(DateTime::from_timestamp(timestamp.as_second(), nanosecond)?.with_timezone(&offset))
}

/// Formats a stored timestamp at the offset it was stored with. The zone is named
/// when the offset is the local one or UTC, and numeric otherwise.
pub fn shown(timestamp: &DateTime<FixedOffset>, zone: &TimeZone, with_zone: bool) -> String {
    if !with_zone {
        return timestamp.format("%Y-%m-%d").to_string();
    }
    let offset = timestamp.offset().local_minus_utc();
    let name = if offset == 0 {
        "UTC".to_owned()
    } else {
        Timestamp::from_second(timestamp.timestamp())
            .ok()
            .map(|moment| moment.to_zoned_datetime(zone.clone()))
            .filter(|local| local.offset().seconds() == offset)
            .map_or_else(
                || timestamp.format("%z").to_string(),
                |local| local.strftime("%Z").to_string(),
            )
    };
    format!("{} {name}", timestamp.format("%Y-%m-%d %H:%M:%S"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_moments_keep_their_offset_and_name_the_local_zone() {
        let zone = TimeZone::get("America/Los_Angeles").unwrap();
        let moment = "2026-07-14T18:00:00.25Z"
            .parse::<Timestamp>()
            .unwrap()
            .to_zoned_datetime(zone.clone());
        let record = stored(&moment).unwrap();
        assert_eq!(record.to_rfc3339(), "2026-07-14T11:00:00.250-07:00");
        assert_eq!(shown(&record, &zone, false), "2026-07-14");
        assert_eq!(shown(&record, &zone, true), "2026-07-14 11:00:00 PDT");
        assert_eq!(
            shown(&record, &TimeZone::UTC, true),
            "2026-07-14 11:00:00 -0700"
        );
        let utc = DateTime::parse_from_rfc3339("2026-07-14T18:00:00Z").unwrap();
        assert_eq!(shown(&utc, &zone, true), "2026-07-14 18:00:00 UTC");
        assert!(now().timestamp().as_second() > 0);
    }
}
