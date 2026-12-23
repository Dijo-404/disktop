use std::collections::BTreeMap;

use disktop_app::duplicates::{DecidedGroup, DuplicateOutcome};
use disktop_app::explore::{ExploreOutcome, ExploreRequest};
use disktop_app::find::{FindKind, FindOutcome, FindRequest};
use disktop_app::snapshots::{ChangeKind, DiffOutcome, SNAPSHOT_DIRECTORIES, incompatibilities};
use disktop_core::domain::duplicates::{KeepDecision, KeepRule};
use disktop_core::domain::models::{EntryKind, IndexedEntry, NotEntered};
use disktop_core::domain::paths::{RawPath, scan_reaches};
use disktop_core::domain::staleness::stale_before_nanoseconds;
use disktop_core::domain::time::Timestamp;
use disktop_core::ports::scan::{Accounting, EntryFilter, EntrySort, SortOrder};
use disktop_core::ports::snapshots::SnapshotSummary;
use disktop_core::{Error, Result};

use super::tasks::{Task, TaskKind, nothing_to_recover};
use super::{Controller, MAX_ROWS, PAGE_ROWS};
use crate::search::{SearchQuery, search_filter};
use crate::state::{
    AppState, Dialog, DuplicateTotals, ExploreMode, ExploreRow, ExploreState, OpenDirectory,
    Picker, ScanScope, Tab, Tone, TrailStep, Trend,
};
use crate::text::group_digits;
use crate::views::explore::{can_go_up, not_entered, place};

const TREND_SCANS: usize = 24;

struct Destination {
    path: RawPath,
    selected: usize,
    select: Option<RawPath>,
    sort: EntrySort,
}

impl Controller {
    pub(super) fn open_explore(&mut self, path: Option<RawPath>, offer_scan: bool) {
        self.tasks.supersede(TaskKind::Duplicates);
        self.state.explore.loading = true;
        let sort = self.state.explore.sort;
        self.run(TaskKind::Explore, None, failed, move |task| {
            let snapshots = task.services.snapshots(&task.cancel)?;
            let snapshot = match &path {
                None => snapshots.first(),
                Some(wanted) => snapshots.iter().find(|candidate| covers(candidate, wanted)),
            };
            let Some(snapshot) = snapshot.cloned() else {
                task.update(move |controller| controller.nothing_scanned(path, offer_scan));
                return Ok(());
            };
            let root = path.unwrap_or_else(|| {
                let first = snapshot.scope.roots.first();
                first
                    .cloned()
                    .unwrap_or_else(|| task.services.home().clone())
            });
            let (shown, opened) = (snapshot.clone(), root.clone());
            task.update(move |controller| {
                let explore = &mut controller.state.explore;
                explore.root = Some(opened);
                explore.snapshot = Some(shown);
                explore.mode = ExploreMode::Browse;
                explore.directory = None;
                explore.trail.clear();
                explore.trend = None;
                explore.growth.clear();
                explore.type_totals = None;
                clear_rows(&mut controller.state);
            });
            let destination = Destination {
                path: root,
                selected: 0,
                select: None,
                sort,
            };
            list_directory(task, &snapshot, destination)?;
            task.update(move |controller| controller.load_trend(snapshot, snapshots));
            Ok(())
        });
    }

    fn nothing_scanned(&mut self, path: Option<RawPath>, offer_scan: bool) {
        let explore = &mut self.state.explore;
        explore.root = path.clone();
        explore.snapshot = None;
        explore.directory = None;
        explore.trail.clear();
        explore.trend = None;
        explore.growth.clear();
        explore.type_totals = None;
        explore.loading = false;
        clear_rows(&mut self.state);
        if offer_scan && self.state.dialog.is_none() {
            let current = path
                .clone()
                .map_or(ScanScope::Everything, ScanScope::Directory);
            self.offer_scan(
                path.as_ref(),
                &current,
                Some("Nothing has been scanned here yet."),
            );
        }
    }

    pub(super) fn load_directory(
        &mut self,
        path: RawPath,
        selected: usize,
        select: Option<RawPath>,
    ) {
        self.list(path, selected, select, self.state.explore.sort);
    }

    fn list(&mut self, path: RawPath, selected: usize, select: Option<RawPath>, sort: EntrySort) {
        let Some(snapshot) = self.state.explore.snapshot.clone() else {
            return;
        };
        self.tasks.supersede(TaskKind::Duplicates);
        self.state.explore.loading = true;
        self.run(TaskKind::Explore, None, failed, move |task| {
            let destination = Destination {
                path,
                selected,
                select,
                sort,
            };
            list_directory(task, &snapshot, destination)
        });
    }

    pub(super) fn place(&self) -> Option<RawPath> {
        place(&self.state.explore).cloned()
    }

    pub(super) fn sort_by(&mut self, sort: EntrySort) {
        self.reload(None, sort);
    }

    pub(super) fn enter_mode(&mut self, mode: ExploreMode, search: Option<SearchQuery>) {
        let explore = &mut self.state.explore;
        explore.mode = mode;
        explore.search = search;
        clear_rows(&mut self.state);
        self.reload(None, self.state.explore.sort);
    }

    fn reload(&mut self, cursor: Option<String>, sort: EntrySort) {
        let mode = self.state.explore.mode;
        let (Some(snapshot), Some(place)) = (self.state.explore.snapshot.clone(), self.place())
        else {
            return;
        };
        match mode {
            ExploreMode::Browse if cursor.is_none() => self.list(place, 0, None, sort),
            ExploreMode::Duplicates => self.find_duplicates(place, snapshot),
            _ => self.load_rows(place, snapshot, cursor, sort),
        }
    }

    fn load_rows(
        &mut self,
        place: RawPath,
        snapshot: SnapshotSummary,
        cursor: Option<String>,
        sort: EntrySort,
    ) {
        self.tasks.supersede(TaskKind::Duplicates);
        let explore = &mut self.state.explore;
        explore.loading = true;
        let mode = explore.mode;
        let stale_days = explore.stale_days;
        let search = explore.search.clone();
        let parent = explore
            .directory
            .as_ref()
            .map(|directory| directory.id.clone());
        self.run(TaskKind::Explore, None, failed, move |task| {
            let now = task.services.now();
            let scan_id = snapshot.scan_id;
            let more = cursor.is_some();
            let find = match mode {
                ExploreMode::Stale => Some(FindKind::Stale),
                ExploreMode::Empty => Some(FindKind::Empty),
                ExploreMode::Broken => Some(FindKind::Broken),
                _ => None,
            };
            let mut basis = None;
            let page = if let Some(kind) = find {
                let request = FindRequest {
                    kind,
                    scan_id,
                    path: place,
                    limit: Some(PAGE_ROWS),
                    cursor,
                    rule: None,
                    keep_under: None,
                    minimum_bytes: None,
                    stale_before_nanoseconds: match kind {
                        FindKind::Stale => Some(stale_before_nanoseconds(now, stale_days)?),
                        _ => None,
                    },
                };
                task.services
                    .find(&request, &task.cancel)
                    .map(|outcome| match outcome {
                        FindOutcome::Found {
                            entries,
                            next_cursor,
                        } => Ok((entries, next_cursor)),
                        FindOutcome::Stale {
                            entries,
                            next_cursor,
                            basis: found,
                        } => {
                            basis = Some(found);
                            Ok((entries, next_cursor))
                        }
                        FindOutcome::Refused(failure) => Err(failure.message),
                        FindOutcome::Unavailable(capability) => Err(capability.explanation),
                        FindOutcome::Duplicates(_) => Err("Unexpected answer.".into()),
                    })
            } else {
                let filter = match mode {
                    ExploreMode::Browse => EntryFilter {
                        parent_id: parent,
                        ..EntryFilter::default()
                    },
                    ExploreMode::Largest => EntryFilter {
                        under_path: Some(place),
                        kinds: Some(vec![EntryKind::File]),
                        ..EntryFilter::default()
                    },
                    _ => EntryFilter {
                        under_path: Some(place),
                        ..search
                            .map(|query| search_filter(&query, now))
                            .unwrap_or_default()
                    },
                };
                let ranked = if mode == ExploreMode::Largest {
                    EntrySort::Allocated
                } else {
                    sort
                };
                let request = ExploreRequest {
                    scan_id,
                    filter: Some(filter),
                    sort: Some(ranked),
                    order: Some(order_for(ranked)),
                    limit: Some(PAGE_ROWS),
                    cursor,
                    ..ExploreRequest::default()
                };
                task.services
                    .page(&request, &task.cancel)
                    .map(|outcome| match outcome {
                        ExploreOutcome::Page(page) => Ok((page.entries, page.next_cursor)),
                        ExploreOutcome::Unavailable(capability) => Err(capability.explanation),
                    })
            };
            let page = match page {
                Err(Error::StaleScanIndex { message, .. }) => Err(scan_again(&message)),
                other => other?,
            };
            task.update(move |controller| {
                let explore = &mut controller.state.explore;
                explore.loading = false;
                match page {
                    Err(reason) => show_reason(&mut controller.state, reason),
                    Ok((entries, next_cursor)) => {
                        if !more {
                            explore.rows.clear();
                            explore.checked.clear();
                            explore.selected = 0;
                        }
                        explore
                            .rows
                            .extend(entries.into_iter().map(ExploreRow::Entry));
                        explore.next_cursor = next_cursor;
                        explore.empty = None;
                        explore.sort = sort;
                        if basis.is_some() {
                            explore.stale_basis = basis;
                        }
                    }
                }
            });
            Ok(())
        });
    }

    fn find_duplicates(&mut self, place: RawPath, snapshot: SnapshotSummary) {
        self.tasks.supersede(TaskKind::Explore);
        self.state.explore.loading = true;
        let busy = self.busy(
            "Comparing file contents",
            Some("sizes, then edges, then whole files".into()),
            true,
        );
        self.run(TaskKind::Duplicates, busy, failed, move |task| {
            let request = FindRequest {
                kind: FindKind::Duplicates,
                scan_id: snapshot.scan_id,
                path: place,
                limit: Some(PAGE_ROWS),
                cursor: None,
                rule: Some(KeepRule::Oldest),
                keep_under: None,
                minimum_bytes: None,
                stale_before_nanoseconds: None,
            };
            let outcome = task.services.find(&request, &task.cancel)?;
            task.update(move |controller| {
                controller.state.explore.loading = false;
                let reason = match outcome {
                    FindOutcome::Duplicates(DuplicateOutcome::Found {
                        groups,
                        reclaimable_bytes,
                        complete,
                        warnings,
                        ..
                    }) => {
                        let totals = DuplicateTotals {
                            reclaimable: reclaimable_bytes,
                            complete,
                            warnings,
                        };
                        show_duplicates(&mut controller.state, groups, totals);
                        return;
                    }
                    FindOutcome::Refused(failure)
                    | FindOutcome::Duplicates(DuplicateOutcome::Refused(failure)) => {
                        failure.message
                    }
                    FindOutcome::Unavailable(capability)
                    | FindOutcome::Duplicates(DuplicateOutcome::Unavailable(capability)) => {
                        capability.explanation
                    }
                    _ => "Unexpected answer.".into(),
                };
                show_reason(&mut controller.state, reason);
            });
            Ok(())
        });
    }

    fn load_trend(&mut self, snapshot: SnapshotSummary, snapshots: Vec<SnapshotSummary>) {
        self.run(TaskKind::Trend, None, nothing_to_recover, move |task| {
            if stopped_early(&snapshot) {
                return Ok(());
            }
            let mut comparable: Vec<&SnapshotSummary> = snapshots
                .iter()
                .filter(|candidate| {
                    !stopped_early(candidate)
                        && incompatibilities(&candidate.scope, &snapshot.scope).is_empty()
                })
                .collect();
            comparable.sort_by_key(|candidate| Timestamp::parse_iso(&candidate.scanned_at));
            let comparable = &comparable[comparable.len().saturating_sub(TREND_SCANS)..];
            let position = comparable
                .iter()
                .position(|candidate| candidate.id == snapshot.id);
            let previous = position.and_then(|index| comparable.get(index.checked_sub(1)?));
            let mut growth = BTreeMap::new();
            if let Some(previous) = previous
                && let DiffOutcome::Diff(diff) =
                    task.services
                        .diff(&previous.id, &snapshot.id, &task.cancel)?
            {
                let listed_all = previous.directories.len() < SNAPSHOT_DIRECTORIES;
                growth = diff
                    .directories
                    .into_iter()
                    .filter(|change| match change.kind {
                        ChangeKind::Grew | ChangeKind::Shrank => true,
                        ChangeKind::Added => listed_all && change.delta_bytes != 0,
                        ChangeKind::Removed | ChangeKind::Unchanged => false,
                    })
                    .map(|change| (change.path, change.delta_bytes))
                    .collect();
            }
            let trend = trend(comparable, &snapshot);
            task.update(move |controller| {
                let explore = &mut controller.state.explore;
                if explore
                    .snapshot
                    .as_ref()
                    .is_some_and(|shown| shown.id == snapshot.id)
                {
                    explore.growth = growth;
                    explore.trend = trend;
                }
            });
            Ok(())
        });
    }

    pub(super) fn enter_directory(&mut self) {
        if self.state.explore.loading {
            return;
        }
        let Some(ExploreRow::Entry(entry)) = self.state.selected_explore_row() else {
            return;
        };
        if entry.kind != EntryKind::Directory {
            return;
        }
        let path = entry.path.clone();
        let explore = &mut self.state.explore;
        if explore.mode != ExploreMode::Browse {
            explore.mode = ExploreMode::Browse;
            explore.trail.clear();
            clear_rows(&mut self.state);
        } else if let Some(directory) = &explore.directory {
            explore.trail.push(TrailStep {
                path: directory.path.clone(),
                selected: explore.selected,
            });
        }
        self.load_directory(path, 0, None);
    }

    pub(super) fn explore_up(&mut self) {
        let explore = &mut self.state.explore;
        if explore.mode != ExploreMode::Browse {
            self.enter_mode(ExploreMode::Browse, None);
            return;
        }
        if let Some(open) = &explore.directory
            && !explore.loading
            && !explore.rows.is_empty()
        {
            explore.trail.retain(|step| step.path != open.path);
        }
        let (loading, open) = (explore.loading, explore.directory.as_ref());
        let direct = |step: &mut TrailStep| {
            loading
                || open.is_none_or(|open| {
                    step.path == open.path || parent_path(&open.path).as_ref() == Some(&step.path)
                })
        };
        if let Some(step) = explore.trail.pop_if(direct) {
            self.load_directory(step.path, step.selected, None);
            return;
        }
        let Some(current) = self.place() else { return };
        let inside = can_go_up(&self.state.explore);
        match parent_path(&current).filter(|_| inside) {
            Some(parent) => self.load_directory(parent, 0, Some(current)),
            None if current.bytes() == b"/" => {
                self.state
                    .notify("This is the top of the scan.", Tone::Info);
            }
            None => self.state.notify(
                "This is the top of the scan. Scan a parent directory to go higher.",
                Tone::Info,
            ),
        }
    }

    pub(super) fn load_more(&mut self) {
        let explore = &self.state.explore;
        if explore.mode == ExploreMode::Duplicates || self.tasks.has(TaskKind::Explore) {
            return;
        }
        let Some(cursor) = explore.next_cursor.clone() else {
            return;
        };
        if explore.rows.len() >= MAX_ROWS {
            let text = format!(
                "Showing the first {} rows. Press / to narrow the list.",
                group_digits(MAX_ROWS as u64)
            );
            self.state.notify(text, Tone::Info);
            return;
        }
        self.reload(Some(cursor), self.state.explore.sort);
    }

    pub(super) fn pick_sort(&mut self) {
        let explore = &self.state.explore;
        if self.state.tab == Tab::Explore
            && explore.snapshot.is_some()
            && explore.mode != ExploreMode::Duplicates
        {
            self.state.dialog = Some(Dialog::Picker(Picker::sort(explore.sort)));
        }
    }

    pub(super) fn pick_finder(&mut self) {
        let explore = &self.state.explore;
        if self.state.tab == Tab::Explore && explore.snapshot.is_some() {
            let picker = Picker::find(explore.mode, explore.stale_days);
            self.state.dialog = Some(Dialog::Picker(picker));
        }
    }

    pub(super) fn pick_file_type(&mut self) {
        let explore = &self.state.explore;
        if self.state.tab != Tab::Explore || explore.snapshot.is_none() {
            return;
        }
        let Some(totals) = explore
            .type_totals
            .as_ref()
            .filter(|totals| !totals.is_empty())
        else {
            self.state.notify(
                "No file types are known for this directory yet.",
                Tone::Info,
            );
            return;
        };
        let current = explore
            .search
            .as_ref()
            .and_then(|query| query.extension.as_deref());
        let picker = Picker::file_types(totals, current, self.state.units);
        self.state.dialog = Some(Dialog::Picker(picker));
    }

    pub(super) fn show_file_type(&mut self, extension: Option<String>) {
        let Some(extension) = extension else {
            self.enter_mode(ExploreMode::Browse, None);
            return;
        };
        let query = SearchQuery {
            text: format!(".{extension}"),
            extension: Some(extension),
            ..SearchQuery::default()
        };
        self.enter_mode(ExploreMode::Search, Some(query));
    }
}

fn scan_again(message: &str) -> String {
    format!("{message} Press S to scan again.")
}

fn list_directory(task: &Task, snapshot: &SnapshotSummary, destination: Destination) -> Result<()> {
    match read_directory(task, snapshot, destination) {
        Err(Error::StaleScanIndex { message, .. }) => {
            task.update(move |controller| {
                show_reason(&mut controller.state, scan_again(&message));
            });
            Ok(())
        }
        other => other,
    }
}

fn read_directory(task: &Task, snapshot: &SnapshotSummary, destination: Destination) -> Result<()> {
    let Destination {
        path,
        selected,
        select,
        sort,
    } = destination;
    let query = |filter, limit| ExploreRequest {
        scan_id: snapshot.scan_id.clone(),
        filter: Some(filter),
        limit: Some(limit),
        ..ExploreRequest::default()
    };
    let unavailable = |reason: String| {
        task.update(move |controller| show_reason(&mut controller.state, reason));
        Ok(())
    };
    let at_path = EntryFilter {
        at_path: Some(path.clone()),
        ..EntryFilter::default()
    };
    let found = match task.services.page(&query(at_path, 1), &task.cancel)? {
        ExploreOutcome::Page(page) => page,
        ExploreOutcome::Unavailable(capability) => return unavailable(capability.explanation),
    };
    let Some(entry) = found.entries.into_iter().find(|entry| entry.path == path) else {
        return unavailable(format!(
            "{} is not in this scan. Press S to scan it.",
            path.display()
        ));
    };
    let directory = OpenDirectory {
        path: path.clone(),
        id: entry.id.clone(),
        entry,
    };
    if directory.entry.kind == EntryKind::Directory && directory.entry.child_entries.is_none() {
        task.update(move |controller| {
            let explore = &mut controller.state.explore;
            let reason = closed_directory(&directory.entry, explore).unwrap_or_default();
            explore.type_totals = None;
            explore.mode = ExploreMode::Browse;
            explore.directory = Some(directory);
            show_reason(&mut controller.state, reason.into());
        });
        return Ok(());
    }
    let children = EntryFilter {
        parent_id: Some(directory.id.clone()),
        ..EntryFilter::default()
    };
    let children = ExploreRequest {
        sort: Some(sort),
        order: Some(order_for(sort)),
        ..query(children, PAGE_ROWS)
    };
    let children = match task.services.page(&children, &task.cancel)? {
        ExploreOutcome::Page(page) => page,
        ExploreOutcome::Unavailable(capability) => return unavailable(capability.explanation),
    };
    task.update(move |controller| {
        clear_rows(&mut controller.state);
        let explore = &mut controller.state.explore;
        if explore
            .directory
            .as_ref()
            .is_none_or(|shown| shown.path != directory.path)
        {
            explore.type_totals = None;
        }
        explore.rows = children
            .entries
            .into_iter()
            .map(ExploreRow::Entry)
            .collect();
        let target = select.map_or(selected, |select| {
            let found = explore
                .rows
                .iter()
                .position(|row| row.path() == Some(&select));
            found.unwrap_or(0)
        });
        explore.selected = target.min(explore.rows.len().saturating_sub(1));
        explore.mode = ExploreMode::Browse;
        explore.directory = Some(directory);
        explore.next_cursor = children.next_cursor;
        explore.sort = sort;
        explore.loading = false;
    });

    let below = EntryFilter {
        under_path: Some(path.clone()),
        ..EntryFilter::default()
    };
    let types = ExploreRequest {
        include_type_totals: true,
        ..query(below, 1)
    };
    if let ExploreOutcome::Page(page) = task.services.page(&types, &task.cancel)? {
        task.update(move |controller| {
            let explore = &mut controller.state.explore;
            if explore
                .directory
                .as_ref()
                .is_some_and(|shown| shown.path == path)
            {
                explore.type_totals = page.type_totals;
            }
        });
    }
    Ok(())
}

fn closed_directory(entry: &IndexedEntry, explore: &ExploreState) -> Option<&'static str> {
    Some(match not_entered(entry, explore)? {
        NotEntered::Permission => {
            let known = explore.snapshot.as_ref();
            if known.is_some_and(|snapshot| snapshot.scope.administrator) {
                "This directory could not be read, even with administrator access, so the scan holds nothing below it."
            } else {
                "Only an administrator can look inside this directory. Press A to include protected directories."
            }
        }
        NotEntered::OtherFilesystem => {
            "Another filesystem is mounted here and the scan stayed on its own. Pick it on the Disks tab to scan it."
        }
        NotEntered::Snapshot => {
            "This is a snapshot. It shares its data with the original, so the scan did not count it twice."
        }
        NotEntered::Depth => "This is deeper than the scan was told to look.",
        NotEntered::Excluded => "Your settings leave this directory out of scans.",
        NotEntered::Changed => {
            "This directory changed while it was being scanned. Press r to scan again."
        }
        NotEntered::Error => {
            "This directory could not be read, so the scan holds nothing below it."
        }
    })
}

fn show_duplicates(state: &mut AppState, groups: Vec<DecidedGroup>, totals: DuplicateTotals) {
    clear_rows(state);
    let rows = &mut state.explore.rows;
    let mut limited = false;
    for (index, mut group) in groups.into_iter().enumerate() {
        if rows.len() >= MAX_ROWS - 1 {
            limited = true;
            break;
        }
        let total = group.group.files.len();
        group.group.files.truncate(MAX_ROWS - rows.len() - 1);
        limited |= group.group.files.len() < total;
        let kept = match &group.decision {
            KeepDecision::Decided { kept, .. } => Some(kept.path.clone()),
            KeepDecision::Undecidable { .. } => None,
        };
        let members: Vec<ExploreRow> = group
            .group
            .files
            .iter()
            .map(|file| ExploreRow::Member {
                file: file.clone(),
                keep: kept.as_ref() == Some(&file.path),
                undecided: kept.is_none(),
                group_index: index,
            })
            .collect();
        rows.push(ExploreRow::Group {
            group,
            index,
            total_files: Some(total),
        });
        rows.extend(members);
    }
    if limited {
        let text = format!(
            "Showing at most {} duplicate rows; open a smaller directory to see the rest.",
            group_digits(MAX_ROWS as u64)
        );
        state.notify(text, Tone::Warn);
    } else if !totals.complete {
        let text = totals.warnings.first().map_or_else(
            || "The duplicate search was incomplete.".to_owned(),
            |warning| warning.message.clone(),
        );
        state.notify(text, Tone::Warn);
    }
    state.explore.duplicates = Some(totals);
}

fn trend(comparable: &[&SnapshotSummary], snapshot: &SnapshotSummary) -> Option<Trend> {
    let first = comparable.first().filter(|_| comparable.len() >= 2)?;
    let total = |summary: &SnapshotSummary| match summary.scope.accounting {
        Accounting::Apparent => summary.totals.apparent_bytes,
        Accounting::Allocated => summary.totals.allocated_bytes,
    };
    let mut since = short_date(&first.scanned_at);
    if !first.completeness.complete || !snapshot.completeness.complete {
        since.push_str(", incomplete scan");
    }
    Some(Trend {
        values: comparable.iter().map(|summary| total(summary)).collect(),
        since,
        delta: i128::from(total(snapshot)) - i128::from(total(first)),
    })
}

fn stopped_early(snapshot: &SnapshotSummary) -> bool {
    let warnings = &snapshot.completeness.warnings;
    warnings.iter().any(|warning| warning.code == "cancelled")
}

fn covers(snapshot: &SnapshotSummary, path: &RawPath) -> bool {
    let scope = &snapshot.scope;
    scan_reaches(
        &scope.roots,
        &scope.excludes,
        &snapshot.completeness.excluded_mounts,
        path,
    )
}

fn clear_rows(state: &mut AppState) {
    let explore = &mut state.explore;
    explore.rows.clear();
    explore.checked.clear();
    explore.selected = 0;
    explore.next_cursor = None;
    explore.duplicates = None;
    explore.empty = None;
}

fn show_reason(state: &mut AppState, reason: String) {
    clear_rows(state);
    state.explore.loading = false;
    state.explore.empty = Some(reason);
}

pub(super) fn failed(controller: &mut Controller, message: &str) {
    show_reason(&mut controller.state, message.into());
}

pub(super) fn stopped(state: &mut AppState) {
    let explore = &mut state.explore;
    explore.loading = false;
    if explore.rows.is_empty() {
        explore.empty = Some("Stopped.".into());
    }
}

fn order_for(sort: EntrySort) -> SortOrder {
    if sort == EntrySort::Name {
        SortOrder::Ascending
    } else {
        SortOrder::Descending
    }
}

fn parent_path(path: &RawPath) -> Option<RawPath> {
    let bytes = path.bytes();
    let end = bytes.iter().rposition(|byte| *byte != b'/')? + 1;
    let slash = bytes[..end].iter().rposition(|byte| *byte == b'/')?;
    Some(RawPath::from_bytes(&bytes[..slash.max(1)]))
}

fn short_date(iso: &str) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let part = |range| {
        iso.get(range)
            .and_then(|text: &str| text.parse::<usize>().ok())
    };
    match (
        part(5..7).and_then(|month| MONTHS.get(month.checked_sub(1)?)),
        part(8..10),
    ) {
        (Some(month), Some(day)) => format!("{month} {day}"),
        _ => iso.into(),
    }
}
