use super::errors::{Error, Result};

pub const TIMER_MARKER: &str = "# Managed by Disktop. 'disktop timer uninstall' removes it.";
pub const SERVICE_UNIT: &str = "disktop-alerts.service";
pub const TIMER_UNIT: &str = "disktop-alerts.timer";
pub const TIMER_ARGUMENTS: [&str; 3] = ["alerts", "check", "--notify"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimerUnits {
    pub service: String,
    pub timer: String,
}

pub fn quote_exec_argument(value: &str) -> Result<String> {
    if value.is_empty() || value.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(Error::Invalid(
            "A path holding a control character cannot be written into a unit file".into(),
        ));
    }
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('$', "$$");
    Ok(format!("\"{escaped}\""))
}

pub fn render_units(executable: &str) -> Result<TimerUnits> {
    let command = quote_exec_argument(executable)?;
    let arguments = TIMER_ARGUMENTS.join(" ");
    Ok(TimerUnits {
        service: format!(
            "{TIMER_MARKER}\n[Unit]\nDescription=Disktop low-space alert check\n\n[Service]\nType=oneshot\nExecStart={command} {arguments}\n"
        ),
        timer: format!(
            "{TIMER_MARKER}\n[Unit]\nDescription=Run the Disktop alert check hourly\n\n[Timer]\nOnCalendar=hourly\nRandomizedDelaySec=300\nPersistent=true\n\n[Install]\nWantedBy=timers.target\n"
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_timer_runs_the_alert_check_and_nothing_else() {
        let units = render_units("/usr/bin/disktop").unwrap();
        assert_eq!(
            units.service,
            "# Managed by Disktop. 'disktop timer uninstall' removes it.\n[Unit]\nDescription=Disktop low-space alert check\n\n[Service]\nType=oneshot\nExecStart=\"/usr/bin/disktop\" alerts check --notify\n"
        );
        for line in [
            "OnCalendar=hourly",
            "Persistent=true",
            "WantedBy=timers.target",
        ] {
            assert!(units.timer.lines().any(|found| found == line), "{line}");
        }
        assert!(units.timer.starts_with(TIMER_MARKER));
        for unit in [units.service, units.timer] {
            for word in ["clean", "apply", "undo", "empty-trash"] {
                assert!(!unit.contains(word));
            }
        }
    }

    #[test]
    fn special_characters_are_escaped_for_systemd() {
        assert_eq!(
            quote_exec_argument(r#"/home/a b/%h/$HOME/"q"/\x"#).unwrap(),
            r#""/home/a b/%%h/$$HOME/\"q\"/\\x""#
        );
        for refused in ["", "/a\nExecStart=/bin/sh", "/a\u{7}b", "/a\u{7f}"] {
            assert!(quote_exec_argument(refused).is_err());
            assert!(render_units(refused).is_err());
        }
    }

    #[test]
    fn units_written_by_1_0_0_still_carry_the_marker_that_makes_them_ours() {
        let service = "# Managed by Disktop. 'disktop timer uninstall' removes it.\n[Unit]\nDescription=Disktop low-space alert check\n\n[Service]\nType=oneshot\nExecStart=\"/usr/bin/node\" \"/opt/disktop/dist/bin/disktop.js\" alerts check --notify\n";
        assert!(service.starts_with(TIMER_MARKER));
        assert_eq!(
            (SERVICE_UNIT, TIMER_UNIT),
            ("disktop-alerts.service", "disktop-alerts.timer")
        );
    }
}
