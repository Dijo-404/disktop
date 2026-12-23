use disktop_core::domain::models::{Alert, AlertKind};
use disktop_core::ports::notifications::{NotificationOutcome, NotificationPort};

const SHOWN: usize = 3;

pub fn notify_alerts(port: &dyn NotificationPort, alerts: &[Alert]) -> Option<NotificationOutcome> {
    if alerts.is_empty() {
        return None;
    }
    let title = if alerts.iter().any(|alert| alert.kind == AlertKind::LowSpace) {
        "Disktop: low disk space"
    } else {
        "Disktop: low inodes"
    };
    let mut lines: Vec<_> = alerts
        .iter()
        .take(SHOWN)
        .map(|alert| alert.message.clone())
        .collect();
    if alerts.len() > SHOWN {
        lines.push(format!("and {} more", alerts.len() - SHOWN));
    }
    Some(port.send(title, &lines.join("\n")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Port(Mutex<Vec<(String, String)>>);

    impl NotificationPort for Port {
        fn id(&self) -> &str {
            "fake"
        }

        fn send(&self, title: &str, body: &str) -> NotificationOutcome {
            self.0.lock().unwrap().push((title.into(), body.into()));
            NotificationOutcome {
                sent: true,
                explanation: "sent".into(),
            }
        }
    }

    fn alert(kind: AlertKind, message: &str) -> Alert {
        Alert {
            filesystem_id: "fs-1".into(),
            kind,
            used_percent: 95.0,
            threshold_percent: 90.0,
            message: message.into(),
        }
    }

    #[test]
    fn one_notification_summarises_up_to_three_alerts() {
        use AlertKind::{LowInodes, LowSpace};
        let four = [
            alert(LowSpace, "a"),
            alert(LowInodes, "b"),
            alert(LowSpace, "c"),
            alert(LowSpace, "d"),
        ];
        for (alerts, title, body) in [
            (&four[..], "Disktop: low disk space", "a\nb\nc\nand 1 more"),
            (&four[..3], "Disktop: low disk space", "a\nb\nc"),
            (&four[1..2], "Disktop: low inodes", "b"),
        ] {
            let port = Port::default();
            assert!(notify_alerts(&port, alerts).unwrap().sent);
            assert_eq!(*port.0.lock().unwrap(), [(title.into(), body.into())]);
        }
        let port = Port::default();
        assert_eq!(notify_alerts(&port, &[]), None);
        assert!(port.0.lock().unwrap().is_empty());
    }
}
