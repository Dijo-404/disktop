use disktop_app::snapshots::DiffOutcome;
use disktop_core::Result;
use serde_json::json;

use super::{emit, print_lines, refuse_input};
use crate::context::CliContext;
use crate::output::{EXIT, encode_directory_change, encode_snapshot};
use crate::text::{diff_lines, snapshot_lines};

#[derive(Clone, Debug, Default)]
pub struct SnapshotsOptions {
    pub as_json: bool,
    pub action: String,
    pub from: Option<String>,
    pub to: Option<String>,
}

pub fn run_snapshots(context: &CliContext, options: &SnapshotsOptions) -> Result<i32> {
    match options.action.as_str() {
        "list" => list(context, options.as_json),
        "diff" => diff(context, options),
        other => {
            let message = format!("'disktop snapshots' takes 'list' or 'diff', not '{other}'.");
            Ok(refuse_input(context, "snapshots", options.as_json, message))
        }
    }
}

fn list(context: &CliContext, as_json: bool) -> Result<i32> {
    let snapshots = context.storage.snapshots.list()?;
    if as_json {
        let data =
            json!({ "snapshots": snapshots.iter().map(encode_snapshot).collect::<Vec<_>>() });
        emit(context, "snapshots list", true, EXIT.complete, &[], data);
    } else {
        print_lines(context, snapshot_lines(&snapshots, context.settings.units));
    }
    Ok(EXIT.complete)
}

fn diff(context: &CliContext, options: &SnapshotsOptions) -> Result<i32> {
    let refuse = |message: String| {
        Ok(refuse_input(
            context,
            "snapshots diff",
            options.as_json,
            message,
        ))
    };
    let snapshots = context.storage.snapshots.list()?;
    let named = |given: &Option<String>, recent: usize| {
        given
            .clone()
            .or_else(|| snapshots.get(recent).map(|snapshot| snapshot.id.clone()))
    };
    let (Some(earlier), Some(later)) = (named(&options.from, 1), named(&options.to, 0)) else {
        return refuse(
            "Comparing growth needs two saved snapshots. Run 'disktop scan' again to record another."
                .to_owned(),
        );
    };

    let found = match context.storage.snapshots.diff(&earlier, &later)? {
        DiffOutcome::Missing { id } => {
            return refuse(format!("No snapshot named '{id}' is stored."));
        }
        DiffOutcome::Incomparable { reasons } => {
            return refuse(format!(
                "Those two scans did not measure the same thing, so comparing them would invent growth. {}",
                reasons.join(" ")
            ));
        }
        DiffOutcome::Diff(diff) => diff,
    };

    if options.as_json {
        let mut data = json!({
            "earlier": encode_snapshot(&found.earlier),
            "later": encode_snapshot(&found.later),
            "totalDeltaBytes": found.total_delta_bytes.to_string(),
            "directories": found.directories.iter().map(encode_directory_change).collect::<Vec<_>>(),
            "uncertain": found.uncertain,
        });
        if found.uncertain {
            data["uncertainty"] = json!(found.uncertainty);
        }
        emit(context, "snapshots diff", true, EXIT.complete, &[], data);
        return Ok(EXIT.complete);
    }

    print_lines(context, diff_lines(&found, context.settings.units));
    for note in &found.uncertainty {
        context.output.stderr(&format!("{note}\n"));
    }
    Ok(EXIT.complete)
}

#[cfg(test)]
mod tests {
    use disktop_core::ports::scan::Accounting;
    use disktop_core::ports::snapshots::DirectorySummary;

    use crate::commands::testing::{Fake, path, snapshot};

    #[test]
    fn list_reports_what_is_stored_losslessly() {
        let fake = Fake::new();
        let ran = fake.run(&["snapshots", "list", "--json"]);
        let envelope = ran.envelope();
        assert_eq!(ran.status, 0);
        assert_eq!(envelope["command"], "snapshots list");
        let stored = &envelope["data"]["snapshots"][0];
        assert_eq!(stored["totals"]["allocatedBytes"], "91268055040");
        assert_eq!(stored["scope"]["accounting"], "allocated");
        assert!(fake.run(&["snapshots", "list"]).out.contains("Scanned at"));
    }

    #[test]
    fn diff_refuses_what_it_cannot_compare() {
        let mut other = snapshot("snap-older");
        other.scope.accounting = Accounting::Apparent;
        for (stored, args, reason) in [
            (
                vec![snapshot("snap-1"), other],
                &[][..],
                "would invent growth",
            ),
            (vec![snapshot("snap-1")], &[], "needs two saved snapshots"),
            (
                vec![snapshot("snap-1"), snapshot("snap-2")],
                &["--from", "snap-9"],
                "No snapshot named 'snap-9' is stored.",
            ),
        ] {
            let fake = Fake::new();
            fake.store_only(stored);
            let ran = fake.run(&[&["snapshots", "diff", "--json"], args].concat());
            assert_eq!(ran.status, 2);
            let (code, message) = ran.error();
            assert_eq!(code, "invalid-input");
            assert!(message.contains(reason), "{message}");
        }
    }

    #[test]
    fn diff_reports_signed_deltas_and_why_they_are_uncertain() {
        let with_directory = |id: &str, allocated_bytes| {
            let mut stored = snapshot(id);
            stored.totals.allocated_bytes = allocated_bytes;
            stored.directories = vec![DirectorySummary {
                path: path("/home/example/projects/api"),
                allocated_bytes,
                apparent_bytes: allocated_bytes,
                entries: 1,
            }];
            stored
        };
        let mut earlier = with_directory("snap-1", 600_000_000);
        earlier.completeness.complete = false;
        let fake = Fake::new();
        fake.store_only(vec![with_directory("snap-2", 75_712_000), earlier]);
        let ran = fake.run(&["snapshots", "diff", "--json"]);
        assert_eq!(ran.status, 0);
        let data = &ran.envelope()["data"];
        assert_eq!(data["earlier"]["id"], "snap-1");
        assert_eq!(data["totalDeltaBytes"], "-524288000");
        assert_eq!(data["directories"][0]["deltaBytes"], "-524288000");
        assert_eq!(data["uncertain"], true);
        assert!(!data["uncertainty"].as_array().unwrap().is_empty());
    }

    #[test]
    fn an_unknown_action_is_refused_without_its_escape_sequences() {
        let ran = Fake::new().run(&["snapshots", "x\u{1b}]0;owned\u{7}"]);
        assert_eq!(ran.status, 2);
        assert!(ran.err.contains("'list' or 'diff'"));
        assert!(!ran.err.contains(['\u{1b}', '\u{7}']));
    }
}
