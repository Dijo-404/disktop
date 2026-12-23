use std::collections::BTreeMap;

use disktop_core::CancelToken;
use disktop_core::domain::paths::sanitize_text;
use disktop_core::ports::notifications::{NotificationOutcome, NotificationPort};

use crate::notifications::first_line;
use crate::process::{
    CommandOutcome, DEFAULT_LIMITS, ToolEnvironment, resolve_trusted_executable,
    run_fixed_command_in, tool_environment_from,
};

const PASSED: [&str; 5] = [
    "DBUS_SESSION_BUS_ADDRESS",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XDG_RUNTIME_DIR",
    "HOME",
];

pub struct NotifySend {
    environment: BTreeMap<String, String>,
}

impl NotifySend {
    pub fn new(environment: BTreeMap<String, String>) -> Self {
        Self { environment }
    }

    fn send_with(
        &self,
        installed: bool,
        title: &str,
        body: &str,
        execute: &dyn Fn(&[&str], &ToolEnvironment) -> CommandOutcome,
    ) -> NotificationOutcome {
        let unsent = |explanation: String| NotificationOutcome {
            sent: false,
            explanation,
        };
        if !self.environment.contains_key("DBUS_SESSION_BUS_ADDRESS") {
            return unsent(
                "No desktop session bus is reachable, so there is nowhere to show a notification."
                    .into(),
            );
        }
        if !installed {
            return unsent("notify-send is not installed in a trusted system directory.".into());
        }
        let mut environment = tool_environment_from(&|_| None);
        for name in PASSED {
            if let Some(value) = self.environment.get(name) {
                environment.insert(name, value.into());
            }
        }
        let arguments = [
            "--app-name=Disktop",
            "--urgency=critical",
            "--",
            title,
            body,
        ];
        let outcome = execute(&arguments, &environment);
        if outcome.exit_code == Some(0) {
            NotificationOutcome {
                sent: true,
                explanation: "Sent through notify-send.".into(),
            }
        } else {
            unsent(format!(
                "notify-send failed: {}",
                sanitize_text(first_line(&outcome.stderr))
            ))
        }
    }
}

impl NotificationPort for NotifySend {
    fn id(&self) -> &str {
        "notify-send"
    }

    fn send(&self, title: &str, body: &str) -> NotificationOutcome {
        self.send_with(
            resolve_trusted_executable("notify-send").is_some(),
            title,
            body,
            &|arguments, environment| {
                run_fixed_command_in(
                    "notify-send",
                    arguments,
                    DEFAULT_LIMITS,
                    environment,
                    &CancelToken::new(),
                )
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notifications::testing::answer;
    use std::cell::RefCell;

    fn with_bus() -> NotifySend {
        NotifySend::new(BTreeMap::from([
            (
                "DBUS_SESSION_BUS_ADDRESS".into(),
                "unix:path=/run/user/1000/bus".into(),
            ),
            ("DISPLAY".into(), ":0".into()),
            ("LD_PRELOAD".into(), "/tmp/evil.so".into()),
        ]))
    }

    #[test]
    fn the_arguments_are_fixed_and_text_cannot_read_as_an_option() {
        let seen = RefCell::new(Vec::new());
        let outcome = with_bus().send_with(
            true,
            "Disktop: low disk space",
            "-x is 95% used",
            &|arguments, environment| {
                seen.borrow_mut()
                    .extend(arguments.iter().map(ToString::to_string));
                let names: Vec<_> = environment.keys().copied().collect();
                assert_eq!(
                    names,
                    ["DBUS_SESSION_BUS_ADDRESS", "DISPLAY", "LC_ALL", "PATH"]
                );
                answer(Some(0), "")
            },
        );
        assert!(outcome.sent);
        assert_eq!(
            *seen.borrow(),
            [
                "--app-name=Disktop",
                "--urgency=critical",
                "--",
                "Disktop: low disk space",
                "-x is 95% used"
            ]
        );
    }

    #[test]
    fn nothing_is_sent_without_a_bus_or_a_tool_and_the_reason_is_given() {
        for (notifier, installed, exit_code, reason) in [
            (
                NotifySend::new(BTreeMap::new()),
                true,
                Some(0),
                "session bus",
            ),
            (with_bus(), false, Some(0), "not installed"),
            (
                with_bus(),
                true,
                Some(1),
                "notify-send failed: no\u{241b} server",
            ),
            (with_bus(), true, None, "notify-send failed"),
        ] {
            let outcome = notifier.send_with(installed, "t", "b", &|_, _| {
                answer(exit_code, "\nno\u{1b} server\nmore\n")
            });
            assert!(!outcome.sent);
            assert!(
                outcome.explanation.contains(reason),
                "{}",
                outcome.explanation
            );
        }
    }
}
