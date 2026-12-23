use disktop_app::footprint::FootprintRequest;
use disktop_core::Result;
use disktop_core::domain::findings::FindingCategory;
use disktop_core::domain::models::Warning;
use serde_json::json;

use super::{count_up_to, emit, exit_for, print_lines, print_warnings, refuse_input};
use crate::context::CliContext;
use crate::interrupt::{Interruptible, exit_after, interruptible};
use crate::output::{
    encode_capability, encode_category_total, encode_finding, encode_provider_report,
};
use crate::text::{finding_lines, provider_lines};

#[derive(Clone, Debug, Default)]
pub struct CleanOptions {
    pub as_json: bool,
    pub category: Option<String>,
    pub limit: Option<String>,
    pub measure_sizes: bool,
}

pub fn run_clean(context: &CliContext, options: &CleanOptions) -> Result<i32> {
    let categories = match options.category.as_deref().map(FindingCategory::parse) {
        None => None,
        Some(Some(category)) => Some(vec![category]),
        Some(None) => {
            let names: Vec<_> = FindingCategory::ALL.iter().map(|c| c.as_str()).collect();
            let message = format!("'--category' accepts one of {}.", names.join(", "));
            return Ok(refuse_input(context, "clean", options.as_json, message));
        }
    };
    let limit = match options
        .limit
        .as_deref()
        .map(|limit| count_up_to(limit, 1000))
    {
        None => usize::MAX,
        Some(Some(limit)) => limit,
        Some(None) => {
            let message = "'--limit' accepts a whole number of findings from 1 to 1000.";
            return Ok(refuse_input(context, "clean", options.as_json, message));
        }
    };

    let request = FootprintRequest {
        measure_sizes: options.measure_sizes,
        categories,
    };
    let Interruptible {
        value: mut summary,
        interrupted,
    } = interruptible(context, |cancel| {
        context.footprint.discover(&request, cancel)
    })?;

    let discovered = summary.findings.len();
    summary.findings.truncate(limit);
    let truncated = summary.findings.len() < discovered;
    let mut warnings = context.startup_warnings.clone();
    warnings.extend(summary.warnings.iter().cloned());
    if truncated {
        let shown = summary.findings.len();
        warnings.push(Warning::new(
            "findings-truncated",
            format!("{discovered} findings were discovered; --limit showed the first {shown}."),
        ));
    }

    let complete = summary.complete && !truncated && context.startup_warnings.is_empty();
    let exit_code = exit_after(interrupted, exit_for(complete));

    if options.as_json {
        let data = json!({
            "capability": encode_capability(&summary.capability),
            "measured": summary.measured,
            "findings": summary.findings.iter().map(encode_finding).collect::<Vec<_>>(),
            "providers": summary.providers.iter().map(encode_provider_report).collect::<Vec<_>>(),
            "categoryTotals": summary.category_totals.iter().map(encode_category_total).collect::<Vec<_>>(),
        });
        emit(context, "clean", complete, exit_code, &warnings, data);
        return Ok(exit_code);
    }

    print_lines(context, finding_lines(&summary, context.settings.units));
    for line in provider_lines(&summary.providers) {
        context.output.stderr(&format!("{line}\n"));
    }
    print_warnings(context, &warnings);
    Ok(exit_code)
}

#[cfg(test)]
mod tests {
    use disktop_core::domain::actions::ActionOperation;
    use disktop_core::domain::models::CapabilityStatus;
    use serde_json::json;

    use super::*;
    use crate::commands::testing::Fake;

    #[test]
    fn json_lists_findings_and_every_detector_and_applies_nothing() {
        for args in [&["clean", "--json"][..], &["clean", "--dry-run", "--json"]] {
            let ran = Fake::new().run(args);
            assert_eq!(ran.status, 0, "{}", ran.out);
            let envelope = ran.envelope();
            assert_eq!(envelope["command"], "clean");
            let data = &envelope["data"];
            assert_eq!(data["measured"], true);
            assert_eq!(data["findings"].as_array().unwrap().len(), 2);
            let reports = data["providers"].as_array().unwrap();
            let statuses: Vec<_> = reports
                .iter()
                .map(|report| (&report["providerId"], &report["capability"]["status"]))
                .collect();
            assert_eq!(statuses.len(), 2);
            assert_eq!(statuses[1].0, "diagnostic.open-deleted");
            assert_eq!(statuses[1].1, "missing-tool");
        }
    }

    #[test]
    fn json_labels_every_size_and_names_the_actions_a_finding_supports() {
        let fake = Fake::new();
        fake.detector.found.lock().unwrap()[0].available_action_ids = vec![ActionOperation::Trash];
        let findings = fake.run(&["clean", "--json"]).envelope()["data"]["findings"].clone();
        assert_eq!(findings[0]["id"], "cache.language:cargo-registry");
        assert_eq!(findings[0]["size"]["bytes"], "7314112512");
        assert_eq!(findings[0]["availableActionIds"], json!(["trash"]));
        assert_eq!(findings[1]["size"]["basis"], "unknown");
        assert!(findings[1]["size"].get("bytes").is_none());
        assert_eq!(findings[1]["availableActionIds"], json!([]));
    }

    #[test]
    fn a_denied_detector_makes_the_list_incomplete() {
        let fake = Fake::new();
        fake.detector.deny();
        let ran = fake.run(&["clean", "--json"]);
        assert_eq!(ran.status, 3);
        let envelope = ran.envelope();
        assert_eq!(envelope["status"], "incomplete");
        let report = &envelope["data"]["providers"][0];
        assert_eq!(report["capability"]["status"], "permission-denied");
        assert_eq!(ran.warning_codes(), ["provider-denied"]);
    }

    #[test]
    fn a_category_narrows_the_search_and_an_unknown_one_is_refused() {
        let fake = Fake::new();
        let ran = fake.run(&["clean", "--category", "browser-cache", "--json"]);
        assert_eq!(ran.status, 0);
        assert_eq!(*fake.detector.asked.lock().unwrap(), 0);

        for hostile in ["everything", "x\u{1b}[2J"] {
            let ran = fake.run(&["clean", "--category", hostile]);
            assert_eq!(ran.status, 2);
            assert!(
                ran.err
                    .starts_with("'--category' accepts one of dev-environment, ")
            );
        }
    }

    #[test]
    fn no_sizes_measures_nothing() {
        let fake = Fake::new();
        let ran = fake.run(&["clean", "--no-sizes", "--json"]);
        assert_eq!(ran.envelope()["data"]["measured"], false);
        assert_eq!(*fake.footprints.0.lock().unwrap(), 0);
    }

    #[test]
    fn limits_are_checked_and_a_cut_list_says_so() {
        let fake = Fake::new();
        for bad in ["0", "1001", "9999", "ten"] {
            let ran = fake.run(&["clean", "--limit", bad, "--json"]);
            assert_eq!(ran.status, 2);
            assert_eq!(ran.error().0, "invalid-input");
        }
        assert_eq!(fake.run(&["clean", "--limit", "1000", "--json"]).status, 0);
        let cut = fake.run(&["clean", "--limit", "1", "--json"]);
        assert_eq!(cut.status, 3);
        assert_eq!(cut.warning_codes(), ["findings-truncated"]);
    }

    #[test]
    fn text_names_unknown_sizes_active_data_and_the_detector_that_could_not_look() {
        let ran = Fake::new().run(&["clean"]);
        assert!(ran.out.contains("Cargo registry cache"));
        let profile = ran
            .out
            .lines()
            .find(|line| line.contains("Firefox"))
            .unwrap();
        assert!(profile.contains("unknown") && profile.contains("in use"));
        assert!(ran.err.contains("diagnostic.open-deleted"));
        assert!(ran.err.contains("lsof could not be run"));
    }

    #[test]
    fn a_configuration_that_was_not_applied_makes_the_list_incomplete() {
        let mut fake = Fake::new();
        fake.context.startup_warnings = vec![Warning::new(
            "config-not-applied",
            "config.toml was not applied.",
        )];
        let ran = fake.run(&["clean", "--json"]);
        assert_eq!(ran.status, 3);
        assert_eq!(ran.envelope()["status"], "incomplete");
        assert_eq!(ran.warning_codes(), ["config-not-applied"]);
    }

    #[test]
    fn ctrl_c_lists_what_was_found_and_exits_130() {
        let fake = Fake::new();
        let signals = fake.signals.clone();
        *fake.detector.during.lock().unwrap() = Box::new(move |()| {
            signals.interrupt();
            Ok(())
        });
        let ran = fake.run(&["clean", "--json"]);
        assert_eq!(ran.status, 130);
        assert_eq!(ran.envelope()["status"], "incomplete");
        assert_eq!(fake.detector.status, CapabilityStatus::Available);
    }
}
