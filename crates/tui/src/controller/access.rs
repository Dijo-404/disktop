use std::hint::black_box;
use std::mem;

use disktop_core::domain::actions::ActionPermission;
use disktop_core::domain::paths::RawPath;
use disktop_core::ports::admin::{AdminAccess, AdminVerdict, Secret};

use super::Controller;
use super::tasks::TaskKind;
use crate::keys::Intent;
use crate::state::{Dialog, PasswordPopup, PasswordPurpose, Review, Tone, TypeYes, said_yes};
use crate::views::dialogs::change_summary;
use crate::views::plural;

pub(super) enum Request {
    Scan(Vec<RawPath>),
    Change(Change),
}

pub(super) enum Change {
    Apply(Review),
    Undo { journal_id: String, items: u64 },
}

#[derive(Default)]
pub(super) struct Access {
    secret: Secret,
    request: Option<Request>,
    said_unavailable: bool,
}

impl Controller {
    pub(super) fn request_access(&mut self, request: Request) {
        let change = matches!(request, Request::Change(_));
        if change && self.tasks.acting() {
            self.state.notify(BUSY, Tone::Warn);
            return;
        }
        self.tasks.cancel(TaskKind::Plan);
        self.state.dialog = None;
        self.state.show_help = false;
        self.forget_password();
        self.access.request = Some(request);
        let busy = self.busy("Checking administrator access", None, true);
        self.run(TaskKind::Access, busy, forget_request, move |task| {
            let admin = task.services.admin();
            let access = if change {
                admin.confirm_access(&task.cancel)
            } else {
                admin.access(&task.cancel)
            };
            task.update(move |controller| controller.access_known(access));
            Ok(())
        });
    }

    fn access_known(&mut self, access: AdminAccess) {
        match (self.access.request.take(), access) {
            (Some(Request::Scan(roots)), AdminAccess::Ready) => self.start_scan(roots, true),
            (Some(Request::Scan(roots)), AdminAccess::Unavailable(reason)) => {
                self.scan_without_access(roots, &reason);
            }
            (Some(Request::Scan(roots)), AdminAccess::NeedsPassword) => {
                let popup = PasswordPopup::new(PasswordPurpose::Scan);
                self.ask(Request::Scan(roots), Dialog::Password(popup));
            }
            (Some(Request::Change(change)), access) => {
                let summary = summary(&change, self);
                let dialog = match access {
                    AdminAccess::NeedsPassword => {
                        Dialog::Password(PasswordPopup::new(PasswordPurpose::Change { summary }))
                    }
                    AdminAccess::Ready => type_yes(summary, NO_PASSWORD.into()),
                    AdminAccess::Unavailable(reason) => type_yes(summary, reason),
                };
                self.ask(Request::Change(change), dialog);
            }
            (None, _) => {}
        }
    }

    fn ask(&mut self, request: Request, dialog: Dialog) {
        if self.tasks.acting() {
            self.state.notify(BUSY, Tone::Warn);
        } else if self.state.dialog.is_some() {
            self.state.notify(
                "Close this first, then start again to enter your password.",
                Tone::Warn,
            );
        } else {
            self.state.show_help = false;
            self.access.request = Some(request);
            self.state.dialog = Some(dialog);
        }
    }

    fn scan_without_access(&mut self, roots: Vec<RawPath>, reason: &str) {
        self.start_scan(roots, false);
        self.say_without_access(reason);
    }

    pub(super) fn say_without_access(&mut self, reason: &str) {
        if !mem::replace(&mut self.access.said_unavailable, true) {
            let text = format!("Scanning without administrator access. {reason}");
            self.state.notify(text, Tone::Info);
        }
    }

    pub(super) fn password_intent(&mut self, intent: Intent) {
        if matches!(intent, Intent::Cancel | Intent::Interrupt) {
            self.refuse_access();
            return;
        }
        let settled = self.dialog_settled();
        let Some(Dialog::Password(popup)) = &mut self.state.dialog else {
            return;
        };
        if popup.checking {
            return;
        }
        let secret = &mut self.access.secret;
        match intent {
            Intent::Type(character) => {
                secret.push(character);
                popup.message = None;
            }
            Intent::Backspace => secret.pop(),
            Intent::ClearInput => secret.clear(),
            Intent::Submit if settled && !secret.is_empty() => {
                popup.checking = true;
                popup.message = None;
                popup.characters = 0;
                self.check_password();
                return;
            }
            _ => return,
        }
        popup.characters = secret.char_count();
    }

    fn check_password(&mut self) {
        let secret = mem::take(&mut self.access.secret);
        let request = self.access.request.as_ref();
        let change = matches!(request, Some(Request::Change(_)));
        let ticket = matches!(request, Some(Request::Change(Change::Apply(review)))
            if review.plans.iter().any(|plan| plan.permission == ActionPermission::ManagerPrivilege));
        self.run(TaskKind::Access, None, forget_request, move |task| {
            let admin = task.services.admin();
            let mut verdict = if change {
                admin.confirm(&secret, &task.cancel)
            } else {
                admin.unlock(&secret, &task.cancel)
            };
            if ticket && verdict == AdminVerdict::Granted {
                verdict = admin.unlock(&secret, &task.cancel);
            }
            drop(secret);
            task.update(move |controller| controller.password_checked(verdict));
            Ok(())
        });
    }

    fn password_checked(&mut self, verdict: AdminVerdict) {
        let Some(Dialog::Password(popup)) = &mut self.state.dialog else {
            return;
        };
        match verdict {
            AdminVerdict::Granted => {
                self.state.dialog = None;
                match self.access.request.take() {
                    Some(Request::Scan(roots)) => self.start_scan(roots, true),
                    Some(Request::Change(change)) => self.perform(change),
                    None => {}
                }
            }
            AdminVerdict::Rejected(message) => {
                popup.checking = false;
                popup.message = Some(if message.is_empty() {
                    "Wrong password. Try again.".into()
                } else {
                    message
                });
            }
            AdminVerdict::Unavailable(reason) => {
                self.state.dialog = None;
                match self.access.request.take() {
                    Some(Request::Scan(roots)) => self.scan_without_access(roots, &reason),
                    Some(Request::Change(change)) => {
                        let summary = summary(&change, self);
                        self.ask(Request::Change(change), type_yes(summary, reason));
                    }
                    None => {}
                }
            }
            AdminVerdict::Cancelled => self.refuse_access(),
        }
    }

    fn refuse_access(&mut self) {
        self.tasks.cancel(TaskKind::Access);
        self.access.secret.clear();
        self.state.dialog = None;
        match self.access.request.take() {
            Some(Request::Scan(roots)) => self.start_scan(roots, false),
            Some(Request::Change(_)) => self.state.notify("Nothing was changed.", Tone::Info),
            None => {}
        }
    }

    pub(super) fn type_yes_intent(&mut self, intent: Intent) {
        let settled = self.dialog_settled();
        let Some(Dialog::TypeYes(confirm)) = &mut self.state.dialog else {
            return;
        };
        match intent {
            Intent::Cancel => self.refuse_access(),
            Intent::Submit if !settled => {}
            Intent::Submit if said_yes(&confirm.typed) => {
                self.state.dialog = None;
                if let Some(Request::Change(change)) = self.access.request.take() {
                    self.perform(change);
                }
            }
            Intent::Submit => {
                confirm.error = Some("Type yes to go ahead, or press Esc.".into());
            }
            _ => {
                if super::edit(&mut confirm.typed, &intent, super::MAX_YES) {
                    confirm.error = None;
                }
            }
        }
    }

    pub(super) fn paste(&mut self, text: String) {
        let mut pasted = text.into_bytes();
        for character in String::from_utf8_lossy(&pasted).chars() {
            if !character.is_control() {
                self.act(Intent::Type(character));
            }
        }
        pasted.fill(0);
        black_box(&pasted);
    }

    pub(super) fn drop_request(&mut self) {
        self.access.request = None;
    }

    pub fn forget_password(&mut self) {
        self.access.secret.clear();
        if let Some(Dialog::Password(popup)) = &mut self.state.dialog {
            popup.characters = 0;
        }
    }

    #[cfg(test)]
    pub(super) fn holds_password(&self) -> bool {
        !self.access.secret.is_empty()
    }
}

const BUSY: &str = "A change is running. Try again when it has finished.";
const NO_PASSWORD: &str = "This account does not need a password for administrator access.";

fn forget_request(controller: &mut Controller, _: &str) {
    controller.access.request = None;
    if matches!(controller.state.dialog, Some(Dialog::Password(_))) {
        controller.state.dialog = None;
    }
}

fn type_yes(summary: String, reason: String) -> Dialog {
    Dialog::TypeYes(TypeYes {
        summary,
        reason,
        typed: String::new(),
        error: None,
    })
}

fn summary(change: &Change, controller: &Controller) -> String {
    match change {
        Change::Apply(review) => {
            let home = controller.services.home().display();
            change_summary(review, controller.state.units, &home)
        }
        Change::Undo { items, .. } => {
            format!("Put back {} from Trash.", plural(*items, "item", "items"))
        }
    }
}
