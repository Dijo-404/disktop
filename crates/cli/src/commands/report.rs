use disktop_app::report::{
    DEFAULT_REPORT_ENTRIES, MAX_REPORT_ENTRIES, ReportOutcome, ReportRequest, included_sections,
    report_warnings,
};
use disktop_app::reports::csv::render_csv_report;
use disktop_app::reports::html::render_html_report;
use disktop_app::reports::json::render_json_report;
use disktop_core::Result;
use disktop_core::domain::errors::{OperationFailure, OperationFailureCode};
use disktop_core::ports::reports::{ReportTargetCheck, ReportWriteOutcome};
use serde_json::json;

use super::{count_up_to, emit, exit_for, print_warnings, refuse_after, refuse_input};
use crate::context::CliContext;
use crate::interrupt::{Interruptible, interruptible};
use crate::output::encode_raw_path;

disktop_core::string_enum!(ReportFormat {
    Json => "json",
    Csv => "csv",
    Html => "html",
});

#[derive(Clone, Debug, Default)]
pub struct ReportOptions {
    pub as_json: bool,
    pub format: Option<String>,
    pub output: Option<String>,
    pub path: Option<String>,
    pub limit: Option<String>,
    pub findings: bool,
}

pub fn run_report(context: &CliContext, options: &ReportOptions) -> Result<i32> {
    let refuse = |failure: OperationFailure| {
        let interrupted = failure.code == OperationFailureCode::Cancelled;
        Ok(refuse_after(
            context,
            "report",
            options.as_json,
            interrupted,
            failure,
        ))
    };
    let input = |message: &str| Ok(refuse_input(context, "report", options.as_json, message));

    let Some(format) = options.format.as_deref().and_then(ReportFormat::parse) else {
        return input("'report' needs --format json, csv, or html.");
    };
    if options.as_json && options.output.is_none() {
        return input(
            "With --json, standard output carries the result envelope, so the report needs --output FILE. Leave out --json to write the report itself to standard output.",
        );
    }
    let limit = match options.limit.as_deref() {
        None => DEFAULT_REPORT_ENTRIES,
        Some(limit) => match count_up_to(limit, MAX_REPORT_ENTRIES) {
            Some(limit) => limit,
            None => {
                return input(&format!(
                    "'--limit' accepts a whole number of entries from 1 to {MAX_REPORT_ENTRIES}."
                ));
            }
        },
    };

    let target = options
        .output
        .as_deref()
        .map(|output| context.resolve_path(output));
    if let Some(target) = &target
        && let ReportTargetCheck::Refused(failure) = context.report.check(target)
    {
        return refuse(failure);
    }

    let request = ReportRequest {
        subject: options
            .path
            .as_deref()
            .map(|path| context.resolve_path(path)),
        limit,
        findings: options.findings,
        generated_at: context.now(),
        version: context.version.clone(),
    };
    let Interruptible { value: outcome, .. } =
        interruptible(context, |cancel| context.report.gather(&request, cancel))?;
    let report = match outcome {
        ReportOutcome::Refused(failure) => return refuse(failure),
        ReportOutcome::Report(report) => report,
    };
    let text = match format {
        ReportFormat::Json => render_json_report(&report),
        ReportFormat::Csv => render_csv_report(&report),
        ReportFormat::Html => render_html_report(&report, context.settings.units),
    };
    let mut warnings = report_warnings(&report);

    let Some(target) = target else {
        context.output.stdout(&text);
        print_warnings(context, &warnings);
        return Ok(exit_for(report.complete));
    };

    let (bytes_written, written_warnings) = match context.report.publish(&target, text.as_bytes()) {
        ReportWriteOutcome::Refused(failure) => return refuse(failure),
        ReportWriteOutcome::Written {
            bytes_written,
            warnings,
        } => (bytes_written, warnings),
    };
    let complete = report.complete && written_warnings.is_empty();
    let exit_code = exit_for(complete);
    warnings.extend(written_warnings);

    if options.as_json {
        let sections: Vec<_> = included_sections(&report)
            .iter()
            .map(|s| s.as_str())
            .collect();
        let data = json!({
            "format": format.as_str(),
            "output": encode_raw_path(&target),
            "bytesWritten": bytes_written.to_string(),
            "sections": sections,
        });
        emit(context, "report", complete, exit_code, &warnings, data);
        return Ok(exit_code);
    }

    context.output.stdout(&format!(
        "Wrote the {} report to {} ({bytes_written} bytes, {}).\n",
        format.as_str().to_uppercase(),
        target.display(),
        if report.complete {
            "complete"
        } else {
            "incomplete"
        }
    ));
    print_warnings(context, &warnings);
    Ok(exit_code)
}

#[cfg(test)]
mod tests {
    use disktop_core::Error;
    use disktop_core::domain::models::Warning;
    use disktop_core::ports::scan::EntryPage;
    use serde_json::Value;

    use super::*;
    use crate::commands::testing::Fake;

    const FILE: &str = "/home/example/report.html";

    fn document(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn without_output_the_report_is_all_of_stdout_in_each_format() {
        let fake = Fake::new();
        let json = fake.run(&["report", "--format", "json"]);
        assert_eq!((json.status, json.err.as_str()), (0, ""));
        let parsed = document(&json.out);
        assert_eq!(parsed["document"], "disktop-report");
        assert_eq!(parsed["sections"], json!(["capacity"]));
        assert_eq!(parsed["generator"]["version"], "1.2.3");
        let csv = fake.run(&["report", "--format", "csv"]);
        assert_eq!(csv.status, 0);
        assert!(
            csv.out
                .starts_with("section,id,kind,path_display,path_bytes_base64,")
        );
        assert!(csv.out.ends_with("\r\n"));
        let html = fake.run(&["report", "--format", "html", "--units", "si"]);
        assert_eq!(html.status, 0);
        assert!(html.out.starts_with("<!DOCTYPE html>"));
        assert!(html.out.contains(" TB<"));
        assert!(fake.files.0.lock().unwrap().is_empty());
    }

    #[test]
    fn path_and_findings_add_their_sections_only_when_asked() {
        let fake = Fake::new();
        let ran = fake.run(&[
            "report",
            "--format",
            "json",
            "--path",
            "/home/example/projects",
            "--findings",
            "--limit",
            "5",
        ]);
        assert_eq!(ran.status, 0, "{}", ran.err);
        let parsed = document(&ran.out);
        assert_eq!(parsed["sections"], json!(["capacity", "scan", "findings"]));
        assert_eq!(parsed["scan"]["entries"]["limit"], 5);
        assert_eq!(parsed["findings"]["findings"].as_array().unwrap().len(), 2);
        assert_eq!(*fake.detector.asked.lock().unwrap(), 1);

        let plain = fake.run(&["report", "--format", "json"]);
        assert_eq!(document(&plain.out)["scan"]["included"], false);
        assert_eq!(*fake.detector.asked.lock().unwrap(), 1);
    }

    #[test]
    fn a_short_section_exits_3_and_is_explained_only_on_stderr() {
        let fake = Fake::new();
        fake.inventory.0.lock().unwrap().warnings = vec![Warning::new(
            "statfs-unreadable",
            "One mount was not measured.",
        )];
        let ran = fake.run(&["report", "--format", "csv"]);
        assert_eq!(ran.status, 3);
        assert!(
            ran.err
                .contains("warning: statfs-unreadable: One mount was not measured.")
        );
        assert!(ran.out.contains(",incomplete,\r\n"));
        assert_eq!(fake.run(&["report", "--format", "html"]).status, 3);

        let fake = Fake::new();
        fake.detector.deny();
        let ran = fake.run(&["report", "--format", "csv", "--findings"]);
        assert_eq!(ran.status, 3);
        assert!(ran.err.contains("warning: provider-denied: "));
        assert!(ran.out.contains(",incomplete,\r\n"));
    }

    #[test]
    fn json_describes_the_file_that_was_written() {
        let fake = Fake::new();
        let args = [
            "report",
            "--format",
            "html",
            "--output",
            FILE,
            "--findings",
            "--json",
        ];
        let ran = fake.run(&args);
        assert_eq!(ran.status, 0);
        let data = ran.envelope()["data"].clone();
        let written = fake.files.0.lock().unwrap().clone();
        assert!(written[0].1.starts_with("<!DOCTYPE html>"));
        assert_eq!(data["format"], "html");
        assert_eq!(data["output"]["display"], FILE);
        assert_eq!(data["sections"], json!(["capacity", "findings"]));
        assert_eq!(data["bytesWritten"], written[0].1.len().to_string());

        let again = fake.run(&args);
        assert_eq!(again.status, 2);
        assert!(again.error().1.contains("already exists"));
        assert_eq!(*fake.detector.asked.lock().unwrap(), 1);
    }

    #[test]
    fn text_says_what_was_written() {
        let fake = Fake::new();
        let ran = fake.run(&[
            "report",
            "--format",
            "csv",
            "--output",
            "/home/example/r.csv",
        ]);
        let length = fake.files.0.lock().unwrap()[0].1.len();
        assert_eq!(
            ran.out,
            format!("Wrote the CSV report to /home/example/r.csv ({length} bytes, complete).\n")
        );
    }

    #[test]
    fn bad_requests_are_refused_before_any_work() {
        let fake = Fake::new();
        for (args, reason) in [
            (&[][..], "needs --format json, csv, or html"),
            (&["--format", "json", "--limit", "0"], "from 1 to 1000"),
            (&["--format", "json", "--limit", "1001"], "from 1 to 1000"),
            (&["--format", "json", "--limit", "1e3"], "from 1 to 1000"),
            (
                &["--format", "json", "--path", "/srv/data"],
                "disktop scan /srv/data",
            ),
        ] {
            let ran = fake.run(&[&["report"], args].concat());
            assert_eq!((ran.status, ran.out.as_str()), (2, ""));
            assert!(ran.err.contains(reason), "{}", ran.err);
        }
        let ambiguous = fake.run(&["report", "--format", "json", "--findings", "--json"]);
        let (code, message) = ambiguous.error();
        assert_eq!((ambiguous.status, code.as_str()), (2, "invalid-input"));
        assert!(message.contains("needs --output FILE"));
        assert_eq!(*fake.detector.asked.lock().unwrap(), 0);
        assert!(fake.files.0.lock().unwrap().is_empty());
    }

    fn assert_interrupted(fake: &Fake, args: &[&str]) {
        match fake.try_run(args) {
            Ok(ran) => {
                assert_eq!(ran.status, 130);
                assert_eq!(ran.error().0, "cancelled");
            }
            Err(Error::StartupRefused(failure)) => {
                assert_eq!(failure.code, OperationFailureCode::Cancelled);
            }
            Err(error) => panic!("{error:?}"),
        }
        assert!(fake.files.0.lock().unwrap().is_empty());
    }

    #[test]
    fn ctrl_c_while_detecting_writes_nothing_and_exits_130() {
        let fake = Fake::new();
        let signals = fake.signals.clone();
        *fake.detector.during.lock().unwrap() = Box::new(move |()| {
            signals.interrupt();
            Ok(())
        });
        assert_interrupted(
            &fake,
            &[
                "report",
                "--format",
                "json",
                "--findings",
                "--output",
                FILE,
                "--json",
            ],
        );
    }

    #[test]
    fn ctrl_c_while_the_index_is_read_is_an_interrupt_and_not_a_crash() {
        let fake = Fake::new();
        let signals = fake.signals.clone();
        fake.index_replies(move |_| {
            signals.interrupt();
            Err::<EntryPage, _>(Error::Cancelled)
        });
        assert_interrupted(
            &fake,
            &[
                "report",
                "--format",
                "html",
                "--path",
                "/home/example/projects",
                "--output",
                FILE,
                "--json",
            ],
        );
    }

    #[test]
    fn as_root_the_report_goes_to_stdout_only() {
        let fake = Fake::with_user(0);
        let ran = fake.run(&[
            "report",
            "--format",
            "json",
            "--output",
            "/root/report.json",
        ]);
        assert_eq!(ran.status, 2);
        assert!(ran.err.contains("Disktop writes no file itself"));
        assert!(fake.files.0.lock().unwrap().is_empty());
        assert_eq!(fake.run(&["report", "--format", "json"]).status, 0);
    }
}
