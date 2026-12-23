use disktop_app::alerts::{AlertFormat, AlertThresholds, evaluate_alerts};
use disktop_app::encode::encode_number;
use disktop_core::Result;
use disktop_core::domain::models::Warning;
use disktop_core::ports::notifications::NotificationOutcome;
use serde_json::json;

use super::{count_up_to, emit, print_lines, print_warnings, refuse_input};
use crate::context::CliContext;
use crate::output::{EXIT, encode_alert, encode_capability, encode_filesystem};
use crate::text::alert_lines;

pub struct AlertsOptions {
    pub as_json: bool,
    pub threshold: Option<String>,
    pub notify: bool,
}

pub fn run_alerts_check(context: &CliContext, options: &AlertsOptions) -> Result<i32> {
    let thresholds = match options.threshold.as_deref().map(parse_threshold) {
        Some(None) => {
            return Ok(refuse_input(
                context,
                "alerts check",
                options.as_json,
                "'--threshold' accepts a whole percentage from 0 to 100.",
            ));
        }
        Some(Some(percent)) => AlertThresholds {
            space_percent: percent.into(),
            inode_percent: percent.into(),
        },
        None => context.settings.thresholds,
    };
    let view = context.dashboard.dashboard()?;
    let format = AlertFormat {
        units: context.settings.units,
    };
    let alerts = evaluate_alerts(&view.filesystems, thresholds, format);

    let requested = options.notify || context.notifications.as_ref().is_some_and(|n| n.enabled);
    let notification = requested.then(|| match &context.notifications {
        None => unsent("Nothing on this machine can show a notification."),
        Some(notifications) => (notifications.notify)(&alerts)
            .unwrap_or_else(|| unsent("No threshold was reached, so nothing was sent.")),
    });

    let mut warnings = view.warnings.clone();
    if let Some(failed) = notification
        .as_ref()
        .filter(|n| !n.sent && !alerts.is_empty())
    {
        warnings.push(Warning::new(
            "notification-failed",
            failed.explanation.as_str(),
        ));
    }
    let exit_code = if !view.complete {
        EXIT.incomplete
    } else if !alerts.is_empty() {
        EXIT.alert_threshold_reached
    } else {
        EXIT.complete
    };

    if options.as_json {
        let mut data = json!({
            "capability": encode_capability(&view.capability),
            "thresholdPercent": encode_number(thresholds.space_percent),
            "inodeThresholdPercent": encode_number(thresholds.inode_percent),
            "alerts": alerts.iter().map(encode_alert).collect::<Vec<_>>(),
            "filesystems": view.filesystems.iter().map(encode_filesystem).collect::<Vec<_>>(),
        });
        if let Some(outcome) = notification {
            data["notification"] = json!({
                "requested": true,
                "sent": outcome.sent,
                "explanation": outcome.explanation,
            });
        }
        emit(
            context,
            "alerts check",
            view.complete,
            exit_code,
            &warnings,
            data,
        );
        return Ok(exit_code);
    }

    if alerts.is_empty() {
        context.output.stdout(&format!(
            "No filesystem has reached {}% of its space or {}% of its inodes.\n",
            thresholds.space_percent, thresholds.inode_percent
        ));
    }
    print_lines(context, alert_lines(&alerts));
    print_warnings(context, &warnings);
    Ok(exit_code)
}

fn unsent(explanation: &str) -> NotificationOutcome {
    NotificationOutcome {
        sent: false,
        explanation: explanation.to_owned(),
    }
}

fn parse_threshold(value: &str) -> Option<u8> {
    if value == "0" {
        return Some(0);
    }
    count_up_to(value, 100).and_then(|percent| u8::try_from(percent).ok())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::commands::testing::Fake;
    use crate::context::AlertNotifications;

    #[test]
    fn exits_1_only_when_a_threshold_is_reached() {
        let fake = Fake::new();
        let quiet = fake.run(&["alerts", "check", "--threshold", "99"]);
        assert_eq!(quiet.status, 0);
        assert!(
            quiet
                .out
                .contains("No filesystem has reached 99% of its space or 99%")
        );

        let loud = fake.run(&["alerts", "check", "--threshold", "10", "--json"]);
        assert_eq!(loud.status, 1);
        let envelope = loud.envelope();
        assert_eq!(envelope["command"], "alerts check");
        assert_eq!(envelope["data"]["thresholdPercent"].to_string(), "10");
        assert!(!envelope["data"]["alerts"].as_array().unwrap().is_empty());
        assert!(envelope["data"].get("notification").is_none());
    }

    #[test]
    fn a_threshold_is_a_whole_percentage() {
        for (text, parsed) in [
            ("0", Some(0)),
            ("7", Some(7)),
            ("100", Some(100)),
            ("101", None),
            ("900", None),
            ("007", None),
            ("+5", None),
            ("1.5", None),
            ("", None),
        ] {
            assert_eq!(parse_threshold(text), parsed, "{text}");
        }
        let ran = Fake::new().run(&["alerts", "check", "--threshold", "900"]);
        assert_eq!((ran.status, ran.out.as_str()), (2, ""));
        assert!(ran.err.contains("whole percentage from 0 to 100"));

        let ran = Fake::new().run(&["alerts", "check", "--threshold", "101", "--json"]);
        assert_eq!((ran.status, ran.err.as_str()), (2, ""));
        assert_eq!(ran.envelope()["command"], "alerts check");
        let (code, message) = ran.error();
        assert_eq!(code, "invalid-input");
        assert!(message.contains("whole percentage from 0 to 100"));
    }

    fn notifying(enabled: bool, sent: bool) -> (Fake, Arc<AtomicUsize>) {
        let asked = Arc::new(AtomicUsize::new(0));
        let counter = asked.clone();
        let mut fake = Fake::new();
        fake.context.notifications = Some(AlertNotifications {
            enabled,
            notify: Arc::new(move |_| {
                counter.fetch_add(1, Ordering::Relaxed);
                Some(NotificationOutcome {
                    sent,
                    explanation: "Said by the notifier.".into(),
                })
            }),
        });
        (fake, asked)
    }

    #[test]
    fn a_notification_is_sent_once_and_only_when_asked_for() {
        let check = ["alerts", "check", "--threshold", "10", "--json"];
        let (fake, asked) = notifying(false, true);
        fake.run(&check);
        assert_eq!(asked.load(Ordering::Relaxed), 0);
        let ran = fake.run(&[&check[..], &["--notify"]].concat());
        assert_eq!((ran.status, asked.load(Ordering::Relaxed)), (1, 1));
        assert_eq!(
            ran.envelope()["data"]["notification"],
            json!({ "requested": true, "sent": true, "explanation": "Said by the notifier." })
        );

        let (fake, _) = notifying(true, false);
        let ran = fake.run(&check);
        assert_eq!(ran.status, 1);
        assert_eq!(ran.warning_codes(), ["notification-failed"]);
    }
}
