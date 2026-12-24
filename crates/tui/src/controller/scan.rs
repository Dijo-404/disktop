use disktop_app::scan::{
    ScanOutcome, ScanOverrides, ScanProgress, ScanSummary, unreadable_entries,
};
use disktop_app::snapshots::RecordedScope;
use disktop_core::CancelToken;
use disktop_core::domain::models::{CapabilityStatus, VolumeState};
use disktop_core::domain::paths::{RawPath, is_within};
use disktop_core::domain::time::Timestamp;

use super::Controller;
use super::access::Request;
use super::tasks::TaskKind;
use crate::services::everything;
use crate::state::{Dialog, DiskRow, Picker, ScanRun, ScanScope, Tab, Tone};
use crate::text::group_digits;
use crate::views::plural;

impl Controller {
    pub(super) fn pick_scan(&mut self) {
        let directory = match self.state.tab {
            Tab::Disks => self.state.selected_disk().and_then(DiskRow::mount).cloned(),
            Tab::Explore => self.place(),
            _ => return,
        };
        self.offer_scan(directory.as_ref(), &ScanScope::Everything, None);
    }

    pub(super) fn offer_scan(
        &mut self,
        directory: Option<&RawPath>,
        current: &ScanScope,
        message: Option<&str>,
    ) {
        let filesystems = &self.state.disks.view.filesystems;
        let mut picker = Picker::scan(filesystems, self.services.home(), directory, current);
        picker.message = message.map(Into::into);
        self.state.dialog = Some(Dialog::Picker(picker));
    }

    pub(super) fn request_scan(&mut self, scope: ScanScope) {
        let roots = match scope {
            ScanScope::Everything => {
                let mut roots = everything(&self.state.disks.view.filesystems).roots;
                if roots.is_empty() {
                    roots.push(RawPath::from_utf8("/"));
                }
                roots
            }
            ScanScope::Home => vec![self.services.home().clone()],
            ScanScope::Directory(path) => vec![path],
            ScanScope::Again(roots) => roots,
        };
        if self.services.defaults().ask_administrator {
            self.request_access(Request::Scan(roots));
        } else {
            self.state.dialog = None;
            self.start_scan(roots, false);
        }
    }

    pub(super) fn scan_again(&mut self) {
        if self.state.explore.scan.is_some() {
            self.state.notify(
                "A scan is already running. Press Esc to stop it.",
                Tone::Info,
            );
            return;
        }
        match &self.state.explore.snapshot {
            Some(snapshot) => {
                let roots = snapshot.scope.roots.clone();
                self.request_scan(ScanScope::Again(roots));
            }
            None => self.pick_scan(),
        }
    }

    pub(super) fn include_protected(&mut self) {
        let explore = &self.state.explore;
        let Some(snapshot) = explore
            .snapshot
            .as_ref()
            .filter(|_| self.state.tab == Tab::Explore && explore.scan.is_none())
        else {
            return;
        };
        let unread = snapshot.completeness.inaccessible_directories;
        if snapshot.scope.administrator && unread > 0 {
            let text = format!(
                "This scan already had administrator access; {} still could not be read.",
                directories(unread)
            );
            self.state.notify(text, Tone::Info);
        } else if unread == 0 {
            self.state.notify(
                "No directory refused this scan, so administrator access would add nothing.",
                Tone::Info,
            );
        } else {
            let roots = snapshot.scope.roots.clone();
            self.request_access(Request::Scan(roots));
        }
    }

    pub(super) fn start_scan(&mut self, roots: Vec<RawPath>, administrator: bool) {
        let started_at = self.services.now();
        self.state.switch_tab(Tab::Explore);
        self.state.explore.scan = Some(ScanRun {
            roots: roots.clone(),
            administrator,
            entries: 0,
            bytes: 0,
            inaccessible: 0,
            current: None,
            started_at,
        });
        let detail = roots
            .iter()
            .map(RawPath::display)
            .collect::<Vec<_>>()
            .join(", ");
        let busy = self.busy("Scanning", Some(detail), true);
        self.run(TaskKind::Scan, busy, scan_failed, move |task| {
            let mut on_progress = |progress: ScanProgress| {
                task.update(move |controller| {
                    if let Some(scan) = &mut controller.state.explore.scan {
                        scan.entries = progress.scanned_entries;
                        scan.bytes = progress.processed_bytes;
                        scan.inaccessible = progress.inaccessible_directories;
                        if let Some(path) = progress.current_path {
                            scan.current = Some(path.display());
                        }
                    }
                });
            };
            let services = &task.services;
            let mut scan = |admin| {
                let overrides = ScanOverrides {
                    admin,
                    ..ScanOverrides::default()
                };
                services.scan(&roots, &overrides, &mut on_progress, &task.cancel)
            };
            let mut outcome = scan(administrator)?;
            if let ScanOutcome::Unavailable(capability) = &outcome
                && administrator
                && matches!(
                    capability.status,
                    CapabilityStatus::PermissionDenied | CapabilityStatus::MissingTool
                )
            {
                let reason = capability.explanation.clone();
                task.update(move |controller| {
                    if let Some(scan) = &mut controller.state.explore.scan {
                        scan.administrator = false;
                    }
                    controller.say_without_access(&reason);
                });
                outcome = scan(false)?;
            }
            let summary = match outcome {
                ScanOutcome::Scanned(summary) => summary,
                ScanOutcome::Unavailable(capability) => {
                    task.report(move |controller, current| {
                        if current {
                            controller.state.explore.scan = None;
                            if controller.state.dialog.is_some() {
                                controller
                                    .state
                                    .notify(capability.explanation, Tone::Danger);
                            } else {
                                controller.state.dialog = Some(Dialog::Unavailable {
                                    title: "Cannot scan".into(),
                                    capability,
                                });
                            }
                        }
                    });
                    return Ok(());
                }
            };
            let excludes = services
                .defaults()
                .excludes
                .iter()
                .filter(|exclude| {
                    !roots
                        .iter()
                        .any(|root| is_within(exclude.bytes(), root.bytes()))
                })
                .cloned()
                .collect();
            services.record(&summary, &RecordedScope { excludes }, &CancelToken::new())?;
            services.prune(&services.defaults().retention)?;
            let finished_at = services.now();
            task.report(move |controller, current| {
                if current {
                    controller.scan_finished(&summary, started_at, finished_at);
                    let kept = controller.place().filter(|path| {
                        summary
                            .roots
                            .iter()
                            .any(|root| is_within(root.bytes(), path.bytes()))
                    });
                    controller.open_explore(kept.or(summary.roots.first().cloned()), false);
                }
            });
            Ok(())
        });
    }

    fn scan_finished(
        &mut self,
        summary: &ScanSummary,
        started_at: Timestamp,
        finished_at: Timestamp,
    ) {
        self.state.explore.scan = None;
        let completeness = &summary.completeness;
        let entries = group_digits(completeness.scanned_entries);
        let seconds = (finished_at.millis() - started_at.millis()).max(0) / 1000;
        let unread = completeness.inaccessible_directories;
        let cancelled = completeness
            .warnings
            .iter()
            .any(|warning| warning.code == "cancelled");
        let (text, tone) = if completeness.complete {
            (
                format!("Scanned {entries} entries in {seconds}s."),
                Tone::Ok,
            )
        } else if cancelled {
            let text = format!(
                "Scan stopped after {entries} entries; what it read is shown and marked incomplete."
            );
            (text, Tone::Warn)
        } else if unread > 0 && !summary.administrator {
            let text = format!(
                "{} left out. Press A to include protected directories.",
                directories(unread)
            );
            (text, Tone::Warn)
        } else {
            let gap = unreadable_entries(completeness, &summary.roots)
                .filter(|_| unread == 0)
                .or_else(|| {
                    completeness
                        .warnings
                        .first()
                        .map(|warning| warning.message.clone())
                })
                .unwrap_or_else(|| "some directories could not be read".into());
            let gap = gap.trim_end_matches('.');
            (format!("Scanned with gaps: {gap}."), Tone::Warn)
        };
        self.state.notify(text, tone);
    }

    pub(super) fn explain_unmounted(&mut self) {
        let Some(DiskRow::Volume(volume)) = self.state.selected_disk() else {
            return;
        };
        let device = &volume.device_path;
        let text = match volume.state {
            VolumeState::Swap => {
                format!("{device} is swap storage; it has no directory tree to scan.")
            }
            VolumeState::InUse => format!(
                "{device} is used by another storage layer; it has no directory tree to scan."
            ),
            VolumeState::Unknown => format!(
                "{device} has no readable filesystem signature. Its contents are unknown; Disktop cannot mount or scan it."
            ),
            state => {
                let action = if state == VolumeState::Locked {
                    "Unlock and mount"
                } else {
                    "Mount"
                };
                format!(
                    "{device} is not mounted, so there is nothing to scan yet. {action} it, then press r."
                )
            }
        };
        self.state.notify(text, Tone::Info);
    }
}

fn directories(count: u64) -> String {
    plural(count, "directory", "directories")
}

fn scan_failed(controller: &mut Controller, _: &str) {
    controller.state.explore.scan = None;
}
