use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use disktop_core::domain::sizes::Units;

use crate::input::{Input, Key, translate};
use crate::keys::{Context, Intent, intent_for};
use crate::search::parse_search;
use crate::services::Services;
use crate::state::{
    AppState, Choice, DestinationAnswer, Dialog, DiskRow, ExploreMode, PickerKind, Prompt, TABS,
    Tab, Tone,
};
use crate::views::explore::can_go_up;
use crate::views::{Memory, Screen, Target};

mod access;
mod changes;
mod explore;
mod findings;
mod scan;
mod tasks;
#[cfg(test)]
pub(crate) mod tests;

pub use tasks::TaskMessage;
use tasks::{TaskKind, Tasks};

pub const PAGE_ROWS: usize = 200;
pub const MAX_ROWS: usize = 10_000;
const MAX_RECORDS: usize = 2_000;
const HISTORY_PAGE: usize = 50;
const MAX_DESTINATION: usize = 4096;
const MAX_FILTER: usize = 200;
const MAX_YES: usize = 16;
const CONFIRM_DELAY: Duration = Duration::from_millis(400);
const NEAR_END: usize = 5;
const EXIT_COMPLETE: i32 = 0;
const EXIT_INCOMPLETE: i32 = 3;
const EXIT_INTERRUPTED: i32 = 130;

pub enum Event {
    Terminal(crossterm::event::Event),
    Task(TaskMessage),
    Signal(i32),
    Closed,
}

pub struct Controller {
    pub state: AppState,
    pub memory: Memory,
    services: Arc<dyn Services>,
    events: Sender<Event>,
    tasks: Tasks,
    access: access::Access,
    screen: Screen,
    size: (u16, u16),
    confirm_delay: Duration,
    dialog_shown: Option<(String, Instant)>,
    last_destination: DestinationAnswer,
    leaving: bool,
    exit: Option<i32>,
}

impl Controller {
    pub fn new(services: Arc<dyn Services>, state: AppState, events: Sender<Event>) -> Self {
        Self {
            state,
            memory: Memory::default(),
            services,
            events,
            tasks: Tasks::default(),
            access: access::Access::default(),
            screen: Screen::default(),
            size: (u16::MAX, u16::MAX),
            confirm_delay: CONFIRM_DELAY,
            dialog_shown: None,
            last_destination: DestinationAnswer::default(),
            leaving: false,
            exit: None,
        }
    }

    pub fn start(&mut self) {
        self.refresh_inventory(false);
    }

    pub fn exit(&self) -> Option<i32> {
        self.exit
    }

    pub fn active(&self) -> bool {
        !self.tasks.is_empty() || self.state.explore.loading
    }

    pub fn acting(&self) -> bool {
        self.tasks.acting()
    }

    pub fn drawn(&mut self, screen: Screen, size: (u16, u16)) {
        let most = screen.max_scroll;
        if let Some(scroll) = self.scroll() {
            *scroll = (*scroll).min(most);
        }
        self.screen = screen;
        self.size = size;
    }

    pub fn task(&mut self, message: TaskMessage) {
        self.task_message(message);
        self.settle();
    }

    pub fn terminal(&mut self, event: crossterm::event::Event) {
        if self.leaving {
            return;
        }
        match translate(event) {
            Some(Input::Key(key)) => self.key(key),
            Some(Input::Paste(text)) => self.paste(text),
            Some(Input::Click { column, row }) => self.click(column, row),
            Some(Input::Wheel(delta)) => self.wheel(delta * 3),
            None => {}
        }
    }

    fn key(&mut self, key: Key) {
        self.act(intent_for(key, Context::of(&self.state)));
    }

    fn act(&mut self, intent: Intent) {
        self.dispatch(intent);
        self.settle();
    }

    fn click(&mut self, column: u16, row: u16) {
        match self.screen.target(column, row) {
            Some(Target::Key(name)) => {
                if let Some(key) = named_key(name) {
                    self.key(key);
                }
            }
            Some(Target::Tab(index)) if !self.covered() => self.act(Intent::GotoTab(index)),
            Some(Target::Row(index)) => {
                if self.state.show_help {
                    return;
                }
                if let Some(Dialog::Picker(picker)) = &mut self.state.dialog {
                    picker.select(index);
                    self.act(Intent::Open);
                } else if self.covered() {
                } else if index == self.state.selected_index() {
                    self.act(Intent::Open);
                } else {
                    self.state.notice = None;
                    self.state.select_row(index);
                }
            }
            _ => {}
        }
    }

    fn covered(&self) -> bool {
        self.state.dialog.is_some() || self.state.show_help || self.state.prompt.is_some()
    }

    fn wheel(&mut self, delta: isize) {
        if self.scroll_intent(&Intent::Move(delta)) {
            return;
        }
        if !self.covered() {
            self.page_intent(Intent::Move(delta));
        }
    }

    fn settle(&mut self) {
        let shown = self.state.dialog.as_ref();
        let Some(dialog) = shown.filter(|_| !self.state.show_help) else {
            self.dialog_shown = None;
            return;
        };
        let identity = dialog.identity();
        if self
            .dialog_shown
            .as_ref()
            .is_none_or(|(shown, _)| *shown != identity)
        {
            self.dialog_shown = Some((identity, Instant::now()));
        }
        self.state.prompt = None;
    }

    fn dialog_settled(&self) -> bool {
        self.dialog_shown
            .as_ref()
            .is_some_and(|(_, since)| since.elapsed() >= self.confirm_delay)
    }

    fn close_dialog(&mut self) {
        self.tasks.cancel(TaskKind::Plan);
        self.state.dialog = None;
    }

    fn scroll(&mut self) -> Option<&mut usize> {
        if self.state.show_help {
            return Some(&mut self.memory.help_scroll);
        }
        match &mut self.state.dialog {
            Some(Dialog::Review(review)) => Some(&mut review.scroll),
            Some(Dialog::Applied { scroll, .. } | Dialog::Finding { scroll, .. }) => Some(scroll),
            _ => None,
        }
    }

    fn scroll_intent(&mut self, intent: &Intent) -> bool {
        let page = self.page_rows() as isize;
        let delta = match intent {
            Intent::Move(delta) => *delta,
            Intent::Page { direction, half } => direction * if *half { page / 2 } else { page },
            Intent::First => isize::MIN,
            Intent::Last => isize::MAX,
            _ => return false,
        };
        let most = self.screen.max_scroll;
        let Some(scroll) = self.scroll() else {
            return false;
        };
        *scroll = scroll.saturating_add_signed(delta).min(most);
        true
    }

    fn page_rows(&self) -> usize {
        match self.screen.rows {
            0 => 10,
            rows => rows,
        }
    }

    fn dispatch(&mut self, intent: Intent) {
        if self.leaving {
            return;
        }
        if self.state.show_help {
            match intent {
                Intent::Interrupt => self.interrupt(),
                Intent::Help | Intent::Cancel => {
                    self.state.show_help = false;
                    self.memory.help_scroll = 0;
                }
                Intent::Quit => self.quit(),
                intent => {
                    self.scroll_intent(&intent);
                }
            }
            return;
        }
        if matches!(self.state.dialog, Some(Dialog::Password(_))) {
            self.password_intent(intent);
            return;
        }
        if intent == Intent::Interrupt {
            self.interrupt();
        } else if self.state.prompt.is_some() {
            self.prompt_intent(intent);
        } else if self.state.dialog.is_some() {
            self.dialog_intent(intent);
        } else {
            self.page_intent(intent);
        }
    }

    fn page_intent(&mut self, intent: Intent) {
        let tab = self.state.tab;
        self.state.notice = None;
        match intent {
            Intent::Move(delta) => {
                self.state.move_selection(delta);
                self.more_near_end();
            }
            Intent::Page { direction, half } => {
                let rows = self.page_rows() / if half { 2 } else { 1 };
                self.state.move_selection(direction * rows.max(1) as isize);
                self.more_near_end();
            }
            Intent::First => self.state.select_row(0),
            Intent::Last => {
                self.state.select_row(usize::MAX);
                self.more_near_end();
            }
            Intent::Tab(delta) => self.goto_tab(self.state.neighbour_tab(delta)),
            Intent::GotoTab(index) => {
                if let Some(tab) = TABS.get(index) {
                    self.goto_tab(*tab);
                }
            }
            Intent::Left if tab == Tab::Explore => self.explore_up(),
            Intent::Left => self.goto_tab(self.state.neighbour_tab(-1)),
            Intent::Right if tab != Tab::Explore => self.goto_tab(self.state.neighbour_tab(1)),
            Intent::Right | Intent::Open => self.open(),
            Intent::Up if tab == Tab::Explore => self.explore_up(),
            Intent::Help => self.state.show_help = true,
            Intent::Units => {
                let (units, text) = match self.state.units {
                    Units::Iec => (Units::Si, "Units: SI (kB, MB, GB)"),
                    Units::Si => (Units::Iec, "Units: IEC (KiB, MiB, GiB)"),
                };
                self.state.units = units;
                self.state.notify(text, Tone::Info);
            }
            Intent::Quit => self.quit(),
            Intent::Cancel => self.cancel(),
            Intent::Refresh => self.refresh(),
            Intent::Scan => self.pick_scan(),
            Intent::StartScan(scope) => self.request_scan(scope),
            Intent::Administrator => self.include_protected(),
            Intent::Sort => self.pick_sort(),
            Intent::Find => self.pick_finder(),
            Intent::Types => self.pick_file_type(),
            Intent::Search if tab == Tab::Explore && self.state.explore.snapshot.is_some() => {
                let text = self
                    .state
                    .explore
                    .search
                    .as_ref()
                    .map(|query| query.text.clone());
                self.state.prompt = Some(Prompt {
                    text: text.unwrap_or_default(),
                    error: None,
                });
            }
            Intent::Check => {
                self.state.toggle_checked();
            }
            Intent::Clean => self.plan_selected(),
            Intent::Undo if tab == Tab::History => self.ask_to_undo(),
            Intent::Providers if tab.shows_findings() => {
                let findings = &mut self.state.findings;
                findings.show_providers = !findings.show_providers;
            }
            Intent::Deny => self.next_page(),
            _ => {}
        }
    }

    fn prompt_intent(&mut self, intent: Intent) {
        let Some(prompt) = &mut self.state.prompt else {
            return;
        };
        match intent {
            Intent::Cancel => self.state.prompt = None,
            Intent::Submit if prompt.text.trim().is_empty() => {
                self.state.prompt = None;
                self.enter_mode(ExploreMode::Browse, None);
            }
            Intent::Submit => match parse_search(prompt.text.trim()) {
                Ok(query) => {
                    self.state.prompt = None;
                    self.enter_mode(ExploreMode::Search, Some(query));
                }
                Err(message) => prompt.error = Some(message),
            },
            _ => {
                if edit(&mut prompt.text, &intent, MAX_FILTER) {
                    prompt.error = None;
                }
            }
        }
    }

    fn dialog_intent(&mut self, intent: Intent) {
        let Some(dialog) = &self.state.dialog else {
            return;
        };
        let cancelled = intent == Intent::Cancel || intent == Intent::Deny;
        match dialog {
            Dialog::Picker(_) => self.picker_intent(intent),
            Dialog::TypeYes(_) => self.type_yes_intent(intent),
            _ if cancelled => self.close_dialog(),
            Dialog::Review(_) => self.review_intent(intent),
            _ if intent == Intent::Quit => self.quit(),
            Dialog::Destination(_) => self.destination_intent(intent),
            Dialog::UndoConfirm { record } => {
                let record = record.clone();
                self.undo_intent(&record, &intent);
            }
            Dialog::Finding { finding, .. } => {
                let finding = finding.clone();
                match intent {
                    Intent::Open => self.close_dialog(),
                    Intent::Clean => {
                        self.close_dialog();
                        self.plan_findings(&[finding]);
                    }
                    intent => {
                        self.scroll_intent(&intent);
                    }
                }
            }
            Dialog::Applied { .. }
            | Dialog::Undone { .. }
            | Dialog::Refused { .. }
            | Dialog::Unavailable { .. } => {
                if matches!(intent, Intent::Open | Intent::Confirm) {
                    self.close_dialog();
                } else {
                    self.scroll_intent(&intent);
                }
            }
            Dialog::Password(_) => {}
        }
    }

    fn picker_intent(&mut self, intent: Intent) {
        let settled = self.dialog_settled();
        let page = self.page_rows() as isize;
        let Some(Dialog::Picker(picker)) = &mut self.state.dialog else {
            return;
        };
        match intent {
            Intent::Move(delta) => picker.select(picker.selected.saturating_add_signed(delta)),
            Intent::Page { direction, .. } => {
                picker.select(picker.selected.saturating_add_signed(direction * page));
            }
            Intent::First => picker.select(0),
            Intent::Last => picker.select(usize::MAX),
            Intent::NextChoice => picker.select_next(),
            Intent::Quit => self.quit(),
            Intent::Cancel | Intent::Deny | Intent::Left => {
                let review = picker.review.take();
                self.close_dialog();
                self.state.dialog = review.map(|review| Dialog::Review(*review));
            }
            Intent::Open | Intent::Right if picker.kind != PickerKind::Scan || settled => {
                self.choose();
            }
            _ => {}
        }
    }

    fn choose(&mut self) {
        let Some(Dialog::Picker(picker)) = self.state.dialog.take() else {
            return;
        };
        let Some(choice) = picker.chosen().cloned() else {
            return;
        };
        match choice {
            Choice::Sort(sort) => self.sort_by(sort),
            Choice::FileType(extension) => self.show_file_type(extension),
            Choice::Find(mode) => self.enter_mode(mode, None),
            Choice::Scan(scope) => self.request_scan(scope),
            Choice::Operation(operation) => {
                if let Some(review) = picker.review {
                    self.choose_operation(*review, operation);
                }
            }
        }
    }

    fn goto_tab(&mut self, tab: Tab) {
        self.state.prompt = None;
        self.state.switch_tab(tab);
        let findings = &self.state.findings;
        if tab.shows_findings()
            && findings.summary.is_none()
            && findings.failure.is_none()
            && !self.tasks.has(TaskKind::Findings)
        {
            self.discover();
        }
        if tab == Tab::History && !self.state.history.loaded && !self.tasks.has(TaskKind::History) {
            self.load_history(false);
        }
        let explore = &self.state.explore;
        if tab == Tab::Explore
            && explore.snapshot.is_none()
            && explore.scan.is_none()
            && !self.tasks.has(TaskKind::Explore)
        {
            self.open_explore(self.state.explore.root.clone(), false);
        }
    }

    fn open(&mut self) {
        match self.state.tab {
            Tab::Disks => match self.state.selected_disk().and_then(DiskRow::mount).cloned() {
                Some(mount) => {
                    self.state.switch_tab(Tab::Explore);
                    self.open_explore(Some(mount), true);
                }
                None => self.explain_unmounted(),
            },
            Tab::Explore => self.enter_directory(),
            Tab::Clean | Tab::Developer | Tab::Apps => {
                if let Some(finding) = self.state.selected_finding() {
                    self.state.dialog = Some(Dialog::Finding {
                        finding: finding.clone(),
                        scroll: 0,
                    });
                }
            }
            Tab::History => {}
        }
    }

    fn quit(&mut self) {
        if self.tasks.acting() {
            self.state.notify(
                "An action is running. Press Esc to stop it after the current item, then quit.",
                Tone::Warn,
            );
            return;
        }
        self.leave(if self.state.disks.view.complete {
            EXIT_COMPLETE
        } else {
            EXIT_INCOMPLETE
        });
    }

    fn interrupt(&mut self) {
        self.tasks.cancel_all();
        self.leave(EXIT_INTERRUPTED);
    }

    fn leave(&mut self, code: i32) {
        self.forget_password();
        self.exit = Some(code);
    }

    fn cancel(&mut self) {
        let change = self.tasks.newest(&[TaskKind::Apply, TaskKind::Undo]);
        let running = change.or_else(|| {
            self.tasks.newest(&[
                TaskKind::Access,
                TaskKind::Scan,
                TaskKind::Findings,
                TaskKind::Duplicates,
                TaskKind::Explore,
                TaskKind::Plan,
            ])
        });
        let Some(kind) = running else {
            let explore = &self.state.explore;
            if self.state.tab == Tab::Explore
                && (explore.mode != ExploreMode::Browse || can_go_up(explore))
            {
                self.explore_up();
            } else if self.state.tab.shows_findings() && self.state.findings.show_providers {
                self.state.findings.show_providers = false;
            }
            return;
        };
        self.tasks.cancel(kind);
        match kind {
            TaskKind::Access => self.drop_request(),
            TaskKind::Duplicates => explore::failed(self, "Stopped."),
            TaskKind::Explore => explore::stopped(&mut self.state),
            _ => {}
        }
        let text = match kind {
            TaskKind::Apply | TaskKind::Undo => {
                "Stopping after the current item; what was done is journalled."
            }
            TaskKind::Scan => "Stopping the scan; what it read is kept and marked incomplete.",
            _ => "Stopped.",
        };
        self.state.notify(text, Tone::Warn);
    }

    fn refresh(&mut self) {
        match self.state.tab {
            Tab::Disks => self.refresh_inventory(true),
            Tab::Explore => self.scan_again(),
            Tab::Clean | Tab::Developer | Tab::Apps => self.discover(),
            Tab::History => self.load_history(false),
        }
    }

    fn next_page(&mut self) {
        match self.state.tab {
            Tab::Explore => self.load_more(),
            Tab::History => self.more_history(),
            _ => {}
        }
    }

    fn more_near_end(&mut self) {
        if matches!(self.state.tab, Tab::Explore | Tab::History)
            && self.state.selected_index() + NEAR_END >= self.state.list_length()
        {
            self.next_page();
        }
    }
}

fn edit(text: &mut String, intent: &Intent, most: usize) -> bool {
    match intent {
        Intent::Type(character) if text.len() + character.len_utf8() <= most => {
            text.push(*character);
        }
        Intent::Backspace => {
            text.pop();
        }
        Intent::ClearInput => text.clear(),
        _ => return false,
    }
    true
}

fn named_key(name: &str) -> Option<Key> {
    Some(match name {
        "Enter" => Key::Enter,
        "Esc" => Key::Esc,
        "Tab" => Key::Tab,
        "Space" => Key::Char(' '),
        "Ctrl+U" => Key::Ctrl('u'),
        _ => {
            let mut characters = name.chars();
            let only = characters.next().filter(|_| characters.next().is_none());
            Key::Char(only?)
        }
    })
}
