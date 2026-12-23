use std::collections::{BTreeSet, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use disktop_core::domain::actions::VerificationOutcome;
use disktop_core::domain::managers::{
    ManagerActionId, ManagerAdapterId, ManagerCount, ManagerItem, ManagerParameters,
    ManagerPreview, ManagerScope,
};
use disktop_core::domain::models::{Bytes, Capability, CapabilityStatus, Warning};
use disktop_core::domain::paths::sanitize_text;
use disktop_core::domain::tool_output::parse_printed_size;
use disktop_core::ports::managers::{
    BytesBasis, CommandRun, ManagerAdapter, ManagerDiscovery, ManagerPreviewOutcome,
    ManagerProposal, ManagerVerification, PreflightResult,
};
use disktop_core::ports::providers::ToolPort;
use disktop_core::{CancelToken, Result};

use super::support::{
    ask, discovered, is_available, listed_again, only_check, preview_from, proposal, refusal,
    skip_absent, total_bytes, unavailable,
};

const IMAGES: &[&str] = &[
    "image",
    "ls",
    "--filter",
    "dangling=true",
    "--no-trunc",
    "--format",
    "{{.ID}}\t{{.Size}}",
];
const CONTAINERS: &[&str] = &[
    "container",
    "ls",
    "--all",
    "--filter",
    "status=exited",
    "--filter",
    "status=created",
    "--no-trunc",
    "--format",
    "{{.ID}}\t{{.State}}",
];
const DOCKER_VOLUMES: &[&str] = &[
    "volume",
    "ls",
    "--filter",
    "dangling=true",
    "--format",
    "{{.Name}}",
];
const DOCKER_ANONYMOUS_VOLUMES: &[&str] = &[
    "volume",
    "ls",
    "--filter",
    "dangling=true",
    "--filter",
    "label=com.docker.volume.anonymous",
    "--format",
    "{{.Name}}",
];
const PODMAN_VOLUMES: &[&str] = &[
    "volume",
    "ls",
    "--filter",
    "dangling=true",
    "--format",
    "{{.Name}}\t{{.Anonymous}}",
];
const SYSTEM_DF: &[&str] = &["system", "df", "--format", "{{json .}}"];

const NAMED_VOLUME_WARNING: &str = "A volume no container uses can still hold the only copy of a database. Disktop never offers a named volume; remove one yourself if you are sure.";

type Reading<T> = Result<std::result::Result<T, Capability>>;

macro_rules! listing {
    ($reading:expr) => {
        match $reading {
            Ok(listing) => listing,
            Err(capability) => return Ok(Err(capability)),
        }
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    Docker,
    Podman,
}

impl Engine {
    fn adapter(self) -> ManagerAdapterId {
        match self {
            Self::Docker => ManagerAdapterId::Docker,
            Self::Podman => ManagerAdapterId::Podman,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Docker => "Docker",
            Self::Podman => "Podman",
        }
    }

    fn images(self) -> ManagerActionId {
        match self {
            Self::Docker => ManagerActionId::DockerRemoveDanglingImages,
            Self::Podman => ManagerActionId::PodmanRemoveDanglingImages,
        }
    }

    fn containers(self) -> ManagerActionId {
        match self {
            Self::Docker => ManagerActionId::DockerRemoveStoppedContainers,
            Self::Podman => ManagerActionId::PodmanRemoveStoppedContainers,
        }
    }

    fn volumes(self) -> ManagerActionId {
        match self {
            Self::Docker => ManagerActionId::DockerRemoveAnonymousVolumes,
            Self::Podman => ManagerActionId::PodmanRemoveAnonymousVolumes,
        }
    }
}

pub struct ContainerAdapter {
    engine: Engine,
    tools: Arc<dyn ToolPort>,
    cache_before: Mutex<Option<Bytes>>,
}

struct Volumes {
    anonymous: Vec<ManagerItem>,
    named: Vec<String>,
}

impl ContainerAdapter {
    pub fn new(engine: Engine, tools: Arc<dyn ToolPort>) -> Self {
        Self {
            engine,
            tools,
            cache_before: Mutex::default(),
        }
    }

    fn command(&self) -> &'static str {
        self.engine.adapter().as_str()
    }

    fn rows(&self, arguments: &[&str], cancel: &CancelToken) -> Reading<Vec<Vec<String>>> {
        let answer = ask(&*self.tools, self.command(), arguments, cancel)?;
        Ok(if is_available(&answer) {
            Ok(answer
                .stdout
                .split('\n')
                .filter(|line| !line.trim().is_empty())
                .map(|line| line.split('\t').map(Into::into).collect())
                .collect())
        } else {
            Err(answer.capability)
        })
    }

    fn accepted(
        &self,
        action: ManagerActionId,
        items: impl Iterator<Item = ManagerItem>,
        warnings: &mut Vec<Warning>,
    ) -> Vec<ManagerItem> {
        items
            .filter(|item| {
                let accepts = action.spec().item_pattern;
                let accepted = accepts.is_some_and(|accepts| accepts(&item.id));
                if !accepted {
                    let shown: String = sanitize_text(&item.id).chars().take(80).collect();
                    warnings.push(Warning::new(
                        "manager-item-skipped",
                        format!(
                            "{shown} was left out: it is not an id Disktop will hand to {}.",
                            self.command()
                        ),
                    ));
                }
                accepted
            })
            .collect()
    }

    fn images(
        &self,
        warnings: &mut Vec<Warning>,
        cancel: &CancelToken,
    ) -> Reading<Vec<ManagerItem>> {
        let rows = listing!(self.rows(IMAGES, cancel)?);
        let items = rows.iter().map(|row| ManagerItem {
            id: if row[0].starts_with("sha256:") {
                row[0].clone()
            } else {
                format!("sha256:{}", row[0])
            },
            bytes: row.get(1).and_then(|size| parse_printed_size(size, false)),
        });
        Ok(Ok(self.accepted(self.engine.images(), items, warnings)))
    }

    fn containers(
        &self,
        warnings: &mut Vec<Warning>,
        cancel: &CancelToken,
    ) -> Reading<Vec<ManagerItem>> {
        let rows = listing!(self.rows(CONTAINERS, cancel)?);
        let stopped = rows
            .into_iter()
            .filter(|row| matches!(row.get(1).map(String::as_str), Some("exited" | "created")));
        Ok(Ok(self.accepted(
            self.engine.containers(),
            stopped.map(unsized_item),
            warnings,
        )))
    }

    fn volumes(&self, warnings: &mut Vec<Warning>, cancel: &CancelToken) -> Reading<Volumes> {
        let (anonymous, named): (Vec<_>, Vec<_>) = match self.engine {
            Engine::Docker => {
                let all = listing!(self.rows(DOCKER_VOLUMES, cancel)?);
                let marked: HashSet<String> =
                    listing!(self.rows(DOCKER_ANONYMOUS_VOLUMES, cancel)?)
                        .into_iter()
                        .map(|mut row| row.swap_remove(0))
                        .collect();
                all.into_iter().partition(|row| marked.contains(&row[0]))
            }
            Engine::Podman => listing!(self.rows(PODMAN_VOLUMES, cancel)?)
                .into_iter()
                .partition(|row| row.get(1).is_some_and(|marker| marker == "true")),
        };
        Ok(Ok(Volumes {
            anonymous: self.accepted(
                self.engine.volumes(),
                anonymous.into_iter().map(unsized_item),
                warnings,
            ),
            named: named
                .into_iter()
                .map(|mut row| row.swap_remove(0))
                .collect(),
        }))
    }

    fn build_cache(&self, cancel: &CancelToken) -> Result<Option<Bytes>> {
        let rows = self.rows(SYSTEM_DF, cancel)?.unwrap_or_default();
        Ok(rows.iter().find_map(|row| {
            let usage: serde_json::Value = serde_json::from_str(&row[0]).ok()?;
            (usage["Type"] == "Build Cache")
                .then(|| parse_printed_size(usage["Reclaimable"].as_str()?, false))?
        }))
    }

    fn present(
        &self,
        action: ManagerActionId,
        cancel: &CancelToken,
    ) -> Result<Option<BTreeSet<String>>> {
        let ignored = &mut vec![];
        let listed = if action == self.engine.images() {
            self.images(ignored, cancel)?
        } else if action == self.engine.containers() {
            self.containers(ignored, cancel)?
        } else {
            self.volumes(ignored, cancel)?
                .map(|volumes| volumes.anonymous)
        };
        Ok(listed
            .ok()
            .map(|items| items.into_iter().map(|item| item.id).collect()))
    }

    fn explain(&self, capability: Capability) -> Capability {
        if capability.status != CapabilityStatus::PermissionDenied {
            return capability;
        }
        Capability {
            explanation: match self.engine {
                Engine::Docker => "This user may not reach the Docker daemon. Join the docker group or use rootless Docker; Disktop does not escalate Docker.",
                Engine::Podman => "This user may not reach Podman's storage. Use rootless Podman; Disktop does not escalate Podman.",
            }
            .into(),
            ..capability
        }
    }

    fn named_volumes(&self, named: &[String]) -> ManagerProposal {
        let name = self.engine.name();
        ManagerProposal {
            slug: Some(format!("{}.named-volumes", self.command())),
            evidence: vec![
                format!(
                    "{} named volume(s) are not used by any container: {}{}.",
                    named.len(),
                    sanitize_text(&named[..named.len().min(10)].join(", ")),
                    if named.len() > 10 { ", …" } else { "" }
                ),
                NAMED_VOLUME_WARNING.into(),
            ],
            count: ManagerCount::Exact(named.len() as u64),
            preview: ManagerPreview::Listed,
            ..proposal(
                self.engine.volumes(),
                format!("Named {name} volumes no container uses"),
            )
        }
    }
}

fn unsized_item(mut row: Vec<String>) -> ManagerItem {
    ManagerItem {
        id: row.swap_remove(0),
        bytes: None,
    }
}

fn exact(
    action: ManagerActionId,
    title: String,
    items: Vec<ManagerItem>,
    evidence: &str,
) -> ManagerProposal {
    let estimated_bytes = total_bytes(&items).filter(|_| !items.is_empty());
    ManagerProposal {
        evidence: vec![format!("{} {evidence}", items.len())],
        count: ManagerCount::Exact(items.len() as u64),
        estimated_bytes,
        bytes_basis: estimated_bytes.map_or(BytesBasis::Unknown, |_| BytesBasis::ManagerReported),
        preview: ManagerPreview::Listed,
        offered: !items.is_empty(),
        items,
        ..proposal(action, title)
    }
}

impl ManagerAdapter for ContainerAdapter {
    fn id(&self) -> ManagerAdapterId {
        self.engine.adapter()
    }

    fn discover(&self, cancel: &CancelToken) -> Result<ManagerDiscovery> {
        let name = self.engine.name();
        let mut warnings = vec![];
        let images = match self.images(&mut warnings, cancel)? {
            Ok(images) => images,
            Err(capability) => return Ok(unavailable(self.id(), self.explain(capability))),
        };
        let containers = self.containers(&mut warnings, cancel)?;
        let volumes = self.volumes(&mut warnings, cancel)?;
        let mut proposals = vec![exact(
            self.engine.images(),
            format!("{name} images nothing refers to"),
            images,
            "image(s) have no tag and no container refers to them.",
        )];
        if let Ok(containers) = containers {
            proposals.push(exact(
                self.engine.containers(),
                format!("Stopped {name} containers"),
                containers,
                "container(s) have exited or were never started.",
            ));
        }
        if let Ok(Volumes { anonymous, named }) = volumes {
            proposals.push(exact(
                self.engine.volumes(),
                format!("Anonymous {name} volumes no container uses"),
                anonymous,
                "volume(s) were created without a name and no container uses them.",
            ));
            if !named.is_empty() {
                proposals.push(self.named_volumes(&named));
            }
        }
        match self.engine {
            Engine::Docker => {
                let reclaimable = self.build_cache(cancel)?;
                proposals.push(ManagerProposal {
                    evidence: vec![
                        "Docker's own system df figure for build cache it could reclaim.".into(),
                    ],
                    estimated_bytes: reclaimable,
                    bytes_basis: reclaimable
                        .map_or(BytesBasis::Unknown, |_| BytesBasis::ManagerReported),
                    offered: reclaimable.is_some_and(|bytes| bytes > 0),
                    ..proposal(
                        ManagerActionId::DockerPruneBuildCache,
                        "Docker build cache nothing refers to",
                    )
                });
            }
            Engine::Podman => warnings.push(Warning::new(
                "manager-unsupported",
                "Podman keeps build layers as images, so the dangling-image proposal is where its build cache is cleaned.",
            )),
        }
        Ok(discovered(
            self.id(),
            format!("{} answered.", self.command()),
            proposals,
            warnings,
        ))
    }

    fn preview(
        &self,
        action: ManagerActionId,
        _: &ManagerParameters,
        cancel: &CancelToken,
    ) -> Result<ManagerPreviewOutcome> {
        Ok(preview_from(self.discover(cancel)?, action))
    }

    fn preflight(&self, scope: &ManagerScope, cancel: &CancelToken) -> Result<PreflightResult> {
        if scope.action == ManagerActionId::DockerPruneBuildCache {
            let cache = self.build_cache(cancel)?;
            *self
                .cache_before
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = cache;
            return Ok(PreflightResult::default());
        }
        Ok(match self.present(scope.action, cancel)? {
            Some(present) => skip_absent(scope, &present, "It is in use again, or already gone."),
            None => refusal(format!(
                "{} could not be asked what is there now.",
                self.command()
            )),
        })
    }

    fn verify(
        &self,
        scope: &ManagerScope,
        attempted: &BTreeSet<usize>,
        _: &[CommandRun],
    ) -> Result<ManagerVerification> {
        let cancel = CancelToken::new();
        if scope.action != ManagerActionId::DockerPruneBuildCache {
            let present = self.present(scope.action, &cancel)?;
            return Ok(listed_again(
                scope,
                attempted,
                present.as_ref(),
                self.command(),
            ));
        }
        let after = self.build_cache(&cancel)?;
        let earlier = *self
            .cache_before
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Ok(match (earlier, after) {
            (Some(earlier), Some(after)) if after <= earlier => only_check(
                VerificationOutcome::Passed,
                format!("Reclaimable build cache went from {earlier} to {after} bytes."),
            ),
            (Some(earlier), Some(after)) => only_check(
                VerificationOutcome::Failed,
                format!("Reclaimable build cache grew from {earlier} to {after} bytes."),
            ),
            _ => only_check(
                VerificationOutcome::Unavailable,
                "Docker's build cache could not be read on both sides.",
            ),
        })
    }

    fn space_path(&self, _: &ManagerScope) -> Option<String> {
        (self.engine == Engine::Docker).then(|| "/var/lib/docker".into())
    }
}

#[cfg(test)]
mod tests {
    use super::super::support::testing::{FakeTools, ids, outcomes, refused, scope};
    use super::*;
    use disktop_core::ports::managers::VerdictOutcome;

    const IMAGE_LIST: &str =
        "docker image ls --filter dangling=true --no-trunc --format {{.ID}}\t{{.Size}}";
    const CONTAINER_LIST: &str = "docker container ls --all --filter status=exited --filter status=created --no-trunc --format {{.ID}}\t{{.State}}";
    const VOLUME_LIST: &str = "docker volume ls --filter dangling=true --format {{.Name}}";
    const ANONYMOUS_LIST: &str = "docker volume ls --filter dangling=true --filter label=com.docker.volume.anonymous --format {{.Name}}";
    const DF: &str = "docker system df --format {{json .}}";
    const USAGE: &str = r#"{"Active":"18","Reclaimable":"2.912GB (29%)","Size":"9.745GB","TotalCount":"30","Type":"Images"}
{"Active":"0","Reclaimable":"9.456GB","Size":"11.87GB","TotalCount":"182","Type":"Build Cache"}
"#;

    fn id(digit: &str) -> String {
        digit.repeat(64)
    }

    fn docker(changed: &[(&str, &str)]) -> ContainerAdapter {
        let (a, b, c) = (id("a"), id("b"), id("c"));
        let images = format!("sha256:{a}\t1.2GB\n{b}\t300MB\n");
        let containers = format!("{a}\texited\n{b}\tcreated\n");
        let volumes = format!("{a}\npostgres-data\n{c}\n");
        let mut answers = vec![
            (IMAGE_LIST, images.as_str()),
            (CONTAINER_LIST, &containers),
            (VOLUME_LIST, &volumes),
            (ANONYMOUS_LIST, &a),
            (DF, USAGE),
        ];
        answers.extend(changed);
        ContainerAdapter::new(Engine::Docker, FakeTools::table(&answers))
    }

    fn discover(adapter: &ContainerAdapter) -> ManagerDiscovery {
        adapter.discover(&CancelToken::new()).unwrap()
    }

    fn by_action(discovery: &ManagerDiscovery, action: ManagerActionId) -> &ManagerProposal {
        discovery
            .proposals
            .iter()
            .find(|proposal| proposal.action == action && proposal.slug.is_none())
            .unwrap()
    }

    #[test]
    fn dangling_images_carry_their_full_id_and_reported_size() {
        let discovery = discover(&docker(&[]));
        let images = by_action(&discovery, ManagerActionId::DockerRemoveDanglingImages);
        let items: Vec<_> = images
            .items
            .iter()
            .map(|item| (item.id.clone(), item.bytes))
            .collect();
        assert_eq!(
            items,
            [
                (format!("sha256:{}", id("a")), Some(1_200_000_000)),
                (format!("sha256:{}", id("b")), Some(300_000_000)),
            ]
        );
        assert_eq!(images.bytes_basis, BytesBasis::ManagerReported);
        assert!(images.offered);
        let cache = by_action(&discovery, ManagerActionId::DockerPruneBuildCache);
        assert_eq!(cache.estimated_bytes, Some(9_456_000_000));
        assert_eq!(cache.count, ManagerCount::Unknown);
        assert!(cache.offered);
    }

    #[test]
    fn only_a_volume_docker_marks_anonymous_is_ever_selectable() {
        let discovery = discover(&docker(&[]));
        let anonymous = by_action(&discovery, ManagerActionId::DockerRemoveAnonymousVolumes);
        assert_eq!(ids(anonymous), [id("a")]);
        assert!(anonymous.offered);
        let named = discovery
            .proposals
            .iter()
            .find(|proposal| proposal.slug.as_deref() == Some("docker.named-volumes"))
            .unwrap();
        assert!(!named.offered);
        assert!(named.items.is_empty());
        assert_eq!(named.count, ManagerCount::Exact(2));
        assert_eq!(
            named.evidence[0],
            format!(
                "2 named volume(s) are not used by any container: postgres-data, {}.",
                id("c")
            )
        );
        assert!(named.evidence[1].contains("only copy"));
    }

    #[test]
    fn an_id_docker_would_not_print_is_left_out_and_said_so() {
        let list = format!("--all\texited\n{}\texited\n", id("a"));
        let discovery = discover(&docker(&[(CONTAINER_LIST, &list)]));
        let containers = by_action(&discovery, ManagerActionId::DockerRemoveStoppedContainers);
        assert_eq!(ids(containers), [id("a")]);
        assert_eq!(discovery.warnings[0].code, "manager-item-skipped");
    }

    #[test]
    fn a_refused_socket_names_the_fix_and_an_absent_engine_is_missing() {
        let denied = Arc::new(FakeTools::new(|_, _| {
            Some(refused(CapabilityStatus::PermissionDenied, ""))
        }));
        for (engine, fix) in [
            (Engine::Docker, "docker group"),
            (Engine::Podman, "rootless"),
        ] {
            let discovery = discover(&ContainerAdapter::new(engine, denied.clone()));
            assert_eq!(
                discovery.capability.status,
                CapabilityStatus::PermissionDenied
            );
            assert!(discovery.capability.explanation.contains(fix));
            assert!(discovery.proposals.is_empty());
        }
        let absent = ContainerAdapter::new(Engine::Podman, FakeTools::table(&[]));
        assert_eq!(
            discover(&absent).capability.status,
            CapabilityStatus::MissingTool
        );
    }

    #[test]
    fn podman_marks_anonymous_volumes_itself_and_has_no_build_cache() {
        let volumes = format!("{}\ttrue\nmydata\tfalse\n", id("a"));
        let images = IMAGE_LIST.replace("docker", "podman");
        let containers = CONTAINER_LIST.replace("docker", "podman");
        let podman = ContainerAdapter::new(
            Engine::Podman,
            FakeTools::table(&[
                (&images, ""),
                (&containers, ""),
                (
                    "podman volume ls --filter dangling=true --format {{.Name}}\t{{.Anonymous}}",
                    &volumes,
                ),
            ]),
        );
        let discovery = discover(&podman);
        let anonymous = by_action(&discovery, ManagerActionId::PodmanRemoveAnonymousVolumes);
        assert_eq!(ids(anonymous), [id("a")]);
        let images = by_action(&discovery, ManagerActionId::PodmanRemoveDanglingImages);
        assert_eq!(images.estimated_bytes, None);
        assert_eq!(discovery.proposals.len(), 4);
        assert_eq!(discovery.warnings[0].code, "manager-unsupported");
    }

    #[test]
    fn a_container_running_again_is_skipped_and_an_unlisted_engine_refuses() {
        let (a, b) = (id("a"), id("b"));
        let reviewed = scope(ManagerActionId::DockerRemoveStoppedContainers, &[&a, &b]);
        let list = format!("{b}\tcreated\n");
        let preflight = docker(&[(CONTAINER_LIST, &list)])
            .preflight(&reviewed, &CancelToken::new())
            .unwrap();
        assert!(preflight.skipped.keys().eq(&[0]));
        let absent = ContainerAdapter::new(Engine::Docker, FakeTools::table(&[]));
        let preflight = absent.preflight(&reviewed, &CancelToken::new()).unwrap();
        assert!(preflight.refusal.unwrap().contains("could not be asked"));
    }

    #[test]
    fn an_image_still_listed_after_its_removal_is_a_failure() {
        let (a, b) = (format!("sha256:{}", id("a")), format!("sha256:{}", id("b")));
        let list = format!("{b}\t300MB\n");
        let verification = docker(&[(IMAGE_LIST, &list)])
            .verify(
                &scope(ManagerActionId::DockerRemoveDanglingImages, &[&a, &b]),
                &BTreeSet::from([0, 1]),
                &[],
            )
            .unwrap();
        assert_eq!(
            outcomes(&verification),
            [VerdictOutcome::Completed, VerdictOutcome::Failed]
        );
    }

    #[test]
    fn a_build_cache_prune_is_verified_by_dockers_own_figure() {
        let prune = scope(ManagerActionId::DockerPruneBuildCache, &[]);
        let docker = docker(&[]);
        let unread = docker.verify(&prune, &BTreeSet::new(), &[]).unwrap();
        assert_eq!(unread.checks[0].outcome, VerificationOutcome::Unavailable);
        docker.preflight(&prune, &CancelToken::new()).unwrap();
        let read = docker.verify(&prune, &BTreeSet::new(), &[]).unwrap();
        assert_eq!(read.checks[0].outcome, VerificationOutcome::Passed);
    }
}
