use disktop_app::dashboard::InventoryView;
use disktop_app::footprint::{FootprintSummary, ProviderReport};
use disktop_core::domain::actions::{
    ActionOperation, ActionPermission, ActionPlan, ActionResult, ActionState, EntryFingerprint,
    PlannedEntry, Reversibility,
};
use disktop_core::domain::findings::{
    Finding, FindingCategory, FindingConfidence, FindingSize, SizeBasis,
};
use disktop_core::domain::models::{Capability, CapabilityStatus, EntryKind, Filesystem};
use disktop_core::domain::paths::RawPath;
use disktop_core::domain::sizes::Units;
use disktop_core::domain::time::Timestamp;
use disktop_core::ports::actions::{ItemOutcome, JournalItem, JournalRecord, JournalState};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

use crate::state::{AppState, Dialog, PlanTarget, Review, Tab};
use crate::text::cell_width;
use crate::theme::{ColorDepth, Theme};
use crate::views::{Memory, Screen, ViewContext, draw};

pub const HOME: &str = "/home/example";
pub const SIZES: [(u16, u16); 4] = [(40, 10), (60, 20), (80, 24), (132, 43)];

pub fn now() -> Timestamp {
    Timestamp::parse_iso("2026-10-03T10:00:00.000Z").unwrap()
}

pub fn themes() -> [Theme; 5] {
    [
        Theme::new(ColorDepth::TrueColor, true),
        Theme::new(ColorDepth::Ansi256, true),
        Theme::new(ColorDepth::Ansi16, true),
        Theme::new(ColorDepth::None, true),
        Theme::new(ColorDepth::None, false),
    ]
}

pub fn capability(status: CapabilityStatus, explanation: &str) -> Capability {
    Capability {
        status,
        explanation: explanation.into(),
    }
}

pub fn state(tab: Tab) -> AppState {
    let view = InventoryView {
        capability: capability(CapabilityStatus::Available, "ok"),
        filesystems: vec![Filesystem {
            source: "/dev/sda1".into(),
            mounts: vec![RawPath::from_utf8("/")],
            total_bytes: 1 << 40,
            free_bytes: 412 << 30,
            available_bytes: 412 << 30,
            ..Filesystem::default()
        }],
        alerts: Vec::new(),
        warnings: Vec::new(),
        complete: true,
        devices: Vec::new(),
        volumes: Vec::new(),
        unmounted: Vec::new(),
    };
    let mut state = AppState::new(view, Units::Iec, 183);
    state.tab = tab;
    state
}

pub fn finding(id: &str, category: FindingCategory, title: &str, bytes: Option<u64>) -> Finding {
    Finding {
        id: id.into(),
        provider_id: id.split(':').next().unwrap().into(),
        provider_version: 1,
        category,
        title: title.into(),
        evidence: vec![format!("{title} was found by a fixture.")],
        paths: vec![RawPath::from_utf8(&format!(
            "{HOME}/{}",
            id.replace(':', "/")
        ))],
        part_of: None,
        manager_scope: None,
        manager_action: None,
        size: FindingSize {
            bytes,
            basis: if bytes.is_some() {
                SizeBasis::MeasuredAllocated
            } else {
                SizeBasis::Unknown
            },
            explanation: "Measured from the index.".into(),
        },
        confidence: FindingConfidence::Observed,
        capability: capability(CapabilityStatus::Available, "Readable."),
        available_action_ids: vec![ActionOperation::Trash, ActionOperation::Permanent],
        regeneration_cost: Some("Downloaded again by the next install.".into()),
        active: false,
    }
}

pub fn findings() -> Vec<Finding> {
    vec![
        finding(
            "dev.artifacts:node-modules",
            FindingCategory::ProjectArtifact,
            "node_modules in 14 projects",
            Some(18_400_000_000),
        ),
        finding(
            "caches.language:pip",
            FindingCategory::LanguageCache,
            "pip download cache",
            Some(2_100_000_000),
        ),
        Finding {
            active: true,
            ..finding(
                "caches.browser:firefox",
                FindingCategory::BrowserCache,
                "Firefox cache",
                Some(1_200_000_000),
            )
        },
        Finding {
            paths: Vec::new(),
            manager_scope: Some("apt-get clean".into()),
            size: FindingSize {
                bytes: Some(900_000_000),
                basis: SizeBasis::ManagerReported,
                explanation: "apt says so.".into(),
            },
            available_action_ids: vec![ActionOperation::Manager],
            ..finding(
                "managers:apt",
                FindingCategory::PackageCache,
                "Downloaded apt packages",
                None,
            )
        },
        Finding {
            available_action_ids: Vec::new(),
            ..finding(
                "apps.installed:dpkg",
                FindingCategory::InstalledApp,
                "412 dpkg packages",
                Some(9_800_000_000),
            )
        },
        Finding {
            available_action_ids: Vec::new(),
            capability: capability(CapabilityStatus::MissingTool, "smartctl is not installed."),
            ..finding(
                "diagnostics.smart:nvme0",
                FindingCategory::Diagnostic,
                "SMART health",
                None,
            )
        },
    ]
}

pub fn summary(findings: Vec<Finding>) -> FootprintSummary {
    let provider = |id: &str, status, explanation: &str| ProviderReport {
        provider_id: id.into(),
        version: 1,
        capability: capability(status, explanation),
        findings: usize::from(status == CapabilityStatus::Available),
        complete: true,
        ran: status == CapabilityStatus::Available,
    };
    FootprintSummary {
        category_totals: disktop_core::domain::findings::category_totals(&findings),
        findings,
        providers: vec![
            provider(
                "dev.artifacts",
                CapabilityStatus::Available,
                "Looked in the index.",
            ),
            provider(
                "diagnostics.smart",
                CapabilityStatus::MissingTool,
                "smartctl is not installed.",
            ),
        ],
        warnings: Vec::new(),
        complete: true,
        measured: true,
        capability: capability(CapabilityStatus::Available, "ok"),
    }
}

pub fn with_findings(tab: Tab) -> AppState {
    let mut state = state(tab);
    state.findings.summary = Some(summary(findings()));
    state.findings.loaded_at = Some(Timestamp::from_millis(now().millis() - 120_000));
    state
}

pub fn planned(path: &str, bytes: u64) -> PlannedEntry {
    PlannedEntry {
        path: RawPath::from_utf8(path),
        expected: EntryFingerprint {
            device: 1,
            inode: 1,
            mount_id: "29".into(),
            kind: EntryKind::Directory,
            apparent_bytes: 4096,
            modified_nanoseconds: 1,
        },
        subtree: None,
        reviewed_bytes: bytes,
    }
}

pub fn plan() -> ActionPlan {
    let path = format!("{HOME}/projects/node_modules");
    ActionPlan {
        id: "plan-20261003100000-abcdefgh".into(),
        operation: ActionOperation::Trash,
        created_at: "2026-10-03T10:00:00.000Z".into(),
        expires_at: "2026-10-03T11:00:00.000Z".into(),
        provider_id: "explore".into(),
        finding_id: None,
        scope_summary: "1 directory".into(),
        reversibility: Reversibility::UndoFromTrash,
        permission: ActionPermission::User,
        exact_item_count: Some(1),
        selected_bytes: Some(19_757_268_992),
        entries: Some(vec![planned(&path, 19_757_268_992)]),
        manager_scope: None,
        manager: None,
        regeneration_cost: None,
        destination: None,
        source_disposition: None,
        keep_path: None,
        rule_hash: None,
        warnings: vec![
            "A Trash move on the same filesystem usually frees nothing until Trash is emptied."
                .into(),
        ],
    }
}

pub fn permanent() -> ActionPlan {
    ActionPlan {
        operation: ActionOperation::Permanent,
        reversibility: Reversibility::Irreversible,
        ..plan()
    }
}

pub fn review(plans: Vec<ActionPlan>) -> Review {
    Review {
        plans,
        refused: Vec::new(),
        targets: vec![PlanTarget::Finding { id: "x".into() }],
        alternatives: vec![ActionOperation::Trash, ActionOperation::Permanent],
        asked: None,
        typed: String::new(),
        scroll: 0,
    }
}

pub fn result(state: ActionState) -> ActionResult {
    ActionResult {
        plan_id: "plan".into(),
        completed: 1,
        skipped: 0,
        failed: 0,
        selected_bytes: Some(19_757_268_992),
        bytes_moved_to_trash: 19_757_268_992,
        free_bytes_before: Some(100),
        free_bytes_after: Some(100),
        state,
        journal_id: "journal-20261003-0001".into(),
        undo_available: true,
        verification: Vec::new(),
    }
}

pub fn records() -> Vec<JournalRecord> {
    let trashed = JournalRecord {
        id: "journal-20261003-0001".into(),
        plan_id: "plan".into(),
        operation: "trash".into(),
        started_at: "2026-10-03T09:00:00.000Z".into(),
        finished_at: Some("2026-10-03T09:00:02.000Z".into()),
        state: JournalState::Complete,
        completed: 1,
        skipped: 0,
        failed: 0,
        selected_bytes: Some(19_757_268_992),
        bytes_moved_to_trash: 19_757_268_992,
        free_bytes_before: Some(100),
        free_bytes_after: Some(100),
        items: vec![JournalItem {
            path: RawPath::from_utf8(&format!("{HOME}/projects/node_modules")),
            destination: Some(RawPath::from_utf8(&format!(
                "{HOME}/.local/share/Trash/files/node_modules"
            ))),
            outcome: ItemOutcome::Completed,
            message: None,
            bytes: 19_757_268_992,
        }],
        items_omitted: None,
        manager: None,
    };
    let erased = JournalRecord {
        id: "journal-20261002-0007".into(),
        operation: "erase".into(),
        started_at: "2026-10-02T09:00:00.000Z".into(),
        finished_at: None,
        state: JournalState::Uncertain,
        completed: 3,
        selected_bytes: None,
        bytes_moved_to_trash: 0,
        free_bytes_before: None,
        free_bytes_after: None,
        items: vec![JournalItem {
            path: RawPath::from_utf8(&format!("{HOME}/tmp/a")),
            destination: None,
            outcome: ItemOutcome::Uncertain,
            message: None,
            bytes: 1,
        }],
        ..trashed.clone()
    };
    vec![trashed, erased]
}

pub fn with_history() -> AppState {
    let mut state = state(Tab::History);
    state.history.loaded = true;
    state.history.records = records();
    state
}

pub fn with_dialog(dialog: Dialog) -> AppState {
    let mut state = with_findings(Tab::Clean);
    state.dialog = Some(dialog);
    state
}

pub fn render(state: &AppState, size: (u16, u16), theme: Theme) -> (Buffer, Screen) {
    let area = Rect::new(0, 0, size.0, size.1);
    let mut buf = Buffer::empty(area);
    let context = ViewContext {
        state,
        theme,
        now: now(),
        threshold: 90.0,
        home: HOME,
        offset: 0,
    };
    let screen = draw(&mut buf, area, &context, &mut Memory::default());
    (buf, screen)
}

pub fn rows(buf: &Buffer) -> Vec<String> {
    buf.content()
        .chunks(usize::from(buf.area.width))
        .map(|row| {
            let mut skip = 0;
            let mut text = String::new();
            for cell in row {
                if skip == 0 {
                    text.push_str(cell.symbol());
                    skip = cell_width(cell.symbol()).max(1);
                }
                skip -= 1;
            }
            text.trim_end().to_owned()
        })
        .collect()
}

pub fn shown(state: &AppState, size: (u16, u16)) -> String {
    rows(&render(state, size, themes()[0]).0).join("\n")
}

pub fn check_everywhere(name: &str, state: &AppState) {
    for size in SIZES {
        for theme in themes() {
            let (buf, screen) = render(state, size, theme);
            for cell in buf.content() {
                if theme.color == ColorDepth::None {
                    assert_eq!(
                        (cell.fg, cell.bg),
                        (Color::Reset, Color::Reset),
                        "{name} {size:?}"
                    );
                }
                assert!(
                    theme.unicode || cell.symbol().is_ascii(),
                    "{name} {size:?} {:?}\n{}",
                    cell.symbol(),
                    rows(&buf).join("\n")
                );
                assert!(!cell.symbol().chars().any(char::is_control));
            }
            for (area, _) in &screen.hits {
                assert_eq!(area.intersection(buf.area), *area, "{name} {size:?}");
            }
        }
        if std::env::var_os("DISKTOP_SHOW").is_some() {
            println!(
                "--- {name} {size:?}\n{}",
                rows(&render(state, size, themes()[0]).0).join("\n")
            );
        }
    }
}
