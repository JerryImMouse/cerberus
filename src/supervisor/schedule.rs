//! `restart_schedule`: a cron expression in the daemon's local time.

use chrono::{DateTime, TimeZone};
use croner::Cron;

pub(super) fn parse(expr: &str) -> Option<Cron> {
    expr.parse().ok() // validated when the config was loaded
}

/// Whether a scheduled time fell in (prev, now]. A clock that jumped ahead fires once.
pub(super) fn due<Tz: TimeZone>(cron: &Cron, prev: &DateTime<Tz>, now: &DateTime<Tz>) -> bool {
    next(cron, prev).is_some_and(|at| &at <= now)
}

/// The first scheduled time after `after`.
pub(super) fn next<Tz: TimeZone>(cron: &Cron, after: &DateTime<Tz>) -> Option<DateTime<Tz>> {
    cron.find_next_occurrence(after, false).ok()
}

#[cfg(test)]
mod test {
    use chrono::{FixedOffset, Utc};

    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn fires_once_when_a_time_passes() {
        let c = parse("0 6,18 * * *").unwrap();
        assert!(due(
            &c,
            &at("2026-12-08T05:59:57Z"),
            &at("2026-12-08T06:00:02Z")
        ));
        // exactly on the minute counts, and only for the tick that reaches it
        assert!(due(
            &c,
            &at("2026-12-08T05:59:55Z"),
            &at("2026-12-08T06:00:00Z")
        ));
        assert!(!due(
            &c,
            &at("2026-12-08T06:00:00Z"),
            &at("2026-12-08T06:00:05Z")
        ));
        assert!(!due(
            &c,
            &at("2026-12-08T07:00:00Z"),
            &at("2026-12-08T07:00:05Z")
        ));
        // across midnight, and a clock that went backwards
        let midnight = parse("0 0 * * *").unwrap();
        assert!(due(
            &midnight,
            &at("2026-12-08T23:59:58Z"),
            &at("2026-12-09T00:00:03Z")
        ));
        assert!(!due(
            &c,
            &at("2026-12-08T19:00:00Z"),
            &at("2026-12-08T10:00:00Z")
        ));
    }

    #[test]
    fn finds_the_next_time() {
        let c = parse("0 6,18 * * *").unwrap();
        assert_eq!(
            next(&c, &at("2026-12-08T05:00:00Z")),
            Some(at("2026-12-08T06:00:00Z"))
        );
        assert_eq!(
            next(&c, &at("2026-12-08T06:00:00Z")),
            Some(at("2026-12-08T18:00:00Z"))
        );
        assert_eq!(
            next(&c, &at("2026-12-08T20:00:00Z")),
            Some(at("2026-12-09T06:00:00Z"))
        );
        // 2026-12-08 is a Tuesday
        let mondays = parse("30 5 * * MON").unwrap();
        assert_eq!(
            next(&mondays, &at("2026-12-08T05:00:00Z")),
            Some(at("2026-12-14T05:30:00Z"))
        );
    }

    #[test]
    fn uses_the_given_time_zone() {
        let msk = FixedOffset::east_opt(3 * 3600).unwrap();
        let now = at("2026-12-08T02:00:00Z").with_timezone(&msk); // 05:00 in UTC+3
        let next = next(&parse("0 6 * * *").unwrap(), &now).unwrap();
        assert_eq!(next.with_timezone(&Utc), at("2026-12-08T03:00:00Z"));
    }
}
