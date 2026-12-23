use std::collections::{BTreeMap, BTreeSet};

use disktop_app::apply_action::ApplyOutcome;
use disktop_app::dashboard::InventoryView;
use disktop_app::duplicates::DecidedGroup;
use disktop_app::footprint::FootprintSummary;
use disktop_app::undo::UndoOutcome;
use disktop_core::domain::actions::{
    ActionOperation, ActionPlan, Reversibility, SourceDisposition,
};
use disktop_core::domain::duplicates::DuplicateFile;
use disktop_core::domain::errors::OperationFailure;
use disktop_core::domain::findings::{CategoryTotal, Finding, FindingCategory};
use disktop_core::domain::models::{
    Bytes, Capability, CapabilityStatus, Filesystem, IndexedEntry, StorageVolume, Warning,
};
use disktop_core::domain::paths::RawPath;
use disktop_core::domain::sizes::{Units, format_bytes};
use disktop_core::domain::staleness::StalenessBasis;
use disktop_core::domain::time::Timestamp;
use disktop_core::ports::actions::JournalRecord;
use disktop_core::ports::scan::{EntrySort, TypeTotal};
use disktop_core::ports::snapshots::SnapshotSummary;

use crate::search::SearchQuery;
use crate::services::everything;
use crate::views::home_relative;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tab {
    Disks,
    Explore,
    Clean,
    Developer,
    Apps,
    History,
}

pub const TABS: [Tab; 6] = [
    Tab::Disks,
    Tab::Explore,
    Tab::Clean,
    Tab::Developer,
    Tab::Apps,
    Tab::History,
];

impl Tab {
    pub fn label(self) -> &'static str {
        match self {
            Self::Disks => "Disks",
            Self::Explore => "Explore",
            Self::Clean => "Clean",
            Self::Developer => "Developer",
            Self::Apps => "Apps",
            Self::History => "History",
        }
    }

    pub fn index(self) -> usize {
        self as usize
    }

    pub fn shows_findings(self) -> bool {
        matches!(self, Self::Clean | Self::Developer | Self::Apps)
    }

    pub fn shows_category(self, category: FindingCategory) -> bool {
        use FindingCategory as Category;
        match self {
            Self::Clean => category != Category::InstalledApp,
            Self::Developer => matches!(
                category,
                Category::DevEnvironment
                    | Category::ProjectArtifact
                    | Category::LanguageCache
                    | Category::AiCache
                    | Category::IdeCache
            ),
            Self::Apps => matches!(
                category,
                Category::InstalledApp
                    | Category::AppCache
                    | Category::BrowserCache
                    | Category::GameData
                    | Category::VmImage
            ),
            Self::Disks | Self::Explore | Self::History => false,
        }
    }
}

pub fn is_actionable(finding: &Finding) -> bool {
    !finding.available_action_ids.is_empty()
        && finding.capability.status == CapabilityStatus::Available
}

#[derive(Clone, Debug, PartialEq)]
pub struct FindingGroup<'a> {
    pub category: FindingCategory,
    pub total: Option<&'a CategoryTotal>,
    pub findings: Vec<&'a Finding>,
}

pub fn finding_groups(tab: Tab, summary: &FootprintSummary) -> Vec<FindingGroup<'_>> {
    let mut groups: Vec<FindingGroup<'_>> = Vec::new();
    for finding in &summary.findings {
        let nothing = finding.size.bytes == Some(0) && !is_actionable(finding);
        if nothing || !tab.shows_category(finding.category) {
            continue;
        }
        match groups
            .iter_mut()
            .find(|group| group.category == finding.category)
        {
            Some(group) => group.findings.push(finding),
            None => groups.push(FindingGroup {
                category: finding.category,
                total: summary
                    .category_totals
                    .iter()
                    .find(|total| total.category == finding.category),
                findings: vec![finding],
            }),
        }
    }
    for group in &mut groups {
        group
            .findings
            .sort_by_key(|finding| !is_actionable(finding));
    }
    groups.sort_by_key(|group| {
        (
            !group.findings.iter().any(|finding| is_actionable(finding)),
            std::cmp::Reverse(group.total.map_or(0, |total| total.bytes)),
        )
    });
    groups
}

pub fn findings_for(tab: Tab, summary: &FootprintSummary) -> Vec<&Finding> {
    finding_groups(tab, summary)
        .into_iter()
        .flat_map(|group| group.findings)
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub struct Busy {
    pub label: String,
    pub started_at: Timestamp,
    pub detail: Option<String>,
    pub cancellable: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DisksState {
    pub view: InventoryView,
    pub selected: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DiskRow<'a> {
    Filesystem(&'a Filesystem),
    Volume(&'a StorageVolume),
}

impl<'a> DiskRow<'a> {
    pub fn mount(self) -> Option<&'a RawPath> {
        match self {
            Self::Filesystem(filesystem) => filesystem.mounts.first(),
            Self::Volume(volume) => volume.mounts.first(),
        }
    }
}

pub fn disk_rows(view: &InventoryView) -> Vec<DiskRow<'_>> {
    let sources: BTreeSet<&str> = view
        .filesystems
        .iter()
        .map(|filesystem| filesystem.source.as_str())
        .collect();
    let mounts: BTreeSet<&RawPath> = view
        .filesystems
        .iter()
        .flat_map(|filesystem| &filesystem.mounts)
        .collect();
    let in_memory = |filesystem: &&Filesystem| {
        filesystem.r#type == "tmpfs" && !filesystem.mounts.iter().any(|mount| mount.bytes() == b"/")
    };
    view.filesystems
        .iter()
        .filter(|filesystem| !in_memory(filesystem))
        .map(DiskRow::Filesystem)
        .chain(
            view.volumes
                .iter()
                .filter(|volume| {
                    !sources.contains(volume.device_path.as_str())
                        && !volume.mounts.iter().any(|mount| mounts.contains(mount))
                })
                .map(DiskRow::Volume),
        )
        .collect()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ExploreMode {
    #[default]
    Browse,
    Largest,
    Duplicates,
    Stale,
    Empty,
    Broken,
    Search,
}

pub const EXPLORE_MODES: [ExploreMode; 6] = [
    ExploreMode::Browse,
    ExploreMode::Largest,
    ExploreMode::Duplicates,
    ExploreMode::Stale,
    ExploreMode::Empty,
    ExploreMode::Broken,
];

#[derive(Clone, Debug, PartialEq)]
pub enum ExploreRow {
    Entry(IndexedEntry),
    Group {
        group: DecidedGroup,
        index: usize,
        total_files: Option<usize>,
    },
    Member {
        file: DuplicateFile,
        keep: bool,
        undecided: bool,
        group_index: usize,
    },
}

impl ExploreRow {
    pub fn path(&self) -> Option<&RawPath> {
        match self {
            Self::Entry(entry) => Some(&entry.path),
            Self::Member { file, .. } => Some(&file.path),
            Self::Group { .. } => None,
        }
    }

    pub fn checkable(&self) -> bool {
        matches!(self, Self::Entry(_) | Self::Member { keep: false, .. })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TrailStep {
    pub path: RawPath,
    pub selected: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScanScope {
    Everything,
    Home,
    Directory(RawPath),
    Again(Vec<RawPath>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScanRun {
    pub roots: Vec<RawPath>,
    pub administrator: bool,
    pub entries: u64,
    pub bytes: Bytes,
    pub inaccessible: u64,
    pub current: Option<String>,
    pub started_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OpenDirectory {
    pub path: RawPath,
    pub id: String,
    pub entry: IndexedEntry,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Trend {
    pub values: Vec<Bytes>,
    pub since: String,
    pub delta: i128,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DuplicateTotals {
    pub reclaimable: Bytes,
    pub complete: bool,
    pub warnings: Vec<Warning>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExploreState {
    pub root: Option<RawPath>,
    pub snapshot: Option<SnapshotSummary>,
    pub mode: ExploreMode,
    pub directory: Option<OpenDirectory>,
    pub trail: Vec<TrailStep>,
    pub sort: EntrySort,
    pub search: Option<SearchQuery>,
    pub rows: Vec<ExploreRow>,
    pub next_cursor: Option<String>,
    pub type_totals: Option<Vec<TypeTotal>>,
    pub selected: usize,
    pub checked: BTreeSet<RawPath>,
    pub stale_basis: Option<StalenessBasis>,
    pub stale_days: u32,
    pub trend: Option<Trend>,
    pub growth: BTreeMap<RawPath, i128>,
    pub duplicates: Option<DuplicateTotals>,
    pub scan: Option<ScanRun>,
    pub empty: Option<String>,
    pub loading: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FindingsState {
    pub summary: Option<FootprintSummary>,
    pub loaded_at: Option<Timestamp>,
    pub selected: [usize; TABS.len()],
    pub checked: BTreeSet<String>,
    pub show_providers: bool,
    pub selected_provider: usize,
    pub failure: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HistoryState {
    pub records: Vec<JournalRecord>,
    pub next_cursor: Option<String>,
    pub reconciled: u64,
    pub selected: usize,
    pub loaded: bool,
    pub failure: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanTarget {
    Finding { id: String },
    Path(RawPath),
    Copy { keep: RawPath, copy: RawPath },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DestinationAnswer {
    pub text: String,
    pub disposition: SourceDisposition,
}

impl Default for DestinationAnswer {
    fn default() -> Self {
        Self {
            text: String::new(),
            disposition: SourceDisposition::Trash,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Review {
    pub plans: Vec<ActionPlan>,
    pub refused: Vec<OperationFailure>,
    pub targets: Vec<PlanTarget>,
    pub alternatives: Vec<ActionOperation>,
    pub asked: Option<DestinationAnswer>,
    pub typed: String,
    pub scroll: usize,
}

impl Review {
    pub fn irreversible(&self) -> bool {
        self.plans
            .iter()
            .any(|plan| plan.reversibility == Reversibility::Irreversible)
    }

    pub fn operation(&self) -> Option<ActionOperation> {
        self.plans.first().map(|plan| plan.operation)
    }

    pub fn selected_bytes(&self) -> Option<Bytes> {
        self.plans.iter().try_fold(0, |total: Bytes, plan| {
            plan.selected_bytes.map(|bytes| total.saturating_add(bytes))
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DestinationDialog {
    pub operation: ActionOperation,
    pub answer: DestinationAnswer,
    pub targets: Vec<PlanTarget>,
    pub alternatives: Vec<ActionOperation>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PasswordPurpose {
    Scan,
    Change { summary: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasswordPopup {
    pub purpose: PasswordPurpose,
    pub characters: usize,
    pub message: Option<String>,
    pub checking: bool,
}

impl PasswordPopup {
    pub fn new(purpose: PasswordPurpose) -> Self {
        Self {
            purpose,
            characters: 0,
            message: None,
            checking: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeYes {
    pub summary: String,
    pub reason: String,
    pub typed: String,
    pub error: Option<String>,
}

pub fn said_yes(typed: &str) -> bool {
    typed.trim().eq_ignore_ascii_case("yes")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PickerKind {
    Sort,
    FileTypes,
    Find,
    Scan,
    Operation,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Choice {
    Sort(EntrySort),
    FileType(Option<String>),
    Find(ExploreMode),
    Scan(ScanScope),
    Operation(ActionOperation),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickerItem {
    pub choice: Choice,
    pub label: String,
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Picker {
    pub kind: PickerKind,
    pub message: Option<String>,
    pub items: Vec<PickerItem>,
    pub selected: usize,
    pub review: Option<Box<Review>>,
}

impl Picker {
    fn new(kind: PickerKind, items: Vec<PickerItem>, current: &Choice) -> Self {
        let selected = items
            .iter()
            .position(|item| item.choice == *current)
            .unwrap_or(0);
        Self {
            kind,
            message: None,
            items,
            selected,
            review: None,
        }
    }

    pub fn sort(current: EntrySort) -> Self {
        let items = [
            EntrySort::Allocated,
            EntrySort::Apparent,
            EntrySort::Modified,
            EntrySort::Name,
        ]
        .map(|sort| item(Choice::Sort(sort), sort_label(sort), None));
        Self::new(PickerKind::Sort, items.into(), &Choice::Sort(current))
    }

    pub fn find(current: ExploreMode, stale_days: u32) -> Self {
        let items = EXPLORE_MODES
            .map(|mode| item(Choice::Find(mode), &mode_label(mode, stale_days), None))
            .into();
        Self::new(PickerKind::Find, items, &Choice::Find(current))
    }

    pub fn file_types(totals: &[TypeTotal], current: Option<&str>, units: Units) -> Self {
        let items = std::iter::once(item(Choice::FileType(None), "All files", None))
            .chain(
                totals
                    .iter()
                    .filter(|total| !total.extension.is_empty())
                    .map(|total| {
                        item(
                            Choice::FileType(Some(total.extension.clone())),
                            &format!(".{}", total.extension),
                            Some(format_bytes(total.allocated_bytes, units)),
                        )
                    }),
            )
            .collect();
        Self::new(
            PickerKind::FileTypes,
            items,
            &Choice::FileType(current.map(Into::into)),
        )
    }

    pub fn scan(
        filesystems: &[Filesystem],
        home: &RawPath,
        directory: Option<&RawPath>,
        current: &ScanScope,
    ) -> Self {
        let found = everything(filesystems);
        let left_out = match (
            found.network_left_out.is_empty(),
            found.removable_left_out.is_empty(),
        ) {
            (true, true) => None,
            (false, true) => Some("Network drives are left out."),
            (true, false) => Some("Removable drives are left out."),
            (false, false) => Some("Network and removable drives are left out."),
        };
        let directory = directory.filter(|path| *path != home);
        let current = match current {
            ScanScope::Directory(path) if path == home => &ScanScope::Home,
            current => current,
        };
        let shown = |path: &RawPath| Some(home_relative(&path.display(), &home.display()));
        let mut items = vec![
            item(
                Choice::Scan(ScanScope::Everything),
                "Everything on this computer",
                left_out.map(Into::into),
            ),
            item(Choice::Scan(ScanScope::Home), "Home directory", shown(home)),
        ];
        items.extend(directory.map(|path| {
            item(
                Choice::Scan(ScanScope::Directory(path.clone())),
                "This directory",
                shown(path),
            )
        }));
        Self::new(PickerKind::Scan, items, &Choice::Scan(current.clone()))
    }

    pub fn operation(review: Review) -> Self {
        let items = review
            .alternatives
            .iter()
            .map(|operation| {
                item(
                    Choice::Operation(*operation),
                    operation_label(*operation),
                    None,
                )
            })
            .collect();
        let current = review.operation().map(Choice::Operation);
        let mut picker = Self::new(
            PickerKind::Operation,
            items,
            &current.unwrap_or(Choice::Operation(ActionOperation::Trash)),
        );
        picker.review = Some(Box::new(review));
        picker
    }

    pub fn chosen(&self) -> Option<&Choice> {
        self.items.get(self.selected).map(|item| &item.choice)
    }

    pub fn select(&mut self, index: usize) {
        self.selected = clamp_index(index, self.items.len());
    }

    pub fn select_next(&mut self) {
        self.selected = (self.selected + 1) % self.items.len().max(1);
    }
}

fn item(choice: Choice, label: &str, note: Option<String>) -> PickerItem {
    PickerItem {
        choice,
        label: label.into(),
        note,
    }
}

pub fn sort_label(sort: EntrySort) -> &'static str {
    match sort {
        EntrySort::Allocated => "Size on disk",
        EntrySort::Apparent => "Apparent size",
        EntrySort::Modified => "Last modified",
        EntrySort::Name => "Name",
    }
}

pub fn mode_label(mode: ExploreMode, stale_days: u32) -> String {
    match mode {
        ExploreMode::Browse => "Browse directories".into(),
        ExploreMode::Largest => "Largest files".into(),
        ExploreMode::Duplicates => "Duplicate files".into(),
        ExploreMode::Stale => format!("Not changed for {stale_days} days"),
        ExploreMode::Empty => "Empty directories".into(),
        ExploreMode::Broken => "Broken links".into(),
        ExploreMode::Search => "Filter results".into(),
    }
}

pub fn operation_label(operation: ActionOperation) -> &'static str {
    match operation {
        ActionOperation::Trash => "Move to Trash",
        ActionOperation::Permanent => "Remove permanently",
        ActionOperation::EmptyTrash => "Empty Trash permanently",
        ActionOperation::Move => "Move to another disk",
        ActionOperation::Compress => "Compress",
        ActionOperation::DedupHardlink => "Replace with a hardlink",
        ActionOperation::Manager => "Ask the package or container manager",
    }
}

pub fn needs_destination(operation: ActionOperation) -> bool {
    matches!(operation, ActionOperation::Move | ActionOperation::Compress)
}

#[derive(Clone, Debug, PartialEq)]
pub enum Dialog {
    Picker(Picker),
    Review(Review),
    Destination(DestinationDialog),
    Password(PasswordPopup),
    TypeYes(TypeYes),
    Applied {
        outcomes: Vec<ApplyOutcome>,
        scroll: usize,
    },
    UndoConfirm {
        record: JournalRecord,
    },
    Undone {
        outcome: UndoOutcome,
    },
    Refused {
        title: String,
        failure: OperationFailure,
    },
    Unavailable {
        title: String,
        capability: Capability,
    },
    Finding {
        finding: Finding,
        scroll: usize,
    },
}

impl Dialog {
    pub fn identity(&self) -> String {
        match self {
            Self::Picker(picker) => format!("picker:{:?}", picker.kind),
            Self::Review(review) => {
                let ids: Vec<&str> = review.plans.iter().map(|plan| plan.id.as_str()).collect();
                format!("review:{}", ids.join(","))
            }
            Self::Destination(_) => "destination".into(),
            Self::Password(popup) => format!("password:{:?}", popup.purpose),
            Self::TypeYes(confirm) => format!("type-yes:{}", confirm.summary),
            Self::Applied { .. } => "applied".into(),
            Self::UndoConfirm { record } => format!("undo:{}", record.id),
            Self::Undone { .. } => "undone".into(),
            Self::Refused { .. } => "refused".into(),
            Self::Unavailable { .. } => "unavailable".into(),
            Self::Finding { finding, .. } => format!("finding:{}", finding.id),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Prompt {
    pub text: String,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Info,
    Ok,
    Warn,
    Danger,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub text: String,
    pub tone: Tone,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AppState {
    pub tab: Tab,
    pub units: Units,
    pub disks: DisksState,
    pub explore: ExploreState,
    pub findings: FindingsState,
    pub history: HistoryState,
    pub dialog: Option<Dialog>,
    pub prompt: Option<Prompt>,
    pub show_help: bool,
    pub busy: Option<Busy>,
    pub notice: Option<Notice>,
}

impl AppState {
    pub fn new(view: InventoryView, units: Units, stale_days: u32) -> Self {
        Self {
            tab: Tab::Disks,
            units,
            disks: DisksState { view, selected: 0 },
            explore: ExploreState {
                root: None,
                snapshot: None,
                mode: ExploreMode::Browse,
                directory: None,
                trail: Vec::new(),
                sort: EntrySort::Allocated,
                search: None,
                rows: Vec::new(),
                next_cursor: None,
                type_totals: None,
                selected: 0,
                checked: BTreeSet::new(),
                stale_basis: None,
                stale_days,
                trend: None,
                growth: BTreeMap::new(),
                duplicates: None,
                scan: None,
                empty: None,
                loading: false,
            },
            findings: FindingsState::default(),
            history: HistoryState::default(),
            dialog: None,
            prompt: None,
            show_help: false,
            busy: None,
            notice: None,
        }
    }

    pub fn list_length(&self) -> usize {
        match self.tab {
            Tab::Disks => disk_rows(&self.disks.view).len(),
            Tab::Explore => self.explore.rows.len(),
            Tab::Clean | Tab::Developer | Tab::Apps => {
                self.findings.summary.as_ref().map_or(0, |summary| {
                    if self.findings.show_providers {
                        summary.providers.len()
                    } else {
                        findings_for(self.tab, summary).len()
                    }
                })
            }
            Tab::History => self.history.records.len(),
        }
    }

    pub fn selected_index(&self) -> usize {
        match self.tab {
            Tab::Disks => self.disks.selected,
            Tab::Explore => self.explore.selected,
            Tab::Clean | Tab::Developer | Tab::Apps if self.findings.show_providers => {
                self.findings.selected_provider
            }
            Tab::Clean | Tab::Developer | Tab::Apps => self.findings.selected[self.tab.index()],
            Tab::History => self.history.selected,
        }
    }

    pub fn select_row(&mut self, index: usize) {
        let target = clamp_index(index, self.list_length());
        match self.tab {
            Tab::Disks => self.disks.selected = target,
            Tab::Explore => self.explore.selected = target,
            Tab::Clean | Tab::Developer | Tab::Apps if self.findings.show_providers => {
                self.findings.selected_provider = target;
            }
            Tab::Clean | Tab::Developer | Tab::Apps => {
                self.findings.selected[self.tab.index()] = target;
            }
            Tab::History => self.history.selected = target,
        }
    }

    pub fn move_selection(&mut self, delta: isize) {
        self.select_row(self.selected_index().saturating_add_signed(delta));
    }

    pub fn switch_tab(&mut self, tab: Tab) {
        if tab != self.tab {
            self.tab = tab;
            self.notice = None;
            self.show_help = false;
        }
    }

    pub fn neighbour_tab(&self, delta: isize) -> Tab {
        let count = TABS.len() as isize;
        TABS[(self.tab.index() as isize + delta).rem_euclid(count) as usize]
    }

    pub fn selected_disk(&self) -> Option<DiskRow<'_>> {
        disk_rows(&self.disks.view)
            .get(self.disks.selected)
            .copied()
    }

    pub fn selected_finding(&self) -> Option<&Finding> {
        if self.findings.show_providers || !self.tab.shows_findings() {
            return None;
        }
        findings_for(self.tab, self.findings.summary.as_ref()?)
            .get(self.selected_index())
            .copied()
    }

    pub fn selected_explore_row(&self) -> Option<&ExploreRow> {
        self.explore.rows.get(self.explore.selected)
    }

    pub fn selected_record(&self) -> Option<&JournalRecord> {
        self.history.records.get(self.history.selected)
    }

    pub fn toggle_checked(&mut self) -> bool {
        if self.tab == Tab::Explore {
            let Some(row) = self.selected_explore_row().filter(|row| row.checkable()) else {
                return false;
            };
            let Some(path) = row.path().cloned() else {
                return false;
            };
            if !self.explore.checked.remove(&path) {
                self.explore.checked.insert(path);
            }
            return true;
        }
        let Some(id) = self
            .selected_finding()
            .filter(|finding| is_actionable(finding))
            .map(|finding| finding.id.clone())
        else {
            return false;
        };
        if !self.findings.checked.remove(&id) {
            self.findings.checked.insert(id);
        }
        true
    }

    pub fn never_scanned(&self) -> bool {
        self.tab == Tab::Explore
            && self.explore.snapshot.is_none()
            && self.explore.scan.is_none()
            && !self.explore.loading
    }

    pub fn notify(&mut self, text: impl Into<String>, tone: Tone) {
        self.notice = Some(Notice {
            text: text.into(),
            tone,
        });
    }
}

pub fn clamp_index(index: usize, count: usize) -> usize {
    index.min(count.saturating_sub(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use disktop_core::domain::findings::{FindingConfidence, FindingSize, SizeBasis};
    use disktop_core::domain::models::{EntryKind, VolumeState};

    fn available() -> Capability {
        Capability {
            status: CapabilityStatus::Available,
            explanation: "yes".into(),
        }
    }

    fn finding(id: &str, category: FindingCategory, bytes: u64, actionable: bool) -> Finding {
        Finding {
            id: id.into(),
            provider_id: "test".into(),
            provider_version: 1,
            category,
            title: id.into(),
            evidence: Vec::new(),
            paths: Vec::new(),
            part_of: None,
            manager_scope: None,
            manager_action: None,
            size: FindingSize {
                bytes: Some(bytes),
                basis: SizeBasis::MeasuredAllocated,
                explanation: "measured".into(),
            },
            confidence: FindingConfidence::Observed,
            capability: available(),
            available_action_ids: if actionable {
                vec![ActionOperation::Trash]
            } else {
                Vec::new()
            },
            regeneration_cost: None,
            active: false,
        }
    }

    fn summary(findings: Vec<Finding>) -> FootprintSummary {
        FootprintSummary {
            category_totals: disktop_core::domain::findings::category_totals(&findings),
            findings,
            providers: Vec::new(),
            warnings: Vec::new(),
            complete: true,
            measured: true,
            capability: available(),
        }
    }

    fn volume(device: &str, mounts: &[&str]) -> StorageVolume {
        StorageVolume {
            id: device.into(),
            device_path: device.into(),
            device_id: "sda".into(),
            device_ids: vec!["sda".into()],
            r#type: "part".into(),
            size_bytes: 1,
            filesystem_type: None,
            label: None,
            mounts: mounts.iter().map(|path| RawPath::from_utf8(path)).collect(),
            state: VolumeState::Unmounted,
        }
    }

    fn state() -> AppState {
        let view = InventoryView {
            capability: available(),
            filesystems: vec![Filesystem {
                source: "/dev/sda1".into(),
                mounts: vec![RawPath::from_utf8("/"), RawPath::from_utf8("/home")],
                ..Filesystem::default()
            }],
            alerts: Vec::new(),
            warnings: Vec::new(),
            complete: true,
            devices: Vec::new(),
            volumes: vec![
                volume("/dev/sda1", &[]),
                volume("/dev/mapper/root", &["/home"]),
                volume("/dev/sda2", &[]),
            ],
            unmounted: Vec::new(),
        };
        AppState::new(view, Units::Iec, 183)
    }

    fn entry(path: &str) -> ExploreRow {
        ExploreRow::Entry(IndexedEntry {
            id: path.into(),
            parent_id: None,
            path: RawPath::from_utf8(path),
            kind: EntryKind::File,
            device: 1,
            inode: 1,
            mount_id: "1".into(),
            link_count: 1,
            apparent_bytes: 1,
            allocated_bytes: 1,
            owner_id: 0,
            modified_nanoseconds: 0,
            shared: false,
            child_entries: None,
            not_entered: None,
            broken: None,
        })
    }

    #[test]
    fn a_volume_already_shown_as_a_filesystem_is_not_listed_again() {
        let state = state();
        let rows = disk_rows(&state.disks.view);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].mount(), Some(&RawPath::from_utf8("/")));
        assert!(matches!(rows[1], DiskRow::Volume(volume) if volume.device_path == "/dev/sda2"));
        assert_eq!(rows[1].mount(), None);
    }

    #[test]
    fn a_memory_filesystem_is_a_row_only_when_it_holds_the_root_directory() {
        for (mount, shown) in [("/", true), ("/dev/shm", false), ("/proc/acpi", false)] {
            let mut view = state().disks.view;
            view.volumes.clear();
            view.filesystems = vec![Filesystem {
                r#type: "tmpfs".into(),
                mounts: vec![RawPath::from_utf8(mount)],
                ..Filesystem::default()
            }];
            assert_eq!(!disk_rows(&view).is_empty(), shown, "{mount}");
        }
    }

    #[test]
    fn the_selection_never_passes_either_end() {
        let mut state = state();
        state.move_selection(5);
        assert_eq!(state.disks.selected, 1);
        state.move_selection(-9);
        assert_eq!(state.disks.selected, 0);
        state.select_row(usize::MAX);
        assert_eq!(state.disks.selected, 1);
        state.switch_tab(Tab::History);
        state.select_row(3);
        assert_eq!(state.history.selected, 0);
    }

    #[test]
    fn tabs_wrap_and_switching_clears_the_notice_and_help() {
        let mut state = state();
        assert_eq!(state.neighbour_tab(-1), Tab::History);
        state.notify("hello", Tone::Info);
        state.show_help = true;
        state.switch_tab(Tab::Disks);
        assert!(state.notice.is_some());
        state.switch_tab(Tab::History);
        assert_eq!(state.neighbour_tab(1), Tab::Disks);
        assert!(state.notice.is_none() && !state.show_help);
        for (index, tab) in TABS.into_iter().enumerate() {
            assert_eq!(tab.index(), index);
        }
    }

    #[test]
    fn findings_are_grouped_with_what_can_be_acted_on_first() {
        use FindingCategory::{AppCache, InstalledApp, LanguageCache, Log};
        let summary = summary(vec![
            finding("journal", Log, 900, false),
            finding("app", InstalledApp, 800, false),
            finding("npm-info", LanguageCache, 50, false),
            finding("npm", LanguageCache, 40, true),
            finding("slack", AppCache, 300, true),
            finding("crashes", FindingCategory::CrashDump, 0, false),
        ]);
        let ids = |tab| -> Vec<&str> {
            findings_for(tab, &summary)
                .iter()
                .map(|finding| finding.id.as_str())
                .collect()
        };
        assert_eq!(ids(Tab::Clean), ["slack", "npm", "npm-info", "journal"]);
        assert_eq!(ids(Tab::Developer), ["npm", "npm-info"]);
        assert_eq!(ids(Tab::Apps), ["slack", "app"]);
        assert!(ids(Tab::Disks).is_empty());
        let groups = finding_groups(Tab::Clean, &summary);
        assert_eq!(groups[1].total.map(|total| total.bytes), Some(90));

        let mut state = state();
        state.findings.summary = Some(summary.clone());
        state.switch_tab(Tab::Clean);
        assert_eq!(state.list_length(), 4);
        assert_eq!(state.selected_finding().unwrap().id, "slack");
        assert!(state.toggle_checked());
        assert!(state.findings.checked.contains("slack"));
        assert!(state.toggle_checked());
        assert!(state.findings.checked.is_empty());
        state.select_row(3);
        assert!(!state.toggle_checked());
        state.findings.show_providers = true;
        assert_eq!(state.selected_finding(), None);
        assert_eq!(state.list_length(), 0);
    }

    #[test]
    fn the_kept_copy_cannot_be_checked() {
        let mut state = state();
        state.switch_tab(Tab::Explore);
        assert!(state.never_scanned());
        assert!(!state.toggle_checked());
        let copy = |keep| ExploreRow::Member {
            file: DuplicateFile {
                path: RawPath::from_utf8("/copy"),
                device: 1,
                inode: 1,
                apparent_bytes: 1,
                modified_nanoseconds: 0,
                owner_id: 0,
                group_id: 0,
                permissions: 0o644,
            },
            keep,
            undecided: false,
            group_index: 0,
        };
        state.explore.rows = vec![copy(true)];
        assert!(!state.toggle_checked());
        assert!(copy(false).checkable());
        state.explore.rows = vec![entry("/a")];
        assert!(state.toggle_checked());
        assert!(state.explore.checked.contains(&RawPath::from_utf8("/a")));
        assert!(state.toggle_checked());
        assert!(state.explore.checked.is_empty());
    }

    #[test]
    fn pickers_open_on_the_current_choice_and_the_same_letter_moves_on() {
        let mut picker = Picker::sort(EntrySort::Name);
        assert_eq!(picker.chosen(), Some(&Choice::Sort(EntrySort::Name)));
        picker.select_next();
        assert_eq!(picker.chosen(), Some(&Choice::Sort(EntrySort::Allocated)));
        picker.select(99);
        assert_eq!(picker.selected, 3);

        let picker = Picker::find(ExploreMode::Stale, 90);
        assert_eq!(
            picker.items[picker.selected].label,
            "Not changed for 90 days"
        );
        assert_eq!(Picker::find(ExploreMode::Search, 90).selected, 0);

        let totals = [("log", 2048), ("", 10)].map(|(extension, bytes)| TypeTotal {
            extension: extension.into(),
            entries: 1,
            allocated_bytes: bytes,
            apparent_bytes: bytes,
        });
        let picker = Picker::file_types(&totals, Some("log"), Units::Iec);
        assert_eq!(picker.items.len(), 2);
        assert_eq!(picker.items[1].note.as_deref(), Some("2.0 KiB"));
        assert_eq!(picker.chosen(), Some(&Choice::FileType(Some("log".into()))));
    }

    #[test]
    fn the_scan_picker_defaults_to_everything_and_says_what_is_left_out() {
        let mut filesystems = state().disks.view.filesystems;
        filesystems.push(Filesystem {
            network: true,
            mounts: vec![RawPath::from_utf8("/mnt/nas")],
            ..Filesystem::default()
        });
        let home = RawPath::from_utf8("/home/me");
        let here = RawPath::from_utf8("/srv");
        let picker = Picker::scan(&filesystems, &home, Some(&here), &ScanScope::Everything);
        assert_eq!(picker.chosen(), Some(&Choice::Scan(ScanScope::Everything)));
        assert_eq!(
            picker.items[0].note.as_deref(),
            Some("Network drives are left out.")
        );
        assert_eq!(picker.items.len(), 3);
        let scope = ScanScope::Directory(here.clone());
        assert_eq!(
            Picker::scan(&filesystems, &home, Some(&here), &scope).selected,
            2
        );
        let inside = RawPath::from_utf8("/home/me/projects");
        let picker = Picker::scan(&filesystems, &home, Some(&inside), &ScanScope::Everything);
        let notes: Vec<_> = picker.items[1..]
            .iter()
            .map(|item| item.note.as_deref())
            .collect();
        assert_eq!(notes, [Some("~"), Some("~/projects")]);
        let scope = ScanScope::Directory(home.clone());
        let picker = Picker::scan(&filesystems, &home, Some(&home), &scope);
        assert_eq!((picker.items.len(), picker.selected), (2, 1));
    }

    #[test]
    fn a_password_popup_keeps_its_identity_while_typing() {
        let mut popup = PasswordPopup::new(PasswordPurpose::Change {
            summary: "Move 14 items to Trash.".into(),
        });
        let before = Dialog::Password(popup.clone()).identity();
        popup.characters = 9;
        popup.message = Some("Wrong password. Try again.".into());
        popup.checking = true;
        assert_eq!(Dialog::Password(popup).identity(), before);
        assert_ne!(
            Dialog::Password(PasswordPopup::new(PasswordPurpose::Scan)).identity(),
            before
        );
    }

    #[test]
    fn only_yes_is_yes() {
        for (typed, expected) in [
            ("yes", true),
            (" YES ", true),
            ("y", false),
            ("yes!", false),
            ("", false),
        ] {
            assert_eq!(said_yes(typed), expected, "{typed}");
        }
    }
}
