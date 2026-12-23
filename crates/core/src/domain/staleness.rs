use super::errors::{Error, Result};
use super::time::Timestamp;

crate::string_enum!(AccessTimeConfidence {
    Maintained => "maintained",
    Coarse => "coarse",
    Absent => "absent",
    Unknown => "unknown",
});

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StalenessBasis {
    pub field: &'static str,
    pub confidence: AccessTimeConfidence,
    pub label: &'static str,
}

pub fn access_time_confidence(options: &[String]) -> AccessTimeConfidence {
    let has = |name| {
        options
            .iter()
            .any(|option| option.split('=').next() == Some(name))
    };
    if has("noatime") {
        AccessTimeConfidence::Absent
    } else if has("relatime") {
        AccessTimeConfidence::Coarse
    } else {
        AccessTimeConfidence::Maintained
    }
}

pub fn staleness_basis(options: Option<&[String]>) -> StalenessBasis {
    let confidence = options.map_or(AccessTimeConfidence::Unknown, access_time_confidence);
    let label = match confidence {
        AccessTimeConfidence::Maintained => {
            "not modified since this date. This mount does keep access times, but Disktop's index records only modification times, so this is about when the contents last changed."
        }
        AccessTimeConfidence::Coarse => {
            "not modified since this date. This mount is relatime, so its access times are updated at most once a day and are not evidence of when a file was last used."
        }
        AccessTimeConfidence::Absent => {
            "not modified since this date. This mount is noatime, so the kernel records no access time at all for these files."
        }
        AccessTimeConfidence::Unknown => {
            "not modified since this date. Disktop could not read this mount's options, so it cannot say anything about access times either way."
        }
    };
    StalenessBasis {
        field: "modified",
        confidence,
        label,
    }
}

pub fn stale_before_nanoseconds(now: Timestamp, days: u32) -> Result<i128> {
    if days == 0 {
        return Err(Error::Invalid(
            "A staleness threshold is a whole number of days above zero".into(),
        ));
    }
    Ok(older_than_nanoseconds(now, days))
}

pub fn older_than_nanoseconds(now: Timestamp, days: u32) -> i128 {
    let cutoff = i128::from(now.millis()) - i128::from(days) * 86_400_000;
    cutoff.max(0) * 1_000_000
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Timestamp {
        Timestamp::parse_iso(text).unwrap()
    }

    #[test]
    fn mount_options_decide_the_confidence_and_nothing_else() {
        use AccessTimeConfidence::{Absent, Coarse, Maintained, Unknown};
        for (options, confidence, named) in [
            (Some(&["rw", "noatime"][..]), Absent, "noatime"),
            (Some(&["rw", "relatime"]), Coarse, "relatime"),
            (Some(&["relatime", "noatime"]), Absent, "noatime"),
            (Some(&["rw", "nodiratime"]), Maintained, ""),
            (Some(&["rw", "strictatime"]), Maintained, ""),
            (Some(&["rw", "nosuid", "nodev"]), Maintained, ""),
            (Some(&[]), Maintained, ""),
            (None, Unknown, "could not read"),
        ] {
            let owned: Option<Vec<String>> =
                options.map(|options| options.iter().map(|option| option.to_string()).collect());
            let basis = staleness_basis(owned.as_deref());
            assert_eq!(basis.confidence, confidence, "{options:?}");
            assert_eq!(basis.field, "modified");
            assert!(basis.label.starts_with("not modified since"));
            assert!(basis.label.contains(named));
            for claim in ["not opened", "last opened", "accessed"] {
                assert!(!basis.label.contains(claim));
            }
        }
    }

    #[test]
    fn a_cutoff_is_days_before_now_in_nanoseconds() {
        let now = at("2026-10-02T00:00:00.000Z");
        let yesterday = i128::from(at("2026-10-01T00:00:00.000Z").millis()) * 1_000_000;
        assert_eq!(stale_before_nanoseconds(now, 1), Ok(yesterday));
        assert!(stale_before_nanoseconds(now, 183).unwrap() > 1_700_000_000_000_000_000);
        assert_eq!(
            stale_before_nanoseconds(at("1970-01-02T00:00:00.000Z"), 3650),
            Ok(0)
        );
        assert!(stale_before_nanoseconds(now, 0).is_err());
    }

    #[test]
    fn an_age_threshold_becomes_nanoseconds_and_never_goes_negative() {
        let now = at("2026-09-30T00:00:00.000Z");
        assert_eq!(
            older_than_nanoseconds(now, 1),
            i128::from(now.millis() - 86_400_000) * 1_000_000
        );
        assert_eq!(older_than_nanoseconds(Timestamp::from_millis(0), 30), 0);
        assert_eq!(older_than_nanoseconds(now, u32::MAX), 0);
    }
}
