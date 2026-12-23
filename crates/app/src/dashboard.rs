use std::sync::Arc;

use disktop_core::Result;
use disktop_core::domain::models::{
    Alert, Capability, CapabilityStatus, Filesystem, StorageDevice, StorageVolume, UnmountedVolume,
    Warning,
};
use disktop_core::domain::sizes::Units;
use disktop_core::ports::inventory::InventoryPort;

use crate::alerts::{AlertFormat, AlertThresholds, evaluate_alerts};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DashboardSettings {
    pub thresholds: AlertThresholds,
    pub units: Units,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DashboardView {
    pub capability: Capability,
    pub filesystems: Vec<Filesystem>,
    pub alerts: Vec<Alert>,
    pub warnings: Vec<Warning>,
    pub complete: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct InventoryView {
    pub capability: Capability,
    pub devices: Vec<StorageDevice>,
    pub volumes: Vec<StorageVolume>,
    pub unmounted: Vec<UnmountedVolume>,
    pub filesystems: Vec<Filesystem>,
    pub alerts: Vec<Alert>,
    pub warnings: Vec<Warning>,
    pub complete: bool,
}

pub struct DashboardService {
    inventory: Arc<dyn InventoryPort>,
    settings: DashboardSettings,
    startup_warnings: Vec<Warning>,
}

impl DashboardService {
    pub fn new(
        inventory: Arc<dyn InventoryPort>,
        settings: DashboardSettings,
        startup_warnings: Vec<Warning>,
    ) -> Self {
        Self {
            inventory,
            settings,
            startup_warnings,
        }
    }

    pub fn dashboard(&self) -> Result<DashboardView> {
        let view = self.inventory()?;
        Ok(DashboardView {
            capability: view.capability,
            filesystems: view.filesystems,
            alerts: view.alerts,
            warnings: view.warnings,
            complete: view.complete,
        })
    }

    pub fn inventory(&self) -> Result<InventoryView> {
        let mut found = self.inventory.list();
        let format = AlertFormat {
            units: self.settings.units,
        };
        let alerts = evaluate_alerts(&found.filesystems, self.settings.thresholds, format);
        found.filesystems.sort_by_cached_key(|filesystem| {
            let point = filesystem.mounts.first().map(|mount| mount.display());
            let point = point.unwrap_or_default();
            (point.to_lowercase(), point)
        });
        let mut warnings = self.startup_warnings.clone();
        warnings.extend(found.warnings);
        Ok(InventoryView {
            complete: found.capability.status == CapabilityStatus::Available && warnings.is_empty(),
            capability: found.capability,
            devices: found.devices,
            volumes: found.volumes,
            unmounted: found.unmounted,
            filesystems: found.filesystems,
            alerts,
            warnings,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use disktop_core::domain::models::RawPath;
    use disktop_core::ports::inventory::InventoryResult;

    struct Fixed(InventoryResult);

    impl InventoryPort for Fixed {
        fn list(&self) -> InventoryResult {
            self.0.clone()
        }

        fn mount_options_for(&self, _path: &RawPath) -> Option<Vec<String>> {
            None
        }
    }

    fn view(status: CapabilityStatus, startup: Vec<Warning>, own: Vec<Warning>) -> InventoryView {
        let filesystem = |at: &str, free| Filesystem {
            id: at.into(),
            mounts: vec![RawPath::from_utf8(at)],
            total_bytes: 100,
            free_bytes: free,
            available_bytes: free,
            ..Filesystem::default()
        };
        let inventory = Fixed(InventoryResult {
            devices: vec![],
            volumes: vec![],
            filesystems: vec![
                filesystem("/srv", 50),
                filesystem("/Data", 1),
                filesystem("/", 50),
                Filesystem::default(),
            ],
            mount_points: vec![],
            unmounted: vec![],
            warnings: own,
            capability: Capability {
                status,
                explanation: "lsblk answered.".into(),
            },
        });
        let settings = DashboardSettings {
            thresholds: AlertThresholds {
                space_percent: 90.0,
                inode_percent: 90.0,
            },
            units: Units::Iec,
        };
        let service = DashboardService::new(Arc::new(inventory), settings, startup);
        let view = service.inventory().unwrap();
        let dashboard = service.dashboard().unwrap();
        assert_eq!(dashboard.filesystems, view.filesystems);
        assert_eq!(dashboard.complete, view.complete);
        view
    }

    #[test]
    fn filesystems_are_ordered_by_mount_point_with_their_alerts() {
        let view = view(CapabilityStatus::Available, vec![], vec![]);
        let ids: Vec<_> = view.filesystems.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, ["", "/", "/Data", "/srv"]);
        assert_eq!(view.alerts.len(), 1);
        assert_eq!(view.alerts[0].filesystem_id, "/Data");
        assert!(view.complete);
    }

    #[test]
    fn a_warning_or_a_missing_capability_makes_the_answer_incomplete() {
        let warning = |code| vec![Warning::new(code, "Something was not read.")];
        let both = view(
            CapabilityStatus::Available,
            warning("config"),
            warning("lsblk"),
        );
        let codes: Vec<_> = both.warnings.iter().map(|w| w.code.as_str()).collect();
        assert_eq!(codes, ["config", "lsblk"]);
        assert!(!both.complete);
        assert!(!view(CapabilityStatus::MissingTool, vec![], vec![]).complete);
    }
}
