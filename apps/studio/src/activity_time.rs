//! Local calendar labels for SQLite sidebar activity. A frame uses one
//! explicit clock reading and a cached display zone, never the date strings
//! used by the timeline or the synthetic JSON preview.
use jiff::{Timestamp, civil::Date, tz::TimeZone};
use std::time::{Duration, Instant};

pub(crate) const REFRESH: Duration = Duration::from_secs(60);

pub(crate) struct SystemZone {
    zone: TimeZone,
    checked: Option<Instant>,
}

impl SystemZone {
    pub(crate) fn discover() -> Self {
        Self {
            zone: Self::or_utc(TimeZone::try_system().ok()),
            checked: Some(Instant::now()),
        }
    }

    /// Compile-visible only to the permit-guarded hidden diagnostic. No
    /// ambient timezone setup or later rediscovery happens in this mode.
    #[cfg(target_os = "linux")]
    pub(crate) fn fixed_utc() -> Self {
        Self {
            zone: TimeZone::UTC,
            checked: None,
        }
    }

    fn or_utc(zone: Option<TimeZone>) -> TimeZone {
        zone.unwrap_or(TimeZone::UTC)
    }

    pub(crate) fn refresh(&mut self, now: Instant) {
        let Some(checked) = self.checked else {
            return;
        };
        if now.saturating_duration_since(checked) >= REFRESH {
            self.zone = Self::or_utc(TimeZone::try_system().ok());
            self.checked = Some(now);
        }
    }

    pub(crate) fn now(&self) -> FrameClock<'_> {
        FrameClock::at(Timestamp::now(), &self.zone)
    }
}

pub(crate) struct FrameClock<'a> {
    zone: &'a TimeZone,
    today: Date,
    yesterday: Option<Date>,
    utc: bool,
}

pub(crate) struct ActivityStamp {
    pub(crate) label: String,
    pub(crate) exact_utc: Option<String>,
}

impl<'a> FrameClock<'a> {
    fn at(now: Timestamp, zone: &'a TimeZone) -> Self {
        let today = now.to_zoned(zone.clone()).date();
        Self {
            zone,
            today,
            yesterday: today.yesterday().ok(),
            utc: matches!(zone.iana_name(), Some("UTC" | "Etc/UTC" | "Etc/GMT")),
        }
    }

    pub(crate) fn format(&self, created_ms: i64) -> ActivityStamp {
        let Some(timestamp) = (created_ms >= 0)
            .then(|| Timestamp::from_millisecond(created_ms))
            .and_then(Result::ok)
        else {
            return ActivityStamp {
                label: "Time unavailable".into(),
                exact_utc: None,
            };
        };
        let local = timestamp.to_zoned(self.zone.clone());
        let day = local.date();
        let label = if day == self.today {
            format!(
                "{:02}:{:02}{}",
                local.hour(),
                local.minute(),
                if self.utc { " UTC" } else { "" }
            )
        } else if self.yesterday == Some(day) {
            "Yesterday".into()
        } else if self.today.year() == day.year() {
            day.strftime("%b %-d").to_string()
        } else {
            day.to_string()
        };
        ActivityStamp {
            label,
            exact_utc: Some(timestamp.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn instant(value: &str) -> Timestamp {
        value.parse().unwrap()
    }

    fn stamp(clock: &FrameClock<'_>, value: &str) -> ActivityStamp {
        clock.format(instant(value).as_millisecond())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn diagnostic_zone_never_participates_in_ambient_zone_refresh() {
        let mut zone = SystemZone::fixed_utc();
        assert!(zone.checked.is_none());
        zone.refresh(Instant::now() + 2 * REFRESH);
        assert!(zone.checked.is_none());
        let clock = FrameClock::at(instant("2026-01-03T09:00Z"), &zone.zone);
        assert_eq!(stamp(&clock, "2026-01-03T08:30Z").label, "08:30 UTC");
    }

    #[test]
    fn calendar_buckets_use_current_zone_and_exact_utc_is_independent() {
        let now = instant("2026-01-03T00:15Z");
        let india = TimeZone::posix("IST-5:30").unwrap();
        let california = TimeZone::posix("PST8PDT,M3.2.0,M11.1.0").unwrap();
        let sample = "2026-01-02T21:00:38.284Z";
        let india = stamp(&FrameClock::at(now, &india), sample);
        let california = stamp(&FrameClock::at(now, &california), sample);
        assert_eq!(india.label, "02:30");
        assert_eq!(california.label, "13:00");
        assert_eq!(india.exact_utc, california.exact_utc);
        assert_eq!(india.exact_utc.as_deref(), Some("2026-01-02T21:00:38.284Z"));

        let utc = TimeZone::UTC;
        let clock = FrameClock::at(now, &utc);
        assert_eq!(stamp(&clock, sample).label, "Yesterday");
        assert_eq!(stamp(&clock, "2026-01-01T09:00Z").label, "Jan 1");
        assert_eq!(stamp(&clock, "2025-12-31T23:59Z").label, "2025-12-31");
        assert_eq!(stamp(&clock, "2026-01-04T09:00Z").label, "Jan 4");
    }

    #[test]
    fn spring_gap_and_fall_fold_do_not_shift_instant_or_use_elapsed_24_hours() {
        let zone = TimeZone::posix("EST5EDT,M3.2.0,M11.1.0").unwrap();
        let sunday = FrameClock::at(instant("2026-03-08T07:15Z"), &zone);
        assert_eq!(stamp(&sunday, "2026-03-08T06:59Z").label, "01:59");
        assert_eq!(stamp(&sunday, "2026-03-08T07:00Z").label, "03:00");

        // Sunday had 23 hours: this sample is less than 24 hours old but
        // nonetheless belongs to the previous local calendar day.
        let monday = FrameClock::at(instant("2026-03-09T04:10Z"), &zone);
        assert_eq!(stamp(&monday, "2026-03-08T06:00Z").label, "Yesterday");

        let folded = FrameClock::at(instant("2026-11-01T07:00Z"), &zone);
        let first = stamp(&folded, "2026-11-01T05:30Z");
        let second = stamp(&folded, "2026-11-01T06:30Z");
        assert_eq!(first.label, "01:30");
        assert_eq!(first.label, second.label);
        assert_eq!(first.exact_utc.as_deref(), Some("2026-11-01T05:30:00Z"));
        assert_eq!(second.exact_utc.as_deref(), Some("2026-11-01T06:30:00Z"));
    }

    #[test]
    fn unknown_system_zone_is_explicit_utc_and_invalid_values_are_not_fabricated() {
        let fallback = SystemZone::or_utc(None);
        let clock = FrameClock::at(instant("2026-01-03T09:00Z"), &fallback);
        assert_eq!(stamp(&clock, "2026-01-03T08:30Z").label, "08:30 UTC");
        assert_eq!(stamp(&clock, "2026-01-02T22:15Z").label, "Yesterday");
        for value in [i64::MIN, -1, i64::MAX] {
            let err = clock.format(value);
            assert_eq!(err.label, "Time unavailable");
            assert!(err.exact_utc.is_none());
        }
    }
}
