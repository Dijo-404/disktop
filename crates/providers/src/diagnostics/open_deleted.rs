use disktop_core::domain::findings::{Finding, FindingCategory, SizeBasis, finding_size};
use disktop_core::domain::models::{Capability, CapabilityStatus, Warning};
use disktop_core::ports::providers::{
    DiscoveryEnvironment, DiscoveryResult, FindingProvider, ToolOutput,
};
use disktop_core::{CancelToken, Result};

use super::parsing::{OpenDeletedFile, parse_open_deleted};
use crate::support::{
    FindingInput, absolute_path, available, build_finding, missing_tool, safe_slug, safe_text,
};

const ID: &str = "diagnostic.open-deleted";
const VERSION: u32 = 1;
const LISTED_FILES: usize = 10;
const LISTED_HOLDERS: usize = 10;

#[derive(Clone, Copy, Debug, Default)]
pub struct OpenDeletedProvider;

impl OpenDeletedProvider {
    pub fn new() -> Self {
        Self
    }
}

impl FindingProvider for OpenDeletedProvider {
    fn id(&self) -> &str {
        ID
    }

    fn version(&self) -> u32 {
        VERSION
    }

    fn categories(&self) -> &[FindingCategory] {
        &[FindingCategory::Diagnostic]
    }

    fn probe(
        &self,
        environment: &DiscoveryEnvironment,
        cancel: &CancelToken,
    ) -> Result<Capability> {
        let outcome = environment.tools.run("lsof", &["-v"], cancel);
        Ok(
            if outcome.capability.status == CapabilityStatus::MissingTool {
                missing_tool(
                    "lsof is not installed, so files deleted while still open cannot be counted.",
                )
            } else {
                available("lsof is installed.")
            },
        )
    }

    fn discover(
        &self,
        environment: &DiscoveryEnvironment,
        cancel: &CancelToken,
    ) -> Result<DiscoveryResult> {
        let outcome = environment
            .tools
            .run("lsof", &["+L1", "-F", "pcnskDi"], cancel);
        let mut warnings: Vec<Warning> = failure(&outcome).into_iter().collect();
        let complete = warnings.is_empty();
        if complete && environment.user_id != 0 {
            warnings.push(Warning::new(
                "lsof-own-processes-only",
                "Only this account's processes were visible to lsof, so files deleted while another user's process holds them open are not counted.",
            ));
        }

        let files = parse_open_deleted(&outcome.stdout);
        let mut findings = Vec::new();
        if !files.is_empty() {
            let summary = summary_finding(&files)?;
            for file in files.iter().take(LISTED_FILES) {
                let mut finding = file_finding(file)?;
                finding.part_of = Some(summary.id.clone());
                findings.push(finding);
            }
            findings.insert(0, summary);
        }
        Ok(DiscoveryResult {
            findings,
            warnings,
            complete,
        })
    }
}

fn failure(outcome: &ToolOutput) -> Option<Warning> {
    let explanation = &outcome.capability.explanation;
    match outcome.capability.status {
        CapabilityStatus::Available => None,
        CapabilityStatus::PermissionDenied => Some(Warning::new(
            "lsof-denied",
            format!("Files deleted while still open were not counted: {explanation}"),
        )),
        _ if outcome.exit_code == Some(1) && holds_only_warnings(&outcome.stderr) => None,
        _ => Some(Warning::new(
            "lsof-failed",
            format!("Files deleted while still open were not fully counted: {explanation}"),
        )),
    }
}

fn holds_only_warnings(stderr: &str) -> bool {
    stderr.lines().all(|line| {
        line.is_empty()
            || line.starts_with(char::is_whitespace)
            || line.starts_with("lsof: WARNING:")
    })
}

fn summary_finding(files: &[OpenDeletedFile]) -> Result<Finding> {
    let total = files
        .iter()
        .filter_map(|file| file.bytes)
        .fold(0, u64::saturating_add);
    let unmeasured = files.iter().filter(|file| file.bytes.is_none()).count();
    Ok(build_finding(FindingInput {
        slug: "summary".into(),
        title: format!("{} files are deleted but still open", files.len()),
        evidence: vec![
            "The kernel keeps a deleted file's blocks until the last process holding it open closes it, which is why du and df disagree.".into(),
            format!("Held by: {}.", safe_text(&process_summary(files), 120)),
            if unmeasured == 0 {
                "Every one of them reported a size.".into()
            } else {
                format!("{unmeasured} of them reported no size, so they add nothing to the total.")
            },
            "Restarting the process holding a file is what returns its space; there is nothing here to delete.".into(),
        ],
        size: if total == 0 {
            finding_size(
                None,
                SizeBasis::Unknown,
                "lsof reported no usable size for these files.",
            )
        } else {
            finding_size(
                Some(total),
                SizeBasis::ManagerReported,
                "The sizes lsof reported, added together.",
            )
        }?,
        active: true,
        ..FindingInput::new(ID, VERSION, FindingCategory::Diagnostic)
    }))
}

fn file_finding(file: &OpenDeletedFile) -> Result<Finding> {
    let first = &file.holders[0];
    let command = safe_text(&first.command, 48);
    let process_id = safe_text(&first.process_id, 16);
    let path_tail: Vec<char> = file.path.chars().collect();
    let path_tail: String = path_tail[path_tail.len().saturating_sub(48)..]
        .iter()
        .collect();
    let evidence = if file.holders.len() == 1 {
        [
            format!("Process {process_id} ({command}) still has this deleted file open."),
            "Its space returns when that process closes the file or restarts.".into(),
        ]
    } else {
        let mut holders: Vec<String> = file
            .holders
            .iter()
            .take(LISTED_HOLDERS)
            .map(|holder| {
                format!(
                    "{} ({})",
                    safe_text(&holder.process_id, 16),
                    safe_text(&holder.command, 48)
                )
            })
            .collect();
        if file.holders.len() > LISTED_HOLDERS {
            holders.push(format!("and {} more", file.holders.len() - LISTED_HOLDERS));
        }
        [
            format!(
                "Processes {} still have this deleted file open.",
                holders.join(", ")
            ),
            "Its space returns when all of them have closed the file or restarted.".into(),
        ]
    };
    Ok(build_finding(FindingInput {
        slug: format!(
            "pid-{}-{}",
            safe_slug(&first.process_id, 16),
            safe_slug(&path_tail, 48)
        ),
        title: format!(
            "{command} is holding a deleted {}",
            safe_text(&file.path, 120)
        ),
        evidence: evidence.into(),
        paths: absolute_path(Some(&file.path)).into_iter().collect(),
        size: match file.bytes {
            None => finding_size(
                None,
                SizeBasis::Unknown,
                "lsof reported no size for this file.",
            ),
            bytes => finding_size(bytes, SizeBasis::ManagerReported, "The size lsof reported."),
        }?,
        active: true,
        ..FindingInput::new(ID, VERSION, FindingCategory::Diagnostic)
    }))
}

fn process_summary(files: &[OpenDeletedFile]) -> String {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for file in files {
        let mut commands: Vec<&str> = Vec::new();
        for holder in &file.holders {
            if !commands.contains(&holder.command.as_str()) {
                commands.push(&holder.command);
            }
        }
        for command in commands {
            match counts.iter_mut().find(|(known, _)| *known == command) {
                Some((_, count)) => *count += 1,
                None => counts.push((command, 1)),
            }
        }
    }
    counts.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    counts
        .iter()
        .take(5)
        .map(|(command, count)| format!("{command} ({count})"))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::fixture::{
        Tree, absent, answered, assert_printable, codes, discover, environment, output, status,
        tools,
    };
    use disktop_core::domain::findings::category_totals;

    fn run(reply: ToolOutput) -> DiscoveryResult {
        let mut environment = environment(Tree::default());
        environment.tools = tools(move |_, _| reply.clone());
        let result = discover(&OpenDeletedProvider, &environment);
        assert_printable(&result.findings);
        for finding in &result.findings {
            assert!(finding.available_action_ids.is_empty(), "{}", finding.id);
        }
        result
    }

    fn holder(process_id: u32, inode: u32) -> String {
        format!("p{process_id}\ncnginx\nf3\nD0x1\ns100\ni{inode}\nk0\nn/var/log/a.log\n")
    }

    #[test]
    fn a_file_held_by_several_processes_is_counted_once_everywhere() {
        let listing = [holder(1, 7), holder(2, 7), holder(2, 8)].concat();
        let result = run(answered(&listing));
        assert!(result.complete);
        assert_eq!(result.findings.len(), 3);
        let summary = &result.findings[0];
        assert_eq!(summary.id, "diagnostic.open-deleted:summary");
        assert_eq!(summary.title, "2 files are deleted but still open");
        assert_eq!(summary.size.bytes, Some(200));
        assert_eq!(summary.evidence[1], "Held by: nginx (2).");
        assert!(result.findings[1].evidence[0].contains("Processes 1 (nginx), 2 (nginx)"));
        assert!(result.findings[2].evidence[0].starts_with("Process 2 (nginx)"));
        let total = &category_totals(&result.findings)[0];
        assert_eq!((total.bytes, total.nested), (200, 2));
    }

    #[test]
    fn only_a_clean_empty_answer_means_nothing_is_held_open() {
        let missing = CapabilityStatus::MissingTool;
        let with_stderr = |stderr: &str, exit_code| ToolOutput {
            stderr: stderr.into(),
            ..output(missing, "lsof failed.", "", exit_code)
        };
        let warning = "lsof: WARNING: can't stat() overlay file system /var/lib/docker\n      Output information may be incomplete.\n";
        for (reply, complete, code) in [
            (answered(""), true, "lsof-own-processes-only"),
            (with_stderr("", Some(1)), true, "lsof-own-processes-only"),
            (
                with_stderr(warning, Some(1)),
                true,
                "lsof-own-processes-only",
            ),
            (
                with_stderr("lsof: unknown option\n", Some(1)),
                false,
                "lsof-failed",
            ),
            (with_stderr("", None), false, "lsof-failed"),
            (
                output(CapabilityStatus::PermissionDenied, "Refused.", "", Some(1)),
                false,
                "lsof-denied",
            ),
        ] {
            let result = run(reply);
            assert!(result.findings.is_empty());
            assert_eq!(result.complete, complete, "{code}");
            assert_eq!(codes(&result), [code]);
        }

        let stopped = output(missing, "lsof was stopped.", &holder(1, 7), None);
        let result = run(stopped);
        assert_eq!(result.findings.len(), 2);
        assert!(!result.complete);
    }

    #[test]
    fn root_sees_every_process_so_nothing_is_said_about_others() {
        let mut environment = environment(Tree::default());
        environment.user_id = 0;
        let port = tools(|_, _| answered(""));
        environment.tools = port.clone();
        assert!(
            discover(&OpenDeletedProvider, &environment)
                .warnings
                .is_empty()
        );
        assert_eq!(*port.calls.lock().unwrap(), ["lsof +L1 -F pcnskDi"]);
    }

    #[test]
    fn a_process_or_path_cannot_command_the_terminal() {
        let result = run(answered(
            "p1\ncevil\u{1b}[31m\ns100\nk0\nn/home/example/re\u{1b}[2Jport (deleted)\n",
        ));
        assert_eq!(result.findings.len(), 2);
    }

    #[test]
    fn an_absent_lsof_is_a_missing_tool() {
        let mut environment = environment(Tree::default());
        environment.tools = tools(|_, _| absent());
        assert_eq!(
            status(&OpenDeletedProvider, &environment),
            CapabilityStatus::MissingTool
        );
    }
}
