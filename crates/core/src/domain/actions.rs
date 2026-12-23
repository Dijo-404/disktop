use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};

use super::errors::{Error, Result};
use super::managers::{ManagerCount, ManagerPrivilege, ManagerScope};
use super::models::{Bytes, EntryKind, RawPath};
use super::time::Timestamp;

crate::string_enum!(ActionOperation {
    Trash => "trash",
    Permanent => "permanent",
    EmptyTrash => "empty-trash",
    Move => "move",
    Compress => "compress",
    DedupHardlink => "dedup-hardlink",
    Manager => "manager",
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryFingerprint {
    pub device: u64,
    pub inode: u64,
    pub mount_id: String,
    pub kind: EntryKind,
    pub apparent_bytes: Bytes,
    pub modified_nanoseconds: i128,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubtreeManifest {
    pub entries: u64,
    pub digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedEntry {
    pub path: RawPath,
    pub expected: EntryFingerprint,
    pub subtree: Option<SubtreeManifest>,
    pub reviewed_bytes: Bytes,
}

crate::string_enum!(Reversibility {
    UndoFromTrash => "undo-from-trash",
    Irreversible => "irreversible",
});

crate::string_enum!(SourceDisposition {
    Trash => "trash",
    Permanent => "permanent",
});

crate::string_enum!(ActionPermission {
    User => "user",
    ManagerPrivilege => "manager-privilege",
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionPlan {
    pub id: String,
    pub operation: ActionOperation,
    pub created_at: String,
    pub expires_at: String,
    pub provider_id: String,
    pub finding_id: Option<String>,
    pub scope_summary: String,
    pub reversibility: Reversibility,
    pub permission: ActionPermission,
    pub exact_item_count: Option<u64>,
    pub selected_bytes: Option<Bytes>,
    pub entries: Option<Vec<PlannedEntry>>,
    pub manager_scope: Option<String>,
    pub manager: Option<ManagerScope>,
    pub regeneration_cost: Option<String>,
    pub destination: Option<RawPath>,
    pub source_disposition: Option<SourceDisposition>,
    pub keep_path: Option<RawPath>,
    pub rule_hash: Option<String>,
    pub warnings: Vec<String>,
}

crate::string_enum!(VerificationKind {
    DestinationPresent => "destination-present",
    SourceDisposed => "source-disposed",
    FreeSpaceRead => "free-space-read",
    DigestMatched => "digest-matched",
    ManagerCommand => "manager-command",
    ManagerVerified => "manager-verified",
});

crate::string_enum!(VerificationOutcome {
    Passed => "passed",
    Failed => "failed",
    Unavailable => "unavailable",
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerificationCheck {
    pub check: VerificationKind,
    pub outcome: VerificationOutcome,
    pub detail: String,
}

crate::string_enum!(ActionState {
    Complete => "complete",
    Partial => "partial",
    Uncertain => "uncertain",
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionResult {
    pub plan_id: String,
    pub completed: u64,
    pub skipped: u64,
    pub failed: u64,
    pub selected_bytes: Option<Bytes>,
    pub bytes_moved_to_trash: Bytes,
    pub free_bytes_before: Option<Bytes>,
    pub free_bytes_after: Option<Bytes>,
    pub state: ActionState,
    pub journal_id: String,
    pub undo_available: bool,
    pub verification: Vec<VerificationCheck>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanInput {
    pub operation: ActionOperation,
    pub provider_id: String,
    pub finding_id: Option<String>,
    pub scope_summary: String,
    pub created_at: Timestamp,
    pub expiry_minutes: u32,
    pub entries: Vec<PlannedEntry>,
    pub manager: Option<ManagerScope>,
    pub regeneration_cost: Option<String>,
    pub destination: Option<RawPath>,
    pub source_disposition: Option<SourceDisposition>,
    pub keep_path: Option<RawPath>,
    pub rule_hash: Option<String>,
    pub warnings: Vec<String>,
    pub id: Option<String>,
}

const IRREVERSIBLE_WARNING: &str = "This cannot be undone. The bytes are released rather than moved, and no journal entry can bring them back.";

pub fn publishes_output(operation: ActionOperation) -> bool {
    matches!(operation, ActionOperation::Move | ActionOperation::Compress)
}

pub fn reversibility_of(
    operation: ActionOperation,
    disposition: Option<SourceDisposition>,
) -> Reversibility {
    match operation {
        ActionOperation::Trash => Reversibility::UndoFromTrash,
        ActionOperation::Move | ActionOperation::Compress
            if disposition != Some(SourceDisposition::Permanent) =>
        {
            Reversibility::UndoFromTrash
        }
        _ => Reversibility::Irreversible,
    }
}

pub fn new_plan_id(created_at: Timestamp, random: &str) -> String {
    let stamp: String = created_at
        .to_iso()
        .chars()
        .filter(char::is_ascii_digit)
        .collect();
    let suffix: String = random
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(16)
        .collect();
    format!("plan-{stamp}-{suffix:0<8}")
}

fn random_suffix() -> String {
    format!("{:016x}", RandomState::new().build_hasher().finish())
}

pub fn build_plan(input: PlanInput) -> Result<ActionPlan> {
    check_input(&input).map_err(Error::Invalid)?;

    let reversibility = reversibility_of(input.operation, input.source_disposition);
    let mut warnings = input.warnings;
    if reversibility == Reversibility::Irreversible
        && !warnings
            .iter()
            .any(|warning| warning == IRREVERSIBLE_WARNING)
    {
        warnings.push(IRREVERSIBLE_WARNING.into());
    }

    let (exact_item_count, selected_bytes, entries) = match &input.manager {
        Some(manager) => (
            match manager.count {
                ManagerCount::Exact(count) => Some(count),
                _ => None,
            },
            manager.estimated_bytes,
            None,
        ),
        None => (
            Some(input.entries.len() as u64),
            Some(input.entries.iter().fold(0, |total: Bytes, entry| {
                total.saturating_add(entry.reviewed_bytes)
            })),
            Some(input.entries),
        ),
    };
    let expires_at = Timestamp::from_millis(
        input
            .created_at
            .millis()
            .saturating_add(i64::from(input.expiry_minutes) * 60_000),
    );

    Ok(ActionPlan {
        id: input
            .id
            .unwrap_or_else(|| new_plan_id(input.created_at, &random_suffix())),
        operation: input.operation,
        created_at: input.created_at.to_iso(),
        expires_at: expires_at.to_iso(),
        provider_id: input.provider_id,
        finding_id: input.finding_id,
        scope_summary: input.scope_summary,
        reversibility,
        permission: match &input.manager {
            Some(manager) if manager.privilege == ManagerPrivilege::Root => {
                ActionPermission::ManagerPrivilege
            }
            _ => ActionPermission::User,
        },
        exact_item_count,
        selected_bytes,
        entries,
        manager_scope: input.manager.as_ref().map(ManagerScope::describe),
        manager: input.manager,
        regeneration_cost: input.regeneration_cost,
        destination: input.destination,
        source_disposition: input.source_disposition,
        keep_path: input.keep_path,
        rule_hash: input.rule_hash,
        warnings,
    })
}

fn check_input(input: &PlanInput) -> std::result::Result<(), String> {
    let operation = input.operation.as_str();
    if input.operation == ActionOperation::Manager {
        if input.manager.is_none() {
            return Err("A manager plan needs the bounded selection it would run".into());
        }
        if !input.entries.is_empty() {
            return Err("A manager plan names a manager's own items, not paths".into());
        }
    } else {
        if input.entries.is_empty() {
            return Err("A plan needs at least one reviewed entry".into());
        }
        if input.manager.is_some() {
            return Err(format!("A '{operation}' plan runs no manager"));
        }
    }
    if input.expiry_minutes == 0 {
        return Err("A plan has to expire at some point after it was made".into());
    }

    if input.operation == ActionOperation::DedupHardlink {
        if input.entries.len() < 2 {
            return Err("Replacing a duplicate with a hardlink needs the file to keep and at least one to replace".into());
        }
        let Some(kept) = &input.keep_path else {
            return Err("A hardlink replacement plan has to name the copy it keeps".into());
        };
        if !input.entries.iter().any(|entry| entry.path == *kept) {
            return Err("The copy a hardlink replacement keeps has to be one of the plan's own reviewed entries".into());
        }
    } else if input.keep_path.is_some() {
        return Err(format!(
            "A '{operation}' plan keeps nothing, so it carries no kept copy"
        ));
    }

    if let Some(hash) = &input.rule_hash
        && !is_lowercase_hex(hash, 64)
    {
        return Err("A rule hash is 64 lowercase hexadecimal characters or absent".into());
    }

    if publishes_output(input.operation) {
        if input.destination.is_none() || input.source_disposition.is_none() {
            return Err("A move or compress plan fixes its destination and what becomes of its source; apply time cannot choose either".into());
        }
    } else if input.destination.is_some() || input.source_disposition.is_some() {
        return Err(format!(
            "A '{operation}' plan publishes nothing, so it carries no destination or source disposition"
        ));
    }
    Ok(())
}

pub(super) fn is_lowercase_hex(text: &str, length: usize) -> bool {
    text.len() == length
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn is_expired(plan: &ActionPlan, now: Timestamp) -> bool {
    Timestamp::parse_iso(&plan.expires_at).is_none_or(|expiry| now >= expiry)
}

pub fn requires_acknowledgement(plan: &ActionPlan) -> bool {
    plan.reversibility == Reversibility::Irreversible
}

pub fn verify(plan: &ActionPlan, result: &ActionResult) -> Vec<VerificationCheck> {
    let free_space = if result.free_bytes_before.is_some() && result.free_bytes_after.is_some() {
        VerificationCheck {
            check: VerificationKind::FreeSpaceRead,
            outcome: VerificationOutcome::Passed,
            detail: "Free space was read before the first item and after the last. Other processes write to the same filesystem, so the change is not only this action's doing.".into(),
        }
    } else {
        VerificationCheck {
            check: VerificationKind::FreeSpaceRead,
            outcome: VerificationOutcome::Unavailable,
            detail: "Free space could not be read, so Disktop cannot say what changed on the filesystem.".into(),
        }
    };
    if plan.operation == ActionOperation::Manager {
        return vec![free_space];
    }

    let mut checks = Vec::new();
    if let Some(destination) = &plan.destination {
        let published = result.completed > 0 && result.failed == 0;
        checks.push(VerificationCheck {
            check: VerificationKind::DestinationPresent,
            outcome: if published {
                VerificationOutcome::Passed
            } else {
                VerificationOutcome::Unavailable
            },
            detail: if published {
                format!(
                    "{} item(s) were published into {} without overwriting anything.",
                    result.completed,
                    destination.display()
                )
            } else {
                format!(
                    "Disktop did not read {} back, so it cannot say here what is in it; the per-item results above say what each one did.",
                    destination.display()
                )
            },
        });
    }

    let unfinished = result.skipped.saturating_add(result.failed);
    checks.push(if unfinished == 0 {
        VerificationCheck {
            check: VerificationKind::SourceDisposed,
            outcome: VerificationOutcome::Passed,
            detail: format!("All {} reviewed item(s) were dealt with.", result.completed),
        }
    } else {
        VerificationCheck {
            check: VerificationKind::SourceDisposed,
            outcome: VerificationOutcome::Failed,
            detail: format!(
                "{unfinished} of the reviewed items were not: {} skipped and {} failed.",
                result.skipped, result.failed
            ),
        }
    });
    checks.push(free_space);
    checks
}

pub fn state_after_verification(state: ActionState, checks: &[VerificationCheck]) -> ActionState {
    let failed = checks
        .iter()
        .any(|check| check.outcome == VerificationOutcome::Failed);
    if failed && state != ActionState::Uncertain {
        ActionState::Partial
    } else {
        state
    }
}

#[cfg(test)]
mod tests {
    use super::super::managers::{
        ManagerActionId, ManagerItem, ManagerPreview, ManagerScopeInput, manager_scope,
    };
    use super::*;

    fn now() -> Timestamp {
        Timestamp::parse_iso("2026-10-01T09:00:00.000Z").unwrap()
    }

    fn entry(path: &str) -> PlannedEntry {
        PlannedEntry {
            path: RawPath::from_utf8(path),
            expected: EntryFingerprint {
                device: 66306,
                inode: 1179651,
                mount_id: "29".into(),
                kind: EntryKind::Directory,
                apparent_bytes: 4096,
                modified_nanoseconds: 1_758_000_000_123_456_789,
            },
            subtree: None,
            reviewed_bytes: 41_943_040,
        }
    }

    fn input(operation: ActionOperation) -> PlanInput {
        PlanInput {
            operation,
            provider_id: "cache.language".into(),
            finding_id: Some("cache.language:pip".into()),
            scope_summary: "1 directory under ~/.cache".into(),
            created_at: now(),
            expiry_minutes: 60,
            entries: vec![entry("/home/example/.cache/pip")],
            manager: None,
            regeneration_cost: None,
            destination: None,
            source_disposition: None,
            keep_path: None,
            rule_hash: None,
            warnings: vec![],
            id: None,
        }
    }

    fn publishing(operation: ActionOperation, disposition: SourceDisposition) -> PlanInput {
        PlanInput {
            destination: Some(RawPath::from_utf8("/mnt/archive")),
            source_disposition: Some(disposition),
            ..input(operation)
        }
    }

    fn hardlink(paths: &[&str], keep: Option<&str>) -> PlanInput {
        PlanInput {
            entries: paths.iter().map(|path| entry(path)).collect(),
            keep_path: keep.map(RawPath::from_utf8),
            ..input(ActionOperation::DedupHardlink)
        }
    }

    fn scope(
        action: ManagerActionId,
        items: &[&str],
        count: ManagerCount,
        bytes: Option<u64>,
    ) -> ManagerScope {
        manager_scope(ManagerScopeInput {
            action,
            items: items
                .iter()
                .map(|id| ManagerItem {
                    id: (*id).into(),
                    bytes,
                })
                .collect(),
            parameters: Default::default(),
            count,
            estimated_bytes: bytes,
            preview: ManagerPreview::None,
        })
        .unwrap()
    }

    fn managed(manager: ManagerScope) -> PlanInput {
        PlanInput {
            entries: vec![],
            manager: Some(manager),
            ..input(ActionOperation::Manager)
        }
    }

    #[test]
    fn a_plan_id_fits_the_engine_identifier_rule() {
        assert_eq!(
            new_plan_id(now(), "9f2c1ab0-7d4e5610ffff"),
            "plan-20261001090000000-9f2c1ab07d4e5610"
        );
        assert_eq!(new_plan_id(now(), "ab"), "plan-20261001090000000-ab000000");
        let ids = [(); 2].map(|()| build_plan(input(ActionOperation::Trash)).unwrap().id);
        assert_ne!(ids[0], ids[1]);
    }

    #[test]
    fn a_plan_expires_at_the_moment_it_says() {
        let mut plan = build_plan(input(ActionOperation::Trash)).unwrap();
        assert_eq!(plan.expires_at, "2026-10-01T10:00:00.000Z");
        for (moment, expired) in [
            ("2026-10-01T09:59:59.999Z", false),
            ("2026-10-01T10:00:00.000Z", true),
        ] {
            assert_eq!(
                is_expired(&plan, Timestamp::parse_iso(moment).unwrap()),
                expired
            );
        }
        plan.expires_at = "never".into();
        assert!(is_expired(&plan, now()));
    }

    #[test]
    fn reversibility_follows_the_operation_and_the_source_disposition() {
        use ActionOperation::*;
        let kept = hardlink(&["/h/a", "/h/b"], Some("/h/a"));
        for (plan, irreversible) in [
            (input(Trash), false),
            (input(Permanent), true),
            (input(EmptyTrash), true),
            (publishing(Move, SourceDisposition::Trash), false),
            (publishing(Move, SourceDisposition::Permanent), true),
            (publishing(Compress, SourceDisposition::Trash), false),
            (publishing(Compress, SourceDisposition::Permanent), true),
            (kept, true),
        ] {
            let plan = build_plan(plan).unwrap();
            assert_eq!(requires_acknowledgement(&plan), irreversible, "{plan:?}");
            assert_eq!(
                plan.warnings
                    .iter()
                    .any(|warning| warning.contains("cannot be undone")),
                irreversible
            );
        }
    }

    #[test]
    fn a_plan_keeps_what_was_reviewed_and_totals_it() {
        let plan = build_plan(PlanInput {
            entries: vec![entry("/h/a"), entry("/h/b")],
            rule_hash: Some("a".repeat(64)),
            ..publishing(ActionOperation::Move, SourceDisposition::Trash)
        })
        .unwrap();
        assert_eq!(plan.selected_bytes, Some(83_886_080));
        assert_eq!(plan.exact_item_count, Some(2));
        assert_eq!(plan.destination, Some(RawPath::from_utf8("/mnt/archive")));
        assert_eq!(plan.source_disposition, Some(SourceDisposition::Trash));
        assert_eq!(plan.rule_hash, Some("a".repeat(64)));
        assert_eq!(plan.permission, ActionPermission::User);

        let plan = build_plan(hardlink(&["/h/a", "/h/b"], Some("/h/a"))).unwrap();
        assert_eq!(plan.keep_path, Some(RawPath::from_utf8("/h/a")));
    }

    #[test]
    fn an_input_that_leaves_apply_a_choice_is_refused() {
        use ActionOperation::*;
        let apt = || scope(ManagerActionId::AptClean, &[], ManagerCount::Unknown, None);
        let refused = [
            PlanInput {
                entries: vec![],
                ..input(Trash)
            },
            PlanInput {
                expiry_minutes: 0,
                ..input(Trash)
            },
            PlanInput {
                rule_hash: Some("not-a-hash".into()),
                ..input(Trash)
            },
            PlanInput {
                keep_path: Some(RawPath::from_utf8("/h/a")),
                ..input(Trash)
            },
            PlanInput {
                manager: Some(apt()),
                ..input(Trash)
            },
            PlanInput {
                manager: Some(apt()),
                ..input(Manager)
            },
            PlanInput {
                entries: vec![],
                ..input(Manager)
            },
            input(Move),
            PlanInput {
                destination: None,
                ..publishing(Move, SourceDisposition::Trash)
            },
            PlanInput {
                source_disposition: None,
                ..publishing(Move, SourceDisposition::Trash)
            },
            PlanInput {
                destination: None,
                ..publishing(Compress, SourceDisposition::Trash)
            },
            publishing(Trash, SourceDisposition::Trash),
            PlanInput {
                source_disposition: Some(SourceDisposition::Trash),
                ..hardlink(&["/h/a", "/h/b"], Some("/h/a"))
            },
            hardlink(&["/h/a"], Some("/h/a")),
            hardlink(&["/h/a", "/h/b"], None),
            hardlink(&["/h/a", "/h/b"], Some("/h/c")),
        ];
        for plan in refused {
            assert!(
                matches!(build_plan(plan.clone()), Err(Error::Invalid(_))),
                "{plan:?}"
            );
        }
    }

    #[test]
    fn a_manager_plan_promises_only_what_its_manager_could() {
        let plan = build_plan(managed(scope(
            ManagerActionId::FlatpakRemoveUnusedSystem,
            &[],
            ManagerCount::Unknown,
            None,
        )))
        .unwrap();
        assert_eq!(
            plan.manager_scope.as_deref(),
            Some("sudo flatpak uninstall --system --unused --noninteractive -y")
        );
        assert_eq!(plan.permission, ActionPermission::ManagerPrivilege);
        assert_eq!(plan.reversibility, Reversibility::Irreversible);
        assert_eq!(
            (plan.exact_item_count, plan.selected_bytes, plan.entries),
            (None, None, None)
        );

        let container = "c".repeat(64);
        let plan = build_plan(managed(scope(
            ManagerActionId::DockerRemoveStoppedContainers,
            &[&container],
            ManagerCount::Exact(1),
            Some(10),
        )))
        .unwrap();
        assert_eq!(
            (plan.exact_item_count, plan.selected_bytes),
            (Some(1), Some(10))
        );
        assert_eq!(plan.permission, ActionPermission::User);
    }

    #[test]
    fn verification_reports_what_the_result_makes_checkable() {
        use VerificationOutcome::*;
        let result = |completed, skipped, failed, free| ActionResult {
            plan_id: "plan".into(),
            completed,
            skipped,
            failed,
            selected_bytes: None,
            bytes_moved_to_trash: 0,
            free_bytes_before: free,
            free_bytes_after: free,
            state: ActionState::Complete,
            journal_id: "journal".into(),
            undo_available: false,
            verification: vec![],
        };
        let plan = build_plan(publishing(ActionOperation::Move, SourceDisposition::Trash)).unwrap();
        for (result, expected, state) in [
            (
                result(2, 0, 0, Some(1)),
                [Passed, Passed, Passed],
                ActionState::Complete,
            ),
            (
                result(1, 1, 0, None),
                [Passed, Failed, Unavailable],
                ActionState::Partial,
            ),
            (
                result(1, 0, 1, Some(1)),
                [Unavailable, Failed, Passed],
                ActionState::Partial,
            ),
            (
                result(0, 0, 0, None),
                [Unavailable, Passed, Unavailable],
                ActionState::Complete,
            ),
        ] {
            let checks = verify(&plan, &result);
            let outcomes: Vec<_> = checks.iter().map(|check| check.outcome).collect();
            assert_eq!(outcomes, expected);
            assert_eq!(state_after_verification(result.state, &checks), state);
            assert_eq!(
                state_after_verification(ActionState::Uncertain, &checks),
                ActionState::Uncertain
            );
        }

        let plan = build_plan(managed(scope(
            ManagerActionId::AptClean,
            &[],
            ManagerCount::Unknown,
            None,
        )))
        .unwrap();
        assert_eq!(verify(&plan, &result(0, 0, 1, None)).len(), 1);
    }
}
