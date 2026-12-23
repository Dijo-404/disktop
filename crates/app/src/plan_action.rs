use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use disktop_core::domain::actions::{
    ActionOperation, ActionPlan, EntryFingerprint, PlanInput, PlannedEntry, SourceDisposition,
    build_plan, publishes_output,
};
use disktop_core::domain::errors::{OperationFailure, OperationFailureCode as Code};
use disktop_core::domain::findings::{Finding, FindingConfidence};
use disktop_core::domain::managers::{ManagerActionId, ManagerScopeInput, manager_scope};
use disktop_core::domain::models::{Bytes, EntryKind};
use disktop_core::domain::paths::{RawPath, is_within};
use disktop_core::domain::protected_paths::{
    ProtectedPathContext, TargetVerdict, classify_destination, classify_generic_target,
};
use disktop_core::domain::time::Timestamp;
use disktop_core::ports::actions::{InspectOutcome, InspectPort, PlanStore};
use disktop_core::ports::inventory::InventoryPort;
use disktop_core::ports::managers::{ManagerInventoryPort, ManagerPreviewOutcome};
use disktop_core::ports::providers::{FootprintMeasurement, FootprintPort, PathFacts, PathProbe};
use disktop_core::{CancelToken, Error, Result};

use crate::footprint::{FootprintRequest, FootprintService};

#[derive(Clone, Debug, PartialEq)]
pub struct PlanRequest {
    pub operation: ActionOperation,
    pub finding_id: Option<String>,
    pub path: Option<RawPath>,
    pub destination: Option<RawPath>,
    pub source_disposition: Option<SourceDisposition>,
    pub keep_path: Option<RawPath>,
    pub replace_path: Option<RawPath>,
    pub duplicate: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlanSettings {
    pub home: RawPath,
    pub allowed_roots: Vec<RawPath>,
    pub excluded_roots: Vec<RawPath>,
    pub trash_directory: RawPath,
    pub expiry_minutes: u32,
    pub effective_user_id: Option<u64>,
}

#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq)]
pub enum PlanOutcome {
    Planned(ActionPlan),
    Refused(OperationFailure),
}

pub type RuleHashFor = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

#[derive(Clone)]
pub struct PlanDependencies {
    pub footprint: Arc<FootprintService>,
    pub inventory: Arc<dyn InventoryPort>,
    pub paths: Arc<dyn PathProbe>,
    pub footprints: Arc<dyn FootprintPort>,
    pub store: Arc<dyn PlanStore>,
    pub inspect: Arc<dyn InspectPort>,
    pub managers: Option<Arc<dyn ManagerInventoryPort>>,
    pub settings: PlanSettings,
    pub now: Arc<dyn Fn() -> Timestamp + Send + Sync>,
    pub rule_hash_for: Option<RuleHashFor>,
}

pub const ROOT_REFUSAL: &str = "Disktop is running as root, where it reads everything and changes no file itself. Run it as the user who owns these files; only a reviewed manager action runs as root.";

const MANAGER_PREFIX: &str = "managers:";

enum Stop {
    Refused(OperationFailure),
    Failed(Error),
}

impl From<Error> for Stop {
    fn from(error: Error) -> Self {
        Self::Failed(error)
    }
}

type Step<T> = std::result::Result<T, Stop>;

fn refuse<T>(code: Code, message: impl Into<String>) -> Step<T> {
    Err(Stop::Refused(OperationFailure::new(code, message)))
}

struct Subject {
    paths: Vec<RawPath>,
    provider_id: String,
    finding_id: Option<String>,
    regeneration_cost: Option<String>,
    warnings: Vec<String>,
}

pub struct PlanService {
    dependencies: PlanDependencies,
}

impl PlanService {
    pub fn new(dependencies: PlanDependencies) -> Self {
        Self { dependencies }
    }

    pub fn plan(&self, request: &PlanRequest, cancel: &CancelToken) -> Result<PlanOutcome> {
        let planned = if request.operation == ActionOperation::Manager {
            self.plan_manager(request, cancel)
        } else {
            self.plan_paths(request, cancel)
        };
        match planned {
            Ok(plan) => {
                self.dependencies.store.save(&plan)?;
                let _ = self.dependencies.store.prune((self.dependencies.now)());
                Ok(PlanOutcome::Planned(plan))
            }
            Err(Stop::Refused(failure)) => Ok(PlanOutcome::Refused(failure)),
            Err(Stop::Failed(error)) => Err(error),
        }
    }

    fn plan_paths(&self, request: &PlanRequest, cancel: &CancelToken) -> Step<ActionPlan> {
        let settings = &self.dependencies.settings;
        let Some(context) = self.protected_path_context() else {
            return refuse(
                Code::InvalidPlan,
                "The mount table could not be read, so no target can be cleared. Nothing was planned.",
            );
        };
        let subject = self.resolve_subject(request, cancel)?;
        check_targets(
            request.operation,
            &subject.paths,
            &settings.trash_directory,
            &context,
        )?;
        if settings.effective_user_id == Some(0) {
            return refuse(Code::PermissionDenied, ROOT_REFUSAL);
        }
        let destination = self.resolve_destination(request, &subject.paths, &context)?;
        let keep_path = resolve_keep_path(request, &subject.paths)?;

        let measured = self.measure(&subject.paths, cancel);
        let mut entries = Vec::with_capacity(subject.paths.len());
        for path in &subject.paths {
            let Some(facts) = self.dependencies.paths.facts(path)? else {
                return refuse(
                    Code::ChangedTarget,
                    format!(
                        "{} is no longer there, so there is nothing to review.",
                        path.display()
                    ),
                );
            };
            if facts.kind == EntryKind::Other {
                return refuse(
                    Code::InvalidPlan,
                    format!(
                        "{} is not a file, directory, or symlink, so Disktop will not act on it.",
                        path.display()
                    ),
                );
            }
            entries.push(to_entry(
                path,
                facts,
                measured.get(path).and_then(|found| found.bytes),
            ));
        }
        self.review_subtrees(&mut entries, cancel)?;

        let devices: BTreeSet<u64> = entries.iter().map(|entry| entry.expected.device).collect();
        if request.operation == ActionOperation::DedupHardlink && devices.len() > 1 {
            return refuse(
                Code::InvalidPlan,
                "These files are not on the same filesystem, so a hardlink cannot join them.",
            );
        }

        let rule_hash = match (&subject.finding_id, &self.dependencies.rule_hash_for) {
            (Some(finding_id), Some(rule_hash_for)) => rule_hash_for(finding_id),
            _ => None,
        };
        let mut warnings = subject.warnings;
        if entries.iter().any(|entry| {
            entry.expected.kind == EntryKind::Directory && !measured.contains_key(&entry.path)
        }) {
            warnings.push("A directory's footprint could not be measured, so the totals here cover the entries themselves and not everything inside them.".into());
        }
        warnings.extend(measured.values().filter(|found| found.partial).map(|found| {
            format!(
                "Something inside {} could not be read or is excluded from scans, so this plan may cover more than the size shown.",
                found.path.display()
            )
        }));

        Ok(build_plan(PlanInput {
            operation: request.operation,
            provider_id: subject.provider_id,
            finding_id: subject.finding_id,
            scope_summary: scope_summary(&entries),
            created_at: (self.dependencies.now)(),
            expiry_minutes: settings.expiry_minutes,
            entries,
            manager: None,
            regeneration_cost: subject.regeneration_cost,
            destination,
            source_disposition: request.source_disposition,
            keep_path,
            rule_hash,
            warnings,
            id: None,
        })?)
    }

    fn plan_manager(&self, request: &PlanRequest, cancel: &CancelToken) -> Step<ActionPlan> {
        const CANCELLED: &str = "Manager planning was cancelled; nothing was planned.";
        if cancel.is_cancelled() {
            return refuse(Code::Cancelled, CANCELLED);
        }
        if request.path.is_some()
            || request.destination.is_some()
            || request.source_disposition.is_some()
            || request.keep_path.is_some()
            || request.replace_path.is_some()
        {
            return refuse(
                Code::InvalidInput,
                "A manager plan names a manager finding, not a path, destination, or kept copy.",
            );
        }
        let Some((finding_id, action)) = request
            .finding_id
            .as_deref()
            .and_then(|id| Some((id, id.strip_prefix(MANAGER_PREFIX)?)))
        else {
            return refuse(
                Code::InvalidInput,
                "A manager plan needs a finding from 'disktop clean' whose id starts with 'managers:'.",
            );
        };
        let Some(action) = ManagerActionId::parse(action) else {
            return refuse(
                Code::InvalidPlan,
                format!(
                    "{finding_id} is reported for information; Disktop offers no action on it."
                ),
            );
        };
        let Some(managers) = &self.dependencies.managers else {
            return refuse(
                Code::NotImplemented,
                "No manager adapter is available in this build.",
            );
        };
        let preview = managers.preview(action, &BTreeMap::new(), cancel);
        if cancel.is_cancelled() {
            return refuse(Code::Cancelled, CANCELLED);
        }
        let proposal = match preview? {
            ManagerPreviewOutcome::Proposal(proposal) => proposal,
            ManagerPreviewOutcome::Refused {
                message,
                capability,
            } => {
                let code = if capability.is_some() {
                    Code::Unsupported
                } else {
                    Code::InvalidPlan
                };
                return refuse(code, message);
            }
        };
        if !proposal.offered {
            return refuse(
                Code::InvalidPlan,
                format!(
                    "{}: there is nothing here Disktop will offer to remove right now.",
                    proposal.title
                ),
            );
        }
        let scope = match manager_scope(ManagerScopeInput {
            action,
            items: proposal.items,
            parameters: proposal.parameters,
            count: proposal.count,
            estimated_bytes: proposal.estimated_bytes,
            preview: proposal.preview,
        }) {
            Ok(scope) => scope,
            Err(error) => {
                return refuse(
                    Code::InvalidPlan,
                    format!("The manager's selection could not be reviewed: {error}"),
                );
            }
        };
        let spec = action.spec();
        let warnings = spec
            .warnings
            .iter()
            .map(|warning| (*warning).to_owned())
            .chain(proposal.evidence)
            .collect();
        Ok(build_plan(PlanInput {
            operation: ActionOperation::Manager,
            provider_id: "managers".into(),
            finding_id: Some(finding_id.into()),
            scope_summary: proposal.title,
            created_at: (self.dependencies.now)(),
            expiry_minutes: self.dependencies.settings.expiry_minutes,
            entries: Vec::new(),
            manager: Some(scope),
            regeneration_cost: spec.regeneration_cost.map(Into::into),
            destination: None,
            source_disposition: None,
            keep_path: None,
            rule_hash: None,
            warnings,
            id: None,
        })?)
    }

    fn protected_path_context(&self) -> Option<ProtectedPathContext> {
        let settings = &self.dependencies.settings;
        let mount_roots = self.dependencies.inventory.list().mount_points;
        (!mount_roots.is_empty()).then(|| ProtectedPathContext {
            home_directory: settings.home.clone(),
            allowed_roots: settings.allowed_roots.clone(),
            mount_roots,
            excluded_roots: settings.excluded_roots.clone(),
        })
    }

    fn resolve_subject(&self, request: &PlanRequest, cancel: &CancelToken) -> Step<Subject> {
        if request.operation == ActionOperation::EmptyTrash {
            let trash = request
                .path
                .as_ref()
                .unwrap_or(&self.dependencies.settings.trash_directory);
            return Ok(Subject {
                paths: vec![trash.clone()],
                provider_id: "trash".into(),
                finding_id: None,
                regeneration_cost: None,
                warnings: vec!["Everything in Trash goes. Anything Disktop moved there is no longer recoverable with 'disktop undo'.".into()],
            });
        }
        if let Some(path) = &request.path {
            return explicit_subject(request, path);
        }
        if request.replace_path.is_some() {
            return refuse(
                Code::InvalidInput,
                "'--replace' names a second path, so it goes with '--path' rather than with a finding.",
            );
        }
        let Some(finding_id) = &request.finding_id else {
            return refuse(
                Code::InvalidInput,
                "Planning needs a finding ID or a --path.",
            );
        };
        let summary = self.dependencies.footprint.discover(
            &FootprintRequest {
                measure_sizes: true,
                ..Default::default()
            },
            cancel,
        )?;
        match summary
            .findings
            .into_iter()
            .find(|finding| finding.id == *finding_id)
        {
            Some(finding) => from_finding(finding),
            None => refuse(
                Code::InvalidInput,
                format!(
                    "No finding called '{finding_id}' was discovered. Run 'disktop clean' to see what is there now."
                ),
            ),
        }
    }

    fn resolve_destination(
        &self,
        request: &PlanRequest,
        sources: &[RawPath],
        context: &ProtectedPathContext,
    ) -> Step<Option<RawPath>> {
        let operation = request.operation.as_str();
        if !publishes_output(request.operation) {
            if request.destination.is_some() || request.source_disposition.is_some() {
                return refuse(
                    Code::InvalidInput,
                    format!(
                        "A '{operation}' plan publishes nothing, so '--destination' and '--source' do not apply to it."
                    ),
                );
            }
            return Ok(None);
        }
        if request.source_disposition.is_none() {
            return refuse(
                Code::InvalidInput,
                format!(
                    "A '{operation}' plan has to say what becomes of the source. Pass '--source trash' or '--source permanent'."
                ),
            );
        }
        let Some(named) = request
            .destination
            .clone()
            .or_else(|| default_destination(request.operation, sources))
        else {
            return refuse(
                Code::InvalidInput,
                "A move has to name the directory it publishes into. Pass '--destination PATH'.",
            );
        };
        if let TargetVerdict::Refused { code, reason } = classify_destination(&named, context) {
            return refuse(
                code,
                format!("{} cannot be written into: {reason}.", named.display()),
            );
        }
        let Some(destination) = self.dependencies.paths.facts(&named)? else {
            return refuse(
                Code::InvalidPlan,
                format!(
                    "{} is not there. Disktop publishes into a directory that already exists rather than creating one.",
                    named.display()
                ),
            );
        };
        if destination.kind != EntryKind::Directory {
            return refuse(
                Code::InvalidPlan,
                format!("{} is not a directory.", named.display()),
            );
        }
        for path in sources {
            if is_within(path.bytes(), named.bytes()) {
                return refuse(
                    Code::InvalidPlan,
                    format!(
                        "{} is inside {}, so publishing there would write the output into what it is copying.",
                        named.display(),
                        path.display()
                    ),
                );
            }
            if request.operation == ActionOperation::Move
                && self
                    .dependencies
                    .paths
                    .facts(path)?
                    .is_some_and(|source| source.device == destination.device)
            {
                return refuse(
                    Code::InvalidPlan,
                    format!(
                        "{} is on the same filesystem as {}. Moving within one filesystem frees nothing; use 'mv' or plan a different destination.",
                        named.display(),
                        path.display()
                    ),
                );
            }
        }
        Ok(Some(named))
    }

    fn measure(
        &self,
        paths: &[RawPath],
        cancel: &CancelToken,
    ) -> BTreeMap<RawPath, FootprintMeasurement> {
        self.dependencies
            .footprints
            .measure(paths, cancel)
            .map(|reading| reading.measurements)
            .unwrap_or_default()
            .into_iter()
            .filter(|measurement| measurement.bytes.is_some())
            .map(|measurement| (measurement.path.clone(), measurement))
            .collect()
    }

    fn review_subtrees(&self, entries: &mut [PlannedEntry], cancel: &CancelToken) -> Step<()> {
        let directories: Vec<RawPath> = entries
            .iter()
            .filter(|entry| entry.expected.kind == EntryKind::Directory)
            .map(|entry| entry.path.clone())
            .collect();
        if directories.is_empty() {
            return Ok(());
        }
        let mut answers = match self.dependencies.inspect.inspect(&directories, cancel) {
            Ok(answers) => answers,
            Err(error) => {
                return refuse(
                    Code::Unsupported,
                    format!(
                        "What is inside a directory could not be recorded, so it was not planned: {error}"
                    ),
                );
            }
        };
        for entry in entries
            .iter_mut()
            .filter(|entry| entry.expected.kind == EntryKind::Directory)
        {
            let (code, message) = match answers.remove(&entry.path.base64()) {
                Some(InspectOutcome::Inspected(subtree)) => {
                    entry.subtree = Some(subtree);
                    continue;
                }
                Some(InspectOutcome::Refused { code, message }) => {
                    (inspect_failure(&code), message)
                }
                None => (
                    Code::InternalError,
                    "the helper did not answer for it".into(),
                ),
            };
            return refuse(
                code,
                format!("{} cannot be reviewed: {message}", entry.path.display()),
            );
        }
        Ok(())
    }
}

fn check_targets(
    operation: ActionOperation,
    paths: &[RawPath],
    trash: &RawPath,
    context: &ProtectedPathContext,
) -> Step<()> {
    if operation == ActionOperation::EmptyTrash {
        if paths.iter().any(|path| path != trash) {
            return refuse(
                Code::ProtectedPath,
                format!(
                    "Only {} can be emptied. 'empty-trash' is not a way to remove an ordinary directory.",
                    trash.display()
                ),
            );
        }
        return Ok(());
    }
    for path in paths {
        if let TargetVerdict::Refused { code, reason } = classify_generic_target(path, context) {
            return refuse(
                code,
                format!("{} cannot be cleaned up: {reason}.", path.display()),
            );
        }
    }
    Ok(())
}

fn resolve_keep_path(request: &PlanRequest, paths: &[RawPath]) -> Step<Option<RawPath>> {
    if request.operation != ActionOperation::DedupHardlink {
        if request.keep_path.is_some() {
            return refuse(
                Code::InvalidInput,
                format!(
                    "A '{}' plan keeps nothing, so '--keep-path' does not apply to it.",
                    request.operation.as_str()
                ),
            );
        }
        return Ok(None);
    }
    if paths.len() < 2 {
        return refuse(
            Code::InvalidPlan,
            "Replacing a duplicate with a hardlink needs at least two files: the one to keep and the one to replace.",
        );
    }
    let kept = request.keep_path.as_ref().unwrap_or(&paths[0]);
    if !paths.contains(kept) {
        return refuse(
            Code::InvalidPlan,
            format!(
                "{} is not one of the files this plan covers, so it cannot be the copy that is kept.",
                kept.display()
            ),
        );
    }
    Ok(Some(kept.clone()))
}

fn default_destination(operation: ActionOperation, paths: &[RawPath]) -> Option<RawPath> {
    if operation != ActionOperation::Compress {
        return None;
    }
    let bytes = paths.first()?.bytes();
    let slash = bytes.iter().rposition(|byte| *byte == b'/')?;
    (slash > 0).then(|| RawPath::from_bytes(&bytes[..slash]))
}

fn explicit_subject(request: &PlanRequest, path: &RawPath) -> Step<Subject> {
    let (paths, warning) = match &request.replace_path {
        None => (
            vec![path.clone()],
            if request.duplicate {
                "The duplicate search found this: another file held the same contents."
            } else {
                "You picked this yourself. Make sure you do not need it."
            },
        ),
        Some(_) if request.operation != ActionOperation::DedupHardlink => {
            return refuse(
                Code::InvalidInput,
                format!(
                    "A '{}' plan replaces nothing with a link, so '--replace' does not apply to it.",
                    request.operation.as_str()
                ),
            );
        }
        Some(replaced) if replaced == path => {
            return refuse(
                Code::InvalidInput,
                "A file cannot be replaced by a link to itself. '--path' is the copy kept and '--replace' is the copy that becomes a name for it.",
            );
        }
        Some(replaced) => (
            vec![path.clone(), replaced.clone()],
            if request.duplicate {
                "The duplicate search found these. Disktop compares them byte for byte before it replaces either."
            } else {
                "You picked these yourself. Disktop compares them byte for byte before it replaces either."
            },
        ),
    };
    Ok(Subject {
        paths,
        provider_id: "explicit-path".into(),
        finding_id: None,
        regeneration_cost: None,
        warnings: vec![warning.into()],
    })
}

fn from_finding(finding: Finding) -> Step<Subject> {
    if finding.paths.is_empty() {
        return refuse(
            Code::InvalidPlan,
            format!(
                "{} names a manager's own state rather than paths, and manager cleanup is not implemented yet.",
                finding.id
            ),
        );
    }
    if finding.available_action_ids.is_empty() {
        return refuse(
            Code::InvalidPlan,
            format!(
                "{} is reported for information; the detector offers no action on it.",
                finding.id
            ),
        );
    }
    let mut warnings = finding.evidence;
    if finding.active {
        warnings.push("This data is in use. Removing it may interrupt the program holding it or lose work in progress.".into());
    }
    if finding.confidence != FindingConfidence::Observed {
        warnings.push(format!(
            "The detector is {} rather than certain about this finding.",
            finding.confidence.as_str()
        ));
    }
    Ok(Subject {
        paths: finding.paths,
        provider_id: finding.provider_id,
        finding_id: Some(finding.id),
        regeneration_cost: finding.regeneration_cost,
        warnings,
    })
}

fn to_entry(path: &RawPath, facts: PathFacts, measured: Option<Bytes>) -> PlannedEntry {
    PlannedEntry {
        path: path.clone(),
        expected: EntryFingerprint {
            device: facts.device,
            inode: facts.inode,
            mount_id: facts.mount_id,
            kind: facts.kind,
            apparent_bytes: facts.apparent_bytes,
            modified_nanoseconds: facts.modified_nanoseconds.max(0),
        },
        subtree: None,
        reviewed_bytes: measured.unwrap_or(facts.allocated_bytes),
    }
}

fn inspect_failure(code: &str) -> Code {
    match Code::parse(code) {
        Some(
            known @ (Code::ProtectedPath
            | Code::PermissionDenied
            | Code::ChangedTarget
            | Code::Cancelled),
        ) => known,
        _ => Code::InvalidPlan,
    }
}

fn scope_summary(entries: &[PlannedEntry]) -> String {
    let directories = entries
        .iter()
        .filter(|entry| entry.expected.kind == EntryKind::Directory)
        .count();
    let parts: Vec<String> = [
        (directories, "directory", "directories"),
        (entries.len() - directories, "entry", "entries"),
    ]
    .into_iter()
    .filter(|(count, ..)| *count > 0)
    .map(|(count, one, many)| format!("{count} {}", if count == 1 { one } else { many }))
    .collect();
    let first = entries
        .first()
        .map_or_else(|| "nothing".into(), |entry| entry.path.display());
    format!("{}, starting at {first}", parts.join(" and "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use disktop_core::domain::actions::{Reversibility, SubtreeManifest};
    use disktop_core::domain::findings::{FindingCategory, FindingSize, SizeBasis};
    use disktop_core::domain::managers::{ManagerCount, ManagerItem, ManagerPreview};
    use disktop_core::domain::models::{Capability, CapabilityStatus};
    use disktop_core::ports::inventory::InventoryResult;
    use disktop_core::ports::managers::{BytesBasis, ManagerDiscovery, ManagerProposal};
    use disktop_core::ports::providers::{
        DiscoveryEnvironment, DiscoveryResult, FindingProvider, FootprintReading, IndexEntries,
        IndexSearch, IndexSearchPort, OwnerUsageReading, ToolOutput, ToolPort,
    };
    use disktop_core::ports::scan::{EntryFilter, EntrySort};
    use std::sync::Mutex;

    const TRASH: &str = "/home/example/.local/share/Trash";
    const PIP: &str = "cache.language:pip";
    const CONTAINERS: &str = "managers:docker.remove-stopped-containers";
    const MEASURED: Bytes = 7_314_112_512;

    type FactsFor = Box<dyn Fn(&str) -> Option<PathFacts> + Send + Sync>;

    struct Fake {
        findings: Vec<Finding>,
        mounts: Vec<RawPath>,
        facts: FactsFor,
        measured: Option<Bytes>,
        partial: bool,
        inspect_refusal: Option<(&'static str, &'static str)>,
        inspect_fails: bool,
        preview: ManagerPreviewOutcome,
        saved: Mutex<Vec<ActionPlan>>,
        pruned: Mutex<Vec<Timestamp>>,
        inspected: Mutex<Vec<RawPath>>,
    }

    impl Default for Fake {
        fn default() -> Self {
            Self {
                findings: vec![finding()],
                mounts: vec![path("/"), path("/home")],
                facts: Box::new(|_| Some(facts(EntryKind::Directory, 66306))),
                measured: Some(MEASURED),
                partial: false,
                inspect_refusal: None,
                inspect_fails: false,
                preview: ManagerPreviewOutcome::Proposal(proposal()),
                saved: Mutex::default(),
                pruned: Mutex::default(),
                inspected: Mutex::default(),
            }
        }
    }

    impl InventoryPort for Fake {
        fn list(&self) -> InventoryResult {
            InventoryResult {
                devices: Vec::new(),
                volumes: Vec::new(),
                filesystems: Vec::new(),
                mount_points: self.mounts.clone(),
                unmounted: Vec::new(),
                warnings: Vec::new(),
                capability: available(),
            }
        }

        fn mount_options_for(&self, _: &RawPath) -> Option<Vec<String>> {
            None
        }
    }

    impl PathProbe for Fake {
        fn facts(&self, path: &RawPath) -> Result<Option<PathFacts>> {
            Ok((self.facts)(path.utf8().unwrap()))
        }

        fn list(&self, _: &RawPath) -> Result<Vec<RawPath>> {
            Ok(Vec::new())
        }

        fn read_text(&self, _: &RawPath, _: usize) -> Result<Option<String>> {
            Ok(None)
        }
    }

    impl FootprintPort for Fake {
        fn measure(&self, paths: &[RawPath], _: &CancelToken) -> Result<FootprintReading> {
            Ok(FootprintReading {
                measurements: paths
                    .iter()
                    .map(|path| FootprintMeasurement {
                        path: path.clone(),
                        bytes: self.measured,
                        basis: if self.measured.is_some() {
                            SizeBasis::MeasuredAllocated
                        } else {
                            SizeBasis::Unknown
                        },
                        explanation: "Blocks on disk.".into(),
                        partial: self.partial,
                    })
                    .collect(),
                warnings: Vec::new(),
                complete: true,
            })
        }
    }

    impl InspectPort for Fake {
        fn inspect(
            &self,
            paths: &[RawPath],
            _: &CancelToken,
        ) -> Result<BTreeMap<String, InspectOutcome>> {
            if self.inspect_fails {
                return Err(Error::CapabilityUnavailable(Capability {
                    status: CapabilityStatus::UnsupportedKernel,
                    explanation: "openat2 is missing".into(),
                }));
            }
            self.inspected.lock().unwrap().extend_from_slice(paths);
            let answer = match self.inspect_refusal {
                Some((code, message)) => InspectOutcome::Refused {
                    code: code.into(),
                    message: message.into(),
                },
                None => InspectOutcome::Inspected(manifest()),
            };
            Ok(paths
                .iter()
                .map(|path| (path.base64(), answer.clone()))
                .collect())
        }
    }

    impl PlanStore for Fake {
        fn save(&self, plan: &ActionPlan) -> Result<()> {
            self.saved.lock().unwrap().push(plan.clone());
            Ok(())
        }

        fn get(&self, _: &str) -> Result<Option<ActionPlan>> {
            Ok(None)
        }

        fn list(&self) -> Result<Vec<ActionPlan>> {
            Ok(Vec::new())
        }

        fn prune(&self, now: Timestamp) -> Result<usize> {
            self.pruned.lock().unwrap().push(now);
            Err(Error::Internal("the store is unreadable".into()))
        }
    }

    impl ManagerInventoryPort for Fake {
        fn discover(&self, _: &CancelToken) -> Result<Vec<ManagerDiscovery>> {
            Ok(Vec::new())
        }

        fn preview(
            &self,
            _: ManagerActionId,
            _: &BTreeMap<String, String>,
            _: &CancelToken,
        ) -> Result<ManagerPreviewOutcome> {
            Ok(self.preview.clone())
        }
    }

    impl ToolPort for Fake {
        fn run(&self, _: &str, _: &[&str], _: &CancelToken) -> ToolOutput {
            unreachable!()
        }
    }

    impl IndexSearchPort for Fake {
        fn directories_named(
            &self,
            _: &[String],
            _: usize,
            _: &CancelToken,
        ) -> Result<IndexSearch> {
            Ok(IndexSearch::default())
        }

        fn owner_totals(&self, _: usize, _: &CancelToken) -> Result<OwnerUsageReading> {
            Ok(OwnerUsageReading::default())
        }

        fn entries_under(
            &self,
            _: &RawPath,
            _: &EntryFilter,
            _: EntrySort,
            _: usize,
            _: &CancelToken,
        ) -> Result<IndexEntries> {
            Ok(IndexEntries::default())
        }
    }

    impl FindingProvider for Fake {
        fn id(&self) -> &str {
            "cache.language"
        }

        fn version(&self) -> u32 {
            1
        }

        fn categories(&self) -> &[FindingCategory] {
            &[FindingCategory::LanguageCache]
        }

        fn probe(&self, _: &DiscoveryEnvironment, _: &CancelToken) -> Result<Capability> {
            Ok(available())
        }

        fn discover(&self, _: &DiscoveryEnvironment, _: &CancelToken) -> Result<DiscoveryResult> {
            Ok(DiscoveryResult {
                findings: self.findings.clone(),
                warnings: Vec::new(),
                complete: true,
            })
        }
    }

    fn path(text: &str) -> RawPath {
        RawPath::from_utf8(text)
    }

    fn now() -> Timestamp {
        Timestamp::parse_iso("2026-10-01T09:00:00.000Z").unwrap()
    }

    fn available() -> Capability {
        Capability {
            status: CapabilityStatus::Available,
            explanation: "read".into(),
        }
    }

    fn manifest() -> SubtreeManifest {
        SubtreeManifest {
            entries: 3,
            digest: "a".repeat(64),
        }
    }

    fn facts(kind: EntryKind, device: u64) -> PathFacts {
        PathFacts {
            kind,
            apparent_bytes: 4096,
            allocated_bytes: 41_943_040,
            owner_id: 1000,
            modified_nanoseconds: 1_758_000_000_123_456_789,
            device,
            inode: 1_179_651,
            mount_id: "66306".into(),
        }
    }

    fn always(facts: PathFacts) -> FactsFor {
        Box::new(move |_| Some(facts.clone()))
    }

    fn across_disks(elsewhere: &'static str) -> FactsFor {
        Box::new(move |path| {
            Some(if path.starts_with(elsewhere) {
                facts(EntryKind::Directory, 2049)
            } else {
                facts(EntryKind::File, 66306)
            })
        })
    }

    fn finding() -> Finding {
        Finding {
            id: PIP.into(),
            provider_id: "cache.language".into(),
            provider_version: 1,
            category: FindingCategory::LanguageCache,
            title: "pip's download cache".into(),
            evidence: vec!["~/.cache/pip holds wheels pip downloaded.".into()],
            paths: vec![path("/home/example/.cache/pip")],
            part_of: None,
            manager_scope: None,
            manager_action: None,
            size: FindingSize {
                bytes: Some(41_943_040),
                basis: SizeBasis::MeasuredAllocated,
                explanation: "Blocks on disk.".into(),
            },
            confidence: FindingConfidence::Observed,
            capability: available(),
            available_action_ids: vec![ActionOperation::Trash],
            regeneration_cost: Some("Re-downloaded on the next install.".into()),
            active: false,
        }
    }

    fn proposal() -> ManagerProposal {
        ManagerProposal {
            action: ManagerActionId::DockerRemoveStoppedContainers,
            slug: None,
            title: "Stopped Docker containers".into(),
            evidence: vec!["2 container(s) have exited.".into()],
            items: ["a", "b"]
                .map(|id| ManagerItem {
                    id: id.repeat(64),
                    bytes: None,
                })
                .to_vec(),
            count: ManagerCount::Exact(2),
            estimated_bytes: None,
            bytes_basis: BytesBasis::Unknown,
            preview: ManagerPreview::Listed,
            offered: true,
            parameters: BTreeMap::new(),
        }
    }

    fn request(operation: ActionOperation) -> PlanRequest {
        PlanRequest {
            operation,
            finding_id: None,
            path: None,
            destination: None,
            source_disposition: None,
            keep_path: None,
            replace_path: None,
            duplicate: false,
        }
    }

    fn of_finding(operation: ActionOperation, id: &str) -> PlanRequest {
        PlanRequest {
            finding_id: Some(id.into()),
            ..request(operation)
        }
    }

    fn of_path(operation: ActionOperation, text: &str) -> PlanRequest {
        PlanRequest {
            path: Some(path(text)),
            ..request(operation)
        }
    }

    fn move_to(source: &str, destination: &str) -> PlanRequest {
        PlanRequest {
            destination: Some(path(destination)),
            source_disposition: Some(SourceDisposition::Trash),
            ..of_path(ActionOperation::Move, source)
        }
    }

    fn hardlink(keep: &str, replace: &str) -> PlanRequest {
        PlanRequest {
            replace_path: Some(path(replace)),
            ..of_path(ActionOperation::DedupHardlink, keep)
        }
    }

    fn dependencies(fake: &Arc<Fake>) -> PlanDependencies {
        let environment = DiscoveryEnvironment {
            home: path("/home/example"),
            variables: BTreeMap::new(),
            user_id: 1000,
            now: now(),
            stale_after_days: 90,
            app_image_roots: Vec::new(),
            artifact_directories: Vec::new(),
            large_log_bytes: 0,
            max_findings_per_provider: 100,
            rules: Vec::new(),
            paths: fake.clone(),
            tools: fake.clone(),
            index: fake.clone(),
        };
        PlanDependencies {
            footprint: Arc::new(FootprintService::new(
                vec![fake.clone()],
                environment,
                fake.clone(),
            )),
            inventory: fake.clone(),
            paths: fake.clone(),
            footprints: fake.clone(),
            store: fake.clone(),
            inspect: fake.clone(),
            managers: Some(fake.clone()),
            settings: PlanSettings {
                home: path("/home/example"),
                allowed_roots: vec![path("/home/example")],
                excluded_roots: vec![path("/home/example/.local/state/disktop")],
                trash_directory: path(TRASH),
                expiry_minutes: 60,
                effective_user_id: Some(1000),
            },
            now: Arc::new(now),
            rule_hash_for: Some(Arc::new(|id| {
                (id == "rules:old-downloads").then(|| "e".repeat(64))
            })),
        }
    }

    fn run(fake: &Arc<Fake>, request: &PlanRequest) -> PlanOutcome {
        PlanService::new(dependencies(fake))
            .plan(request, &CancelToken::new())
            .unwrap()
    }

    fn planned(fake: Fake, request: &PlanRequest) -> (ActionPlan, Arc<Fake>) {
        let fake = Arc::new(fake);
        match run(&fake, request) {
            PlanOutcome::Planned(plan) => {
                assert_eq!(*fake.saved.lock().unwrap(), std::slice::from_ref(&plan));
                (plan, fake)
            }
            PlanOutcome::Refused(failure) => panic!("{failure:?}"),
        }
    }

    fn assert_refused(fake: Fake, request: &PlanRequest, code: Code, text: &str) {
        let fake = Arc::new(fake);
        match run(&fake, request) {
            PlanOutcome::Refused(failure) => {
                assert_eq!(failure.code, code, "{}", failure.message);
                assert!(failure.message.contains(text), "{}", failure.message);
                assert!(fake.saved.lock().unwrap().is_empty());
            }
            PlanOutcome::Planned(plan) => panic!("{plan:?}"),
        }
    }

    fn warns(plan: &ActionPlan, text: &str) -> bool {
        plan.warnings.iter().any(|warning| warning.contains(text))
    }

    #[test]
    fn a_finding_is_planned_with_its_reviewed_identity_and_contents() {
        let (plan, fake) = planned(Fake::default(), &of_finding(ActionOperation::Trash, PIP));
        assert_eq!(plan.operation, ActionOperation::Trash);
        assert_eq!(plan.finding_id.as_deref(), Some(PIP));
        assert_eq!(plan.selected_bytes, Some(MEASURED));
        assert_eq!(
            plan.scope_summary,
            "1 directory, starting at /home/example/.cache/pip"
        );
        assert_eq!(plan.rule_hash, None);
        assert_eq!(
            plan.entries.unwrap(),
            [PlannedEntry {
                path: path("/home/example/.cache/pip"),
                expected: EntryFingerprint {
                    device: 66306,
                    inode: 1_179_651,
                    mount_id: "66306".into(),
                    kind: EntryKind::Directory,
                    apparent_bytes: 4096,
                    modified_nanoseconds: 1_758_000_000_123_456_789,
                },
                subtree: Some(manifest()),
                reviewed_bytes: MEASURED,
            }]
        );
        assert_eq!(fake.inspected.lock().unwrap().len(), 1);
        assert_eq!(fake.pruned.lock().unwrap().len(), 1);
    }

    #[test]
    fn the_operation_asked_for_is_the_one_the_plan_fixes() {
        let (plan, _) = planned(
            Fake::default(),
            &of_finding(ActionOperation::Permanent, PIP),
        );
        assert_eq!(plan.operation, ActionOperation::Permanent);
        assert_eq!(plan.reversibility, Reversibility::Irreversible);
    }

    #[test]
    fn unusable_subjects_are_refused_and_nothing_is_stored() {
        use ActionOperation::{EmptyTrash, Trash};
        for (request, code, text) in [
            (
                of_path(Trash, "/etc/passwd"),
                Code::ProtectedPath,
                "/etc/passwd cannot be cleaned up: ",
            ),
            (of_path(Trash, "/home"), Code::ProtectedPath, "/home"),
            (
                of_finding(Trash, "cache.language:absent"),
                Code::InvalidInput,
                "cache.language:absent",
            ),
            (
                request(Trash),
                Code::InvalidInput,
                "a finding ID or a --path",
            ),
            (
                of_path(EmptyTrash, "/home/example/documents"),
                Code::ProtectedPath,
                "Only /home/example/.local/share/Trash can be emptied",
            ),
        ] {
            assert_refused(Fake::default(), &request, code, text);
        }
    }

    #[test]
    fn a_finding_without_paths_or_actions_is_refused() {
        for finding in [
            Finding {
                available_action_ids: Vec::new(),
                ..finding()
            },
            Finding {
                paths: Vec::new(),
                ..finding()
            },
        ] {
            assert_refused(
                Fake {
                    findings: vec![finding],
                    ..Default::default()
                },
                &of_finding(ActionOperation::Trash, PIP),
                Code::InvalidPlan,
                PIP,
            );
        }
    }

    #[test]
    fn an_active_or_uncertain_finding_carries_a_warning() {
        let findings = vec![Finding {
            active: true,
            confidence: FindingConfidence::Likely,
            ..finding()
        }];
        let (plan, _) = planned(
            Fake {
                findings,
                ..Default::default()
            },
            &of_finding(ActionOperation::Trash, PIP),
        );
        assert!(warns(&plan, "in use"));
        assert!(warns(&plan, "likely rather than certain"));
    }

    #[test]
    fn a_missing_or_special_target_is_refused() {
        let target = of_path(ActionOperation::Trash, "/home/example/.cache/gone");
        assert_refused(
            Fake {
                facts: Box::new(|_| None),
                ..Default::default()
            },
            &target,
            Code::ChangedTarget,
            "no longer there",
        );
        assert_refused(
            Fake {
                facts: always(facts(EntryKind::Other, 1)),
                ..Default::default()
            },
            &target,
            Code::InvalidPlan,
            "not a file, directory, or symlink",
        );
    }

    #[test]
    fn an_unread_mount_table_refuses_every_plan() {
        assert_refused(
            Fake {
                mounts: Vec::new(),
                ..Default::default()
            },
            &of_finding(ActionOperation::Trash, PIP),
            Code::InvalidPlan,
            "mount table",
        );
    }

    #[test]
    fn an_unmeasured_directory_falls_back_to_its_own_stat_and_says_so() {
        let (plan, _) = planned(
            Fake {
                measured: None,
                ..Default::default()
            },
            &of_finding(ActionOperation::Trash, PIP),
        );
        assert_eq!(plan.selected_bytes, Some(41_943_040));
        assert!(warns(&plan, "could not be measured"));
    }

    #[test]
    fn a_size_that_leaves_something_out_is_a_warning_on_the_plan() {
        for partial in [true, false] {
            let fake = Fake {
                partial,
                ..Default::default()
            };
            let (plan, _) = planned(fake, &of_finding(ActionOperation::Trash, PIP));
            assert_eq!(plan.selected_bytes, Some(MEASURED));
            assert_eq!(
                warns(&plan, "/.cache/pip could not be read or is excluded"),
                partial
            );
        }
    }

    #[test]
    fn emptying_trash_plans_this_users_trash_and_records_its_contents() {
        let (plan, fake) = planned(Fake::default(), &request(ActionOperation::EmptyTrash));
        assert_eq!(plan.reversibility, Reversibility::Irreversible);
        assert!(warns(&plan, "cannot be undone"));
        let entries = plan.entries.unwrap();
        assert_eq!(entries[0].path, path(TRASH));
        assert_eq!(entries[0].subtree, Some(manifest()));
        assert_eq!(*fake.inspected.lock().unwrap(), [path(TRASH)]);
    }

    #[test]
    fn a_time_before_the_epoch_is_clamped() {
        let (plan, _) = planned(
            Fake {
                facts: always(PathFacts {
                    modified_nanoseconds: -86_400_000_000_000,
                    ..facts(EntryKind::Directory, 1)
                }),
                ..Default::default()
            },
            &of_finding(ActionOperation::Trash, PIP),
        );
        assert_eq!(plan.entries.unwrap()[0].expected.modified_nanoseconds, 0);
    }

    #[test]
    fn a_move_fixes_its_destination_and_what_becomes_of_the_source() {
        for (disposition, reversibility) in [
            (SourceDisposition::Trash, Reversibility::UndoFromTrash),
            (SourceDisposition::Permanent, Reversibility::Irreversible),
        ] {
            let request = PlanRequest {
                source_disposition: Some(disposition),
                ..move_to("/home/example/big.iso", "/mnt/archive")
            };
            let (plan, _) = planned(
                Fake {
                    facts: across_disks("/mnt/archive"),
                    ..Default::default()
                },
                &request,
            );
            assert_eq!(plan.destination, Some(path("/mnt/archive")));
            assert_eq!(plan.source_disposition, Some(disposition));
            assert_eq!(plan.reversibility, reversibility);
            assert_eq!(
                warns(&plan, "cannot be undone"),
                disposition == SourceDisposition::Permanent
            );
        }
    }

    #[test]
    fn an_unusable_move_is_refused() {
        let iso = "/home/example/big.iso";
        let missing: FactsFor =
            Box::new(|path| (path != "/mnt/archive").then(|| facts(EntryKind::File, 66306)));
        for (facts, request, code, text) in [
            (
                always(facts(EntryKind::Directory, 66306)),
                move_to(iso, "/home/example/elsewhere"),
                Code::InvalidPlan,
                "same filesystem",
            ),
            (
                across_disks("/home/example/work/archive"),
                move_to("/home/example/work", "/home/example/work/archive"),
                Code::InvalidPlan,
                "is inside",
            ),
            (
                across_disks("/mnt/archive"),
                PlanRequest {
                    destination: None,
                    ..move_to(iso, "/mnt/archive")
                },
                Code::InvalidInput,
                "--destination PATH",
            ),
            (
                across_disks("/mnt/archive"),
                PlanRequest {
                    source_disposition: None,
                    ..move_to(iso, "/mnt/archive")
                },
                Code::InvalidInput,
                "--source trash",
            ),
            (
                across_disks("/etc"),
                move_to(iso, "/etc"),
                Code::ProtectedPath,
                "cannot be written into",
            ),
            (
                missing,
                move_to(iso, "/mnt/archive"),
                Code::InvalidPlan,
                "/mnt/archive is not there",
            ),
            (
                always(facts(EntryKind::File, 2049)),
                move_to(iso, "/mnt/archive"),
                Code::InvalidPlan,
                "not a directory",
            ),
        ] {
            assert_refused(
                Fake {
                    facts,
                    ..Default::default()
                },
                &request,
                code,
                text,
            );
        }
    }

    #[test]
    fn a_compress_publishes_beside_its_source_by_default() {
        let request = PlanRequest {
            source_disposition: Some(SourceDisposition::Trash),
            ..of_path(ActionOperation::Compress, "/home/example/work")
        };
        let (plan, _) = planned(Fake::default(), &request);
        assert_eq!(plan.destination, Some(path("/home/example")));
        assert_eq!(plan.source_disposition, Some(SourceDisposition::Trash));
    }

    #[test]
    fn options_that_belong_to_another_operation_are_refused() {
        let trash = of_path(ActionOperation::Trash, "/home/example/a.bin");
        for (request, text) in [
            (
                PlanRequest {
                    replace_path: Some(path("/home/example/b.bin")),
                    ..trash.clone()
                },
                "'--replace' does not apply",
            ),
            (
                PlanRequest {
                    keep_path: Some(path("/home/example/b.bin")),
                    ..trash.clone()
                },
                "'--keep-path' does not apply",
            ),
            (
                PlanRequest {
                    destination: Some(path("/mnt/archive")),
                    ..trash
                },
                "publishes nothing",
            ),
            (
                PlanRequest {
                    replace_path: Some(path("/home/example/b.bin")),
                    ..of_finding(ActionOperation::DedupHardlink, PIP)
                },
                "goes with '--path'",
            ),
            (
                hardlink("/home/example/a.bin", "/home/example/a.bin"),
                "a link to itself",
            ),
        ] {
            assert_refused(Fake::default(), &request, Code::InvalidInput, text);
        }
    }

    #[test]
    fn a_hardlink_plan_needs_a_pair_on_one_filesystem_and_one_of_them_kept() {
        let (a, b) = ("/home/example/a.bin", "/home/example/b.bin");
        for (request, text) in [
            (of_path(ActionOperation::DedupHardlink, a), "at least two"),
            (hardlink(a, b), "not on the same filesystem"),
            (
                PlanRequest {
                    keep_path: Some(path("/home/example/c.bin")),
                    ..hardlink(a, b)
                },
                "not one of the files",
            ),
        ] {
            assert_refused(
                Fake {
                    facts: Box::new(|path| {
                        Some(facts(EntryKind::File, u64::from(path.ends_with("a.bin"))))
                    }),
                    ..Default::default()
                },
                &request,
                Code::InvalidPlan,
                text,
            );
        }
    }

    #[test]
    fn a_plan_says_whether_you_or_the_duplicate_search_found_the_file() {
        let (a, b) = ("/home/example/a.bin", "/home/example/b.bin");
        for request in [of_path(ActionOperation::Trash, a), hardlink(a, b)] {
            for duplicate in [false, true] {
                let request = PlanRequest {
                    duplicate,
                    ..request.clone()
                };
                let (plan, _) = planned(
                    Fake {
                        facts: always(facts(EntryKind::File, 66306)),
                        ..Default::default()
                    },
                    &request,
                );
                assert_eq!(warns(&plan, "The duplicate search found"), duplicate);
                assert_eq!(warns(&plan, "You picked"), !duplicate);
            }
        }
    }

    #[test]
    fn a_hardlink_plan_covers_the_whole_group_and_names_the_kept_copy() {
        let (a, b) = ("/home/example/a.bin", "/home/example/b.bin");
        let group = Finding {
            id: "duplicates:group-1".into(),
            paths: vec![path(a), path(b)],
            available_action_ids: vec![ActionOperation::DedupHardlink],
            ..finding()
        };
        let named = PlanRequest {
            keep_path: Some(path(b)),
            ..hardlink(a, b)
        };
        for (request, kept) in [
            (hardlink(a, b), a),
            (named, b),
            (
                of_finding(ActionOperation::DedupHardlink, "duplicates:group-1"),
                a,
            ),
        ] {
            let (plan, _) = planned(
                Fake {
                    findings: vec![group.clone()],
                    facts: always(facts(EntryKind::File, 66306)),
                    ..Default::default()
                },
                &request,
            );
            assert_eq!(plan.keep_path, Some(path(kept)));
            assert_eq!(plan.reversibility, Reversibility::Irreversible);
            assert_eq!(plan.destination, None);
            let paths: Vec<RawPath> = plan
                .entries
                .unwrap()
                .into_iter()
                .map(|entry| entry.path)
                .collect();
            assert_eq!(paths, [path(a), path(b)]);
        }
    }

    #[test]
    fn a_rule_finding_carries_its_rules_hash() {
        let findings = vec![Finding {
            id: "rules:old-downloads".into(),
            provider_id: "rules".into(),
            ..finding()
        }];
        let (plan, _) = planned(
            Fake {
                findings,
                ..Default::default()
            },
            &of_finding(ActionOperation::Trash, "rules:old-downloads"),
        );
        assert_eq!(plan.rule_hash, Some("e".repeat(64)));
    }

    #[test]
    fn a_file_is_planned_without_inspecting_a_subtree() {
        let (plan, fake) = planned(
            Fake {
                facts: always(facts(EntryKind::File, 1)),
                ..Default::default()
            },
            &of_path(ActionOperation::Trash, "/home/example/a.bin"),
        );
        assert_eq!(plan.entries.unwrap()[0].subtree, None);
        assert!(fake.inspected.lock().unwrap().is_empty());
        assert_eq!(
            plan.scope_summary,
            "1 entry, starting at /home/example/a.bin"
        );
    }

    #[test]
    fn a_directory_that_cannot_be_inspected_is_refused() {
        let request = of_finding(ActionOperation::Trash, PIP);
        for (helper_code, code) in [
            ("protected-path", Code::ProtectedPath),
            ("cancelled", Code::Cancelled),
            ("too-many-entries", Code::InvalidPlan),
            ("internal-error", Code::InvalidPlan),
        ] {
            assert_refused(
                Fake {
                    inspect_refusal: Some((helper_code, "mounted inside")),
                    ..Default::default()
                },
                &request,
                code,
                "cannot be reviewed: mounted inside",
            );
        }
        assert_refused(
            Fake {
                inspect_fails: true,
                ..Default::default()
            },
            &request,
            Code::Unsupported,
            "openat2 is missing",
        );
    }

    #[test]
    fn a_manager_finding_is_planned_from_a_live_preview() {
        let (plan, _) = planned(
            Fake::default(),
            &of_finding(ActionOperation::Manager, CONTAINERS),
        );
        assert_eq!(plan.exact_item_count, Some(2));
        assert_eq!(plan.reversibility, Reversibility::Irreversible);
        assert!(warns(&plan, "2 container(s) have exited."));
        assert_eq!(plan.manager.unwrap().commands.len(), 2);
    }

    #[test]
    fn an_unusable_manager_request_is_refused() {
        let manager = ActionOperation::Manager;
        let offered_nothing = ManagerPreviewOutcome::Proposal(ManagerProposal {
            offered: false,
            ..proposal()
        });
        let unreachable = ManagerPreviewOutcome::Refused {
            message: "docker is not installed.".into(),
            capability: Some(Capability {
                status: CapabilityStatus::MissingTool,
                explanation: "docker is not installed.".into(),
            }),
        };
        let unsafe_item = ManagerPreviewOutcome::Proposal(ManagerProposal {
            items: vec![ManagerItem {
                id: "--all".into(),
                bytes: None,
            }],
            ..proposal()
        });
        let good = Fake::default().preview;
        for (preview, request, code, text) in [
            (
                offered_nothing,
                of_finding(manager, CONTAINERS),
                Code::InvalidPlan,
                "nothing here",
            ),
            (
                unreachable,
                of_finding(manager, CONTAINERS),
                Code::Unsupported,
                "not installed",
            ),
            (
                unsafe_item,
                of_finding(manager, CONTAINERS),
                Code::InvalidPlan,
                "could not be reviewed",
            ),
            (
                good.clone(),
                of_finding(manager, "managers:docker.named-volumes"),
                Code::InvalidPlan,
                "reported for information",
            ),
            (
                good.clone(),
                of_finding(manager, PIP),
                Code::InvalidInput,
                "starts with 'managers:'",
            ),
            (
                good,
                of_path(manager, "/var/cache/apt"),
                Code::InvalidInput,
                "not a path",
            ),
        ] {
            assert_refused(
                Fake {
                    preview,
                    ..Default::default()
                },
                &request,
                code,
                text,
            );
        }
    }

    #[test]
    fn root_and_cancellation_stop_a_plan_before_it_is_stored() {
        let fake = Arc::new(Fake::default());
        let mut as_root = dependencies(&fake);
        as_root.settings.effective_user_id = Some(0);
        assert_eq!(
            PlanService::new(as_root)
                .plan(
                    &of_finding(ActionOperation::Trash, PIP),
                    &CancelToken::new()
                )
                .unwrap(),
            PlanOutcome::Refused(OperationFailure::new(Code::PermissionDenied, ROOT_REFUSAL))
        );

        let cancel = CancelToken::new();
        cancel.cancel();
        let outcome = PlanService::new(dependencies(&fake))
            .plan(&of_finding(ActionOperation::Manager, CONTAINERS), &cancel)
            .unwrap();
        assert!(matches!(
            outcome,
            PlanOutcome::Refused(failure) if failure.code == Code::Cancelled
        ));
        assert!(fake.saved.lock().unwrap().is_empty());
    }
}
