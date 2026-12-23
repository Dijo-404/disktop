pub mod containers;
pub mod execute;
pub mod flatpak;
pub mod journald;
pub mod kernels;
pub mod package_cache;
pub mod snap;
pub mod support;
pub mod tmpfiles;

use std::sync::{Arc, Mutex, PoisonError};

use disktop_core::domain::managers::{ManagerActionId, ManagerAdapterId, ManagerParameters};
use disktop_core::domain::models::{Capability, CapabilityStatus, Warning};
use disktop_core::domain::paths::sanitize_text;
use disktop_core::ports::managers::{
    ManagerAdapter, ManagerDiscovery, ManagerInventoryPort, ManagerPreviewOutcome,
};
use disktop_core::{CancelToken, Error, Result};

pub struct ManagerInventory {
    adapters: Vec<Arc<dyn ManagerAdapter>>,
    latest: Mutex<Option<(CancelToken, Vec<ManagerDiscovery>)>>,
}

impl ManagerInventory {
    pub fn new(adapters: Vec<Arc<dyn ManagerAdapter>>) -> Self {
        Self {
            adapters,
            latest: Mutex::default(),
        }
    }
}

impl ManagerInventoryPort for ManagerInventory {
    fn discover(&self, cancel: &CancelToken) -> Result<Vec<ManagerDiscovery>> {
        let latest = || self.latest.lock().unwrap_or_else(PoisonError::into_inner);
        support::check(cancel)?;
        if let Some((task, reading)) = &*latest()
            && task.is_same(cancel)
        {
            return Ok(reading.clone());
        }
        let reading = std::thread::scope(|scope| {
            let running: Vec<_> = self
                .adapters
                .iter()
                .map(|adapter| (adapter.id(), scope.spawn(|| adapter.discover(cancel))))
                .collect();
            running
                .into_iter()
                .map(|(id, thread)| {
                    let answer = thread
                        .join()
                        .unwrap_or_else(|_| Err(Error::Internal("its reader stopped".into())));
                    match answer {
                        Err(Error::Cancelled) => Err(Error::Cancelled),
                        Err(error) => Ok(unreadable(id, &error)),
                        Ok(discovery) => Ok(discovery),
                    }
                })
                .collect::<Result<Vec<_>>>()
        })?;
        *latest() = Some((cancel.clone(), reading.clone()));
        Ok(reading)
    }

    fn preview(
        &self,
        action: ManagerActionId,
        parameters: &ManagerParameters,
        cancel: &CancelToken,
    ) -> Result<ManagerPreviewOutcome> {
        support::check(cancel)?;
        match self
            .adapters
            .iter()
            .find(|adapter| adapter.id() == action.spec().adapter)
        {
            Some(adapter) => adapter.preview(action, parameters, cancel),
            None => Ok(ManagerPreviewOutcome::Refused {
                message: format!(
                    "Disktop has no adapter for {} on this machine.",
                    action.as_str()
                ),
                capability: None,
            }),
        }
    }
}

fn unreadable(adapter: ManagerAdapterId, error: &Error) -> ManagerDiscovery {
    let explanation = format!(
        "{} could not be read: {}",
        adapter.as_str(),
        sanitize_text(&error.to_string())
    );
    let denied = matches!(
        error,
        Error::CapabilityUnavailable(capability)
            if capability.status == CapabilityStatus::PermissionDenied
    );
    let (status, warnings) = if denied {
        (CapabilityStatus::PermissionDenied, vec![])
    } else {
        (
            CapabilityStatus::MissingTool,
            vec![Warning::new("manager-failed", explanation.clone())],
        )
    };
    ManagerDiscovery {
        warnings,
        ..support::unavailable(
            adapter,
            Capability {
                status,
                explanation,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::support::testing::{FakePaths, FakeTools, answered};
    use super::*;
    use std::collections::BTreeSet;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn one_task_shares_a_reading_and_a_new_task_reads_live_state() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        let tools = Arc::new(FakeTools::new(move |command, cancel| {
            seen.lock().unwrap().push(cancel.clone());
            Some(answered(if command.starts_with("journalctl") {
                "Archived and active journals take up 1.0G in the file system.\n"
            } else {
                ""
            }))
        }));
        let paths = Arc::new(FakePaths::default());
        let installed: support::Installed = Arc::new(|_| true);
        let mut adapters: Vec<Arc<dyn ManagerAdapter>> = vec![
            Arc::new(journald::JournaldAdapter::new(tools.clone(), 1)),
            Arc::new(snap::SnapAdapter::new(tools.clone(), paths.clone())),
            Arc::new(flatpak::FlatpakAdapter::new(tools.clone(), "/home/example")),
            Arc::new(containers::ContainerAdapter::new(
                containers::Engine::Docker,
                tools.clone(),
            )),
            Arc::new(tmpfiles::TmpfilesAdapter::new(
                tools.clone(),
                installed.clone(),
            )),
            Arc::new(kernels::KernelAdapter::new(kernels::KernelPorts {
                tools: tools.clone(),
                running_release: Arc::new(|| "current".into()),
                installed: installed.clone(),
                kernel_releases: Arc::new(|| Ok(BTreeSet::new())),
            })),
        ];
        adapters.extend(package_cache::create_package_cache_adapters(
            tools.clone(),
            paths,
            installed,
        ));
        let inventory = ManagerInventory::new(adapters);
        let count = || calls.lock().unwrap().len();

        let first = CancelToken::new();
        inventory.discover(&first).unwrap();
        let before = count();
        assert!(before >= 10);
        assert!(
            calls
                .lock()
                .unwrap()
                .iter()
                .all(|used| used.is_same(&first))
        );
        inventory.discover(&first).unwrap();
        assert_eq!(count(), before);
        let next = CancelToken::new();
        inventory.discover(&next).unwrap();
        assert_eq!(count(), 2 * before);
        assert!(
            calls.lock().unwrap()[before..]
                .iter()
                .all(|used| used.is_same(&next))
        );
    }

    #[test]
    fn cancellation_stops_the_remaining_queries() {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let tools = Arc::new(FakeTools::new(move |_, cancel| {
            seen.fetch_add(1, Ordering::SeqCst);
            cancel.cancel();
            Some(answered(""))
        }));
        let docker: Arc<dyn ManagerAdapter> = Arc::new(containers::ContainerAdapter::new(
            containers::Engine::Docker,
            tools,
        ));
        let cancel = CancelToken::new();
        let action = ManagerActionId::DockerRemoveDanglingImages;
        let parameters = ManagerParameters::new();
        assert_eq!(
            docker.preview(action, &parameters, &cancel),
            Err(Error::Cancelled)
        );
        assert_eq!(docker.discover(&cancel), Err(Error::Cancelled));
        assert_eq!(
            ManagerInventory::new(vec![docker]).discover(&cancel),
            Err(Error::Cancelled)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_failed_adapter_is_reported_beside_the_others_and_a_denied_one_as_denied() {
        let tools = Arc::new(FakeTools::new(|command, _| match command {
            "flatpak list --user --columns=ref" => Some(support::testing::refused(
                CapabilityStatus::PermissionDenied,
                "",
            )),
            _ => None,
        }));
        let flatpak = Arc::new(flatpak::FlatpakAdapter::new(tools, "/home/example"));
        let inventory = ManagerInventory::new(vec![flatpak]);
        let discovery = inventory.discover(&CancelToken::new()).unwrap().remove(0);
        assert_eq!(
            discovery.capability.status,
            CapabilityStatus::PermissionDenied
        );
        assert!(discovery.warnings.is_empty());

        let failed = unreadable(ManagerAdapterId::Dnf, &Error::Internal("too many".into()));
        assert_eq!(failed.capability.status, CapabilityStatus::MissingTool);
        assert_eq!(
            failed.warnings,
            [Warning::new(
                "manager-failed",
                "dnf could not be read: too many"
            )]
        );
    }

    #[test]
    fn an_action_without_an_adapter_is_refused_by_name() {
        let outcome = ManagerInventory::new(vec![])
            .preview(
                ManagerActionId::AptClean,
                &ManagerParameters::new(),
                &CancelToken::new(),
            )
            .unwrap();
        assert_eq!(
            outcome,
            ManagerPreviewOutcome::Refused {
                message: "Disktop has no adapter for apt.clean on this machine.".into(),
                capability: None,
            }
        );
    }
}
