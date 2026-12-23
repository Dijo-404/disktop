use disktop_app::footprint::FootprintRequest;

use super::tasks::{TaskKind, nothing_to_recover};
use super::{Controller, HISTORY_PAGE, MAX_RECORDS};
use crate::state::{TABS, Tone, disk_rows};
use crate::text::group_digits;

impl Controller {
    pub(super) fn refresh_inventory(&mut self, announce: bool) {
        self.run(TaskKind::Inventory, None, nothing_to_recover, move |task| {
            let view = task.services.inventory(&task.cancel)?;
            task.update(move |controller| {
                let last = disk_rows(&view).len().saturating_sub(1);
                let disks = &mut controller.state.disks;
                disks.selected = disks.selected.min(last);
                let complete = view.complete;
                disks.view = view;
                if announce && complete {
                    controller.state.notify("Filesystems read again.", Tone::Ok);
                } else if announce {
                    controller.state.notify(
                        "Filesystems read again; some readings could not be taken.",
                        Tone::Warn,
                    );
                }
            });
            Ok(())
        });
    }

    pub(super) fn discover(&mut self) {
        let findings = &mut self.state.findings;
        findings.failure = None;
        findings.show_providers = false;
        let busy = self.busy(
            "Looking for what can be cleaned",
            Some("every detector, then one measuring pass".into()),
            true,
        );
        let failed = |controller: &mut Controller, message: &str| {
            controller.state.findings.failure = Some(message.into());
        };
        self.run(TaskKind::Findings, busy, failed, |task| {
            let request = FootprintRequest {
                categories: None,
                measure_sizes: true,
            };
            let summary = task.services.discover(&request, &task.cancel)?;
            let loaded_at = task.services.now();
            task.update(move |controller| {
                let findings = &mut controller.state.findings;
                findings.summary = Some(summary);
                findings.loaded_at = Some(loaded_at);
                findings.selected = [0; TABS.len()];
                findings.selected_provider = 0;
                findings.checked.clear();
                findings.failure = None;
            });
            Ok(())
        });
    }

    pub(super) fn load_history(&mut self, more: bool) {
        let history = &self.state.history;
        let cursor = history.next_cursor.clone().filter(|_| more);
        let failed = |controller: &mut Controller, message: &str| {
            let history = &mut controller.state.history;
            history.loaded = !history.records.is_empty();
            history.failure = Some(message.into());
        };
        self.run(TaskKind::History, None, failed, move |task| {
            let services = &task.services;
            let page = services.history(cursor.as_deref(), HISTORY_PAGE, &task.cancel)?;
            task.update(move |controller| {
                let history = &mut controller.state.history;
                if !more {
                    history.records.clear();
                    history.selected = 0;
                }
                history.records.extend(page.records);
                history.reconciled = history.reconciled.saturating_add(page.reconciled);
                history.next_cursor = page.next_cursor;
                history.loaded = true;
                history.failure = None;
            });
            Ok(())
        });
    }

    pub(super) fn more_history(&mut self) {
        let history = &self.state.history;
        if history.next_cursor.is_none() || self.tasks.has(TaskKind::History) {
            return;
        }
        if history.records.len() >= MAX_RECORDS {
            let text = format!(
                "Showing the newest {} actions; 'disktop history --json' pages through them all.",
                group_digits(MAX_RECORDS as u64)
            );
            self.state.notify(text, Tone::Info);
        } else {
            self.load_history(true);
        }
    }
}
