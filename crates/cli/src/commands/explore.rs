use disktop_app::explore::{
    ExploreOutcome, ExploreRequest, OwnerShare, bounded_limit, older_than_nanoseconds, parse_size,
};
use disktop_core::domain::models::{
    Capability, CapabilityStatus, EntryKind, IndexedEntry, RawPath, Warning,
};
use disktop_core::domain::paths::scan_reaches;
use disktop_core::ports::scan::{Accounting, EntryFilter, EntrySort, SortOrder};
use disktop_core::ports::snapshots::SnapshotSummary;
use disktop_core::{Error, Result};
use serde_json::{Value, json};

use super::{
    count_up_to, emit, exit_for, is_cursor, print_lines, print_warnings, refuse_input,
    refuse_unsupported, whole_number,
};
use crate::context::CliContext;
use crate::interrupt::{Interruptible, interruptible};
use crate::output::{
    encode_capability, encode_completeness, encode_indexed_entry, encode_type_total,
};
use crate::text::{UnenteredContext, entry_lines, owner_lines, type_total_lines};

#[derive(Clone, Debug, Default)]
pub struct ExploreOptions {
    pub as_json: bool,
    pub path: Option<String>,
    pub sort: Option<String>,
    pub order: Option<String>,
    pub kind: Option<String>,
    pub min_size: Option<String>,
    pub max_size: Option<String>,
    pub extension: Option<String>,
    pub name: Option<String>,
    pub older_than_days: Option<String>,
    pub limit: Option<String>,
    pub cursor: Option<String>,
    pub type_totals: bool,
    pub owners: bool,
}

pub fn run_explore(context: &CliContext, options: &ExploreOptions) -> Result<i32> {
    let refuse = |message: String| Ok(refuse_input(context, "explore", options.as_json, message));
    let wanted = context.resolve_path(options.path.as_deref().unwrap_or("."));
    let shown = wanted.display();
    let Some(snapshot) = newest_covering(context, &wanted)? else {
        return refuse(format!(
            "No stored scan covers {shown}. Run 'disktop scan {shown}' first."
        ));
    };
    if options
        .cursor
        .as_deref()
        .is_some_and(|cursor| !is_cursor(cursor))
    {
        return refuse(
            "'--cursor' takes a cursor Disktop printed. Run the command without it to start again."
                .to_owned(),
        );
    }
    let limit = options
        .limit
        .as_deref()
        .map(|limit| count_up_to(limit, 1000));
    if limit == Some(None) {
        return refuse("'--limit' accepts a whole number of entries from 1 to 1000.".to_owned());
    }
    let filter = match build_filter(context, options, &wanted) {
        Ok(filter) => filter,
        Err(message) => return refuse(message.to_owned()),
    };

    let sort = options.sort.as_deref().and_then(EntrySort::parse);
    let sort = sort.unwrap_or(EntrySort::Allocated);
    let order = options.order.as_deref().and_then(SortOrder::parse);
    let order = order.unwrap_or(SortOrder::Descending);
    let request = ExploreRequest {
        scan_id: snapshot.scan_id.clone(),
        filter: Some(filter),
        sort: Some(sort),
        order: Some(order),
        limit: Some(bounded_limit(limit.flatten())),
        cursor: options.cursor.clone(),
        include_type_totals: options.type_totals,
        include_owner_totals: options.owners,
    };
    let page = match interruptible(context, |cancel| {
        context.storage.explore.page(&request, cancel)
    }) {
        Err(Error::StaleScanIndex { message, .. }) => {
            return refuse(format!(
                "{message} Run 'disktop scan {shown}' and explore again."
            ));
        }
        Err(Error::Invalid(message)) if options.cursor.is_some() => return refuse(message),
        Err(error) => return Err(error),
        Ok(Interruptible {
            value: ExploreOutcome::Unavailable(capability),
            ..
        }) => {
            let message = format!(
                "Disktop cannot read the index on this machine: {}",
                capability.explanation
            );
            return Ok(refuse_unsupported(
                context,
                "explore",
                options.as_json,
                message,
            ));
        }
        Ok(Interruptible {
            value: ExploreOutcome::Page(page),
            ..
        }) => page,
    };

    let complete = snapshot.completeness.complete;
    let exit_code = exit_for(complete);
    let mut warnings = scan_warnings(&snapshot);
    if page.owners.is_some() {
        warnings.extend(owner_warnings(&snapshot, page.names_read == Some(true)));
    }

    if options.as_json {
        let available = Capability {
            status: CapabilityStatus::Available,
            explanation: "The index answered from a stored scan.".to_owned(),
        };
        let mut data = json!({
            "capability": encode_capability(&available),
            "scanId": snapshot.scan_id,
            "snapshotId": snapshot.id,
            "sort": sort.as_str(),
            "order": order.as_str(),
            "entries": encode_entries(&page.entries),
        });
        if let Some(cursor) = &page.next_cursor {
            data["nextCursor"] = json!(cursor);
        }
        if let Some(totals) = &page.type_totals {
            data["typeTotals"] = totals.iter().map(encode_type_total).collect();
        }
        if let Some(owners) = &page.owners {
            data["owners"] = owners.iter().map(encode_owner).collect();
        }
        data["completeness"] = encode_completeness(&snapshot.completeness);
        emit(context, "explore", complete, exit_code, &warnings, data);
        return Ok(exit_code);
    }

    let units = context.settings.units;
    let accounting = if sort == EntrySort::Apparent {
        Accounting::Apparent
    } else {
        snapshot.scope.accounting
    };
    let unentered = UnenteredContext {
        excluded_mounts: snapshot.completeness.excluded_mounts.clone(),
    };
    print_lines(
        context,
        entry_lines(&page.entries, units, accounting, Some(&unentered)),
    );
    if let Some(totals) = &page.type_totals {
        context.output.stdout("\n");
        print_lines(context, type_total_lines(totals, units));
    }
    if let Some(owners) = &page.owners {
        context.output.stdout("\n");
        print_lines(context, owner_lines(owners, units));
    }
    print_more(context, page.next_cursor.as_deref());
    print_warnings(context, &warnings);
    Ok(exit_code)
}

pub(super) fn print_more(context: &CliContext, next_cursor: Option<&str>) {
    if let Some(cursor) = next_cursor {
        context.output.stderr(&format!(
            "More entries remain. Continue with --cursor {cursor}\n"
        ));
    }
}

pub(super) fn encode_entries(entries: &[IndexedEntry]) -> Value {
    entries.iter().map(encode_indexed_entry).collect()
}

pub(super) fn scan_warnings(snapshot: &SnapshotSummary) -> Vec<Warning> {
    if snapshot.completeness.complete {
        Vec::new()
    } else {
        snapshot.completeness.warnings.clone()
    }
}

fn encode_owner(owner: &OwnerShare) -> Value {
    let mut encoded = json!({ "ownerId": owner.owner_id.to_string() });
    if let Some(name) = &owner.name {
        encoded["name"] = json!(name);
    }
    encoded["entries"] = json!(owner.entries.to_string());
    encoded["allocatedBytes"] = json!(owner.allocated_bytes.to_string());
    encoded["apparentBytes"] = json!(owner.apparent_bytes.to_string());
    encoded
}

fn owner_warnings(snapshot: &SnapshotSummary, names_read: bool) -> Vec<Warning> {
    let mut warnings = Vec::new();
    let unread = snapshot.completeness.inaccessible_directories;
    if unread > 0 || !snapshot.completeness.complete {
        let noun = if unread == 1 {
            "directory"
        } else {
            "directories"
        };
        warnings.push(Warning::new(
            "owners-floor",
            format!(
                "The scan could not read {unread} {noun}, so each owner's total is a floor. Reading them needs an administrator scan: 'disktop scan --sudo'."
            ),
        ));
    }
    if !names_read {
        warnings.push(Warning::new(
            "passwd-unreadable",
            "Account names could not be read, so owners are listed by their numeric id.",
        ));
    }
    warnings
}

pub fn newest_covering(context: &CliContext, wanted: &RawPath) -> Result<Option<SnapshotSummary>> {
    let snapshots = context.storage.snapshots.list()?;
    Ok(snapshots.into_iter().find(|snapshot| {
        let scope = &snapshot.scope;
        let skipped = &snapshot.completeness.excluded_mounts;
        scan_reaches(&scope.roots, &scope.excludes, skipped, wanted)
    }))
}

fn build_filter(
    context: &CliContext,
    options: &ExploreOptions,
    wanted: &RawPath,
) -> std::result::Result<EntryFilter, &'static str> {
    let size = |given: &Option<String>| match given.as_deref().map(parse_size) {
        Some(None) => Err("'--min-size' and '--max-size' accept a size such as 1GiB or 4096."),
        parsed => Ok(parsed.flatten()),
    };
    let minimum = size(&options.min_size)?;
    let maximum = size(&options.max_size)?;
    let modified_before = match options.older_than_days.as_deref() {
        None => None,
        Some(days) => {
            let days = whole_number(days)
                .and_then(|days| u32::try_from(days).ok())
                .ok_or("'--older-than' accepts a whole number of days.")?;
            Some(older_than_nanoseconds(context.now(), days))
        }
    };
    Ok(EntryFilter {
        under_path: Some(wanted.clone()),
        min_allocated_bytes: minimum,
        max_allocated_bytes: maximum,
        extension: options
            .extension
            .as_deref()
            .map(|extension| extension.strip_prefix('.').unwrap_or(extension).to_owned()),
        name_contains: options.name.clone(),
        modified_before_nanoseconds: modified_before,
        kinds: options
            .kind
            .as_deref()
            .and_then(EntryKind::parse)
            .map(|kind| vec![kind]),
        ..EntryFilter::default()
    })
}

#[cfg(test)]
mod tests {
    use disktop_core::domain::models::NotEntered;
    use disktop_core::domain::time::Timestamp;
    use disktop_core::ports::scan::{EntryPage, OwnerTotal, TypeTotal};

    use super::*;
    use crate::commands::testing::{Fake, entry, incomplete, path, snapshot};

    #[test]
    fn json_returns_one_page_of_the_newest_scan_covering_the_path() {
        let fake = Fake::new();
        fake.index_replies(|query| {
            Ok(EntryPage {
                entries: vec![entry("9182", "/home/example/projects/node_modules")],
                type_totals: query.include_type_totals.then(|| {
                    vec![TypeTotal {
                        extension: "log".into(),
                        entries: 12,
                        allocated_bytes: 4096,
                        apparent_bytes: 4000,
                    }]
                }),
                ..EntryPage::default()
            })
        });
        let ran = fake.run(&["explore", "--type-totals", "--json"]);
        assert_eq!(ran.status, 0);
        let data = &ran.envelope()["data"];
        assert_eq!(data["scanId"], "scan-1");
        assert_eq!(
            data["entries"][0]["path"]["display"],
            "/home/example/projects/node_modules"
        );
        assert_eq!(data["entries"][0]["allocatedBytes"], "19757268992");
        assert_eq!(data["typeTotals"][0]["extension"], "log");
    }

    #[test]
    fn a_path_no_scan_covers_names_the_command_that_makes_one() {
        let ran = Fake::new().run(&["explore", "/var/log", "--json"]);
        assert_eq!(ran.status, 2);
        let (code, message) = ran.error();
        assert_eq!(code, "invalid-input");
        assert!(message.contains("disktop scan /var/log"));
    }

    #[test]
    fn filters_and_the_path_reach_the_index() {
        let fake = Fake::new();
        fake.run(&[
            "explore",
            "/home/example/projects/api",
            "--sort",
            "modified",
            "--order",
            "ascending",
            "--min-size",
            "1GiB",
            "--max-size",
            "2GiB",
            "--ext",
            ".log",
            "--name",
            "cache",
            "--kind",
            "file",
            "--limit",
            "5",
            "--older-than",
            "1",
            "--json",
        ]);
        let query = fake.last_query();
        let yesterday = Timestamp::parse_iso("2026-09-28T08:15:04.117Z").unwrap();
        let yesterday = i128::from(yesterday.millis()) * 1_000_000;
        assert_eq!(query.sort, EntrySort::Modified);
        assert_eq!(query.order, SortOrder::Ascending);
        assert_eq!(query.limit, 5);
        assert_eq!(
            query.filter,
            EntryFilter {
                under_path: Some(path("/home/example/projects/api")),
                min_allocated_bytes: Some(1 << 30),
                max_allocated_bytes: Some(2 << 30),
                extension: Some("log".into()),
                name_contains: Some("cache".into()),
                kinds: Some(vec![EntryKind::File]),
                modified_before_nanoseconds: Some(yesterday),
                ..EntryFilter::default()
            }
        );
    }

    #[test]
    fn a_page_of_a_partial_scan_exits_3_with_the_scans_warnings() {
        let fake = Fake::new();
        let mut partial = snapshot("snap-1");
        partial.completeness = incomplete(2, "inaccessible-directory");
        fake.store_only(vec![partial]);
        let ran = fake.run(&["explore", "--json"]);
        assert_eq!(ran.status, 3);
        assert_eq!(ran.envelope()["status"], "incomplete");
        assert_eq!(ran.warning_codes(), ["inaccessible-directory"]);
    }

    #[test]
    fn mangled_values_are_refused_in_the_envelope() {
        for args in [
            ["--cursor", "not a cursor!"],
            ["--limit", "abc"],
            ["--limit", "1001"],
            ["--limit", "0"],
            ["--min-size", "big"],
            ["--max-size", "big"],
            ["--older-than", "01"],
        ] {
            let ran = Fake::new().run(&["explore", args[0], args[1], "--json"]);
            assert_eq!(ran.status, 2, "{args:?}");
            let (code, message) = ran.error();
            assert_eq!(code, "invalid-input");
            assert!(message.contains(args[0]), "{message}");
        }
    }

    #[test]
    fn another_page_is_offered_when_more_entries_remain() {
        let fake = Fake::new();
        fake.index_replies(|_| {
            Ok(EntryPage {
                next_cursor: Some("c0ffee".into()),
                ..EntryPage::default()
            })
        });
        let ran = fake.run(&["explore"]);
        assert!(ran.err.contains("Continue with --cursor c0ffee"));
    }

    fn with_owners(partial: bool) -> Fake {
        let fake = Fake::new();
        let mut stored = snapshot("snap-1");
        if partial {
            stored.completeness = incomplete(3, "permission-denied");
        }
        fake.store_only(vec![stored]);
        fake.index_replies(|query| {
            assert!(query.include_owner_totals);
            let owner = |owner_id, entries, allocated_bytes| OwnerTotal {
                owner_id,
                entries,
                allocated_bytes,
                apparent_bytes: 4000,
            };
            Ok(EntryPage {
                owner_totals: Some(vec![owner(1000, 1200, 9_000_000), owner(1001, 30, 4096)]),
                ..EntryPage::default()
            })
        });
        fake
    }

    #[test]
    fn owners_are_named_where_known() {
        let ran = with_owners(false).run(&["explore", "--owners", "--json"]);
        assert_eq!(ran.status, 0);
        assert_eq!(
            ran.envelope()["data"]["owners"],
            json!([
                { "ownerId": "1000", "name": "alice", "entries": "1200", "allocatedBytes": "9000000", "apparentBytes": "4000" },
                { "ownerId": "1001", "entries": "30", "allocatedBytes": "4096", "apparentBytes": "4000" },
            ])
        );
        let text = with_owners(false).run(&["explore", "--owners"]);
        assert!(text.out.contains("alice (1000)"));
        assert!(text.out.contains("user 1001"));
    }

    #[test]
    fn owner_totals_from_a_partial_scan_are_floors() {
        let ran = with_owners(true).run(&["explore", "--owners", "--json"]);
        assert_eq!(ran.status, 3);
        assert_eq!(ran.warning_codes(), ["permission-denied", "owners-floor"]);
        assert!(ran.out.contains("needs an administrator scan"));
    }

    #[test]
    fn unread_account_names_are_said() {
        let codes = |read| -> Vec<_> {
            owner_warnings(&snapshot("snap-1"), read)
                .into_iter()
                .map(|warning| warning.code)
                .collect()
        };
        assert_eq!(codes(false), ["passwd-unreadable"]);
        assert!(codes(true).is_empty());
    }

    #[test]
    fn an_unanswerable_path_repeats_the_index_and_says_to_scan() {
        for said in [
            "That scan is not in the index.",
            "That path is not in this scan.",
        ] {
            let fake = Fake::new();
            fake.index_replies(move |query| {
                Err(Error::StaleScanIndex {
                    scan_id: query.scan_id.clone(),
                    message: said.into(),
                })
            });
            let ran = fake.run(&["explore", "--json"]);
            assert_eq!(ran.status, 2);
            let (code, message) = ran.error();
            assert_eq!(code, "invalid-input");
            assert!(message.starts_with(said), "{message}");
            assert!(message.contains("disktop scan"));
        }
    }

    #[test]
    fn a_cursor_the_index_rejects_is_bad_input() {
        for args in [&["explore"][..], &["find", "empty"]] {
            let fake = Fake::new();
            fake.index_replies(|_| Err(Error::Invalid("That cursor is old.".into())));
            *fake.actions.find.lock().unwrap() =
                Box::new(|_| Err(Error::Invalid("That cursor is old.".into())));
            let ran = fake.run(&[args, &["--cursor", "abcd", "--json"]].concat());
            assert_eq!(ran.status, 2);
            assert_eq!(ran.envelope()["command"], args[0]);
            assert_eq!(
                ran.error(),
                ("invalid-input".into(), "That cursor is old.".into())
            );
        }
    }

    #[test]
    fn an_unexpected_failure_is_not_answered_here() {
        let fake = Fake::new();
        fake.index_replies(|_| Err(Error::Internal("unrepeatable".into())));
        let failed = fake.try_run(&["explore", "--json"]);
        assert_eq!(failed.err(), Some(Error::Internal("unrepeatable".into())));
    }

    #[test]
    fn a_directory_the_scan_never_entered_is_unknown_never_empty() {
        let fake = Fake::new();
        fake.index_replies(|_| {
            let unread = |id: &str, name: &str, reason| {
                let mut row = entry(id, &format!("/home/example/projects/{name}"));
                row.not_entered = Some(reason);
                row
            };
            Ok(EntryPage {
                entries: vec![
                    unread("1", "usb", NotEntered::OtherFilesystem),
                    unread("2", "locked", NotEntered::Permission),
                ],
                ..EntryPage::default()
            })
        });
        let ran = fake.run(&["explore"]);
        for name in ["/usb (", "/locked ("] {
            let line = ran.out.lines().find(|line| line.contains(name)).unwrap();
            assert!(line.trim_start().starts_with('?'), "{line}");
        }
    }

    #[test]
    fn text_stays_within_80_columns() {
        let ran = Fake::new().run(&["explore"]);
        assert!(ran.out.lines().all(|line| line.chars().count() <= 80));
    }
}
