use disktop_core::Result;
use serde_json::json;

use super::{emit, exit_for, print_lines, print_warnings};
use crate::context::CliContext;
use crate::output::{encode_alert, encode_capability, encode_filesystem};
use crate::text::{alert_lines, filesystem_lines};

pub fn run_dashboard(context: &CliContext, as_json: bool) -> Result<i32> {
    let view = context.dashboard.dashboard()?;
    let exit_code = exit_for(view.complete);

    if as_json {
        let data = json!({
            "capability": encode_capability(&view.capability),
            "filesystems": view.filesystems.iter().map(encode_filesystem).collect::<Vec<_>>(),
            "alerts": view.alerts.iter().map(encode_alert).collect::<Vec<_>>(),
        });
        emit(
            context,
            "dashboard",
            view.complete,
            exit_code,
            &view.warnings,
            data,
        );
        return Ok(exit_code);
    }

    print_lines(
        context,
        filesystem_lines(&view.filesystems, context.settings.units),
    );
    print_lines(context, alert_lines(&view.alerts));
    print_warnings(context, &view.warnings);
    Ok(exit_code)
}

#[cfg(test)]
mod tests {
    use disktop_core::domain::models::Warning;

    use crate::commands::testing::Fake;

    #[test]
    fn json_is_complete_when_nothing_is_wrong() {
        let ran = Fake::new().run(&["--json"]);
        assert_eq!((ran.status, ran.err.as_str()), (0, ""));
        let envelope = ran.envelope();
        assert_eq!(envelope["command"], "dashboard");
        assert_eq!(envelope["status"], "complete");
        assert_eq!(envelope["data"]["filesystems"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn a_terminal_gets_the_tui_with_its_units_and_a_pipe_gets_text() {
        let mut fake = Fake::new();
        assert!(fake.run(&[]).out.contains("Mount"));
        fake.context.interactive = true;
        for (args, launched) in [(&[][..], 40), (&["--units", "si"], 41)] {
            let ran = fake.run(args);
            assert_eq!((ran.status, ran.out.as_str()), (launched, ""));
        }
        assert_eq!(fake.run(&["--json"]).status, 0);
    }

    #[test]
    fn an_incomplete_inventory_exits_3_and_says_what_it_missed() {
        let fake = Fake::new();
        fake.inventory.0.lock().unwrap().warnings = vec![Warning::new(
            "statfs-unreadable",
            "One mount was not measured.",
        )];
        let ran = fake.run(&["--json"]);
        assert_eq!(ran.status, 3);
        assert_eq!(ran.envelope()["status"], "incomplete");
        assert_eq!(ran.warning_codes(), ["statfs-unreadable"]);
    }
}
