use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use disktop_core::{CancelToken, Error, Result};

use super::{Controller, Event, explore};
use crate::services::Services;
use crate::state::{Busy, Tone};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskKind {
    Inventory,
    Explore,
    Trend,
    Duplicates,
    Scan,
    Findings,
    History,
    Plan,
    Access,
    Apply,
    Undo,
}

impl TaskKind {
    pub fn changes_disk(self) -> bool {
        matches!(self, Self::Apply | Self::Undo)
    }
}

type Work = Box<dyn FnOnce(&Task) -> Result<()> + Send>;
type Update = Box<dyn FnOnce(&mut Controller) + Send>;
type Report = Box<dyn FnOnce(&mut Controller, bool) + Send>;
pub(super) type Recover = fn(&mut Controller, &str);

pub struct TaskMessage {
    kind: TaskKind,
    generation: u64,
    body: Body,
}

enum Body {
    Update(Update),
    Report(Report),
    Finished(Option<String>),
}

pub(super) struct Task {
    pub services: Arc<dyn Services>,
    pub cancel: CancelToken,
    kind: TaskKind,
    generation: u64,
    events: Sender<Event>,
}

impl Task {
    pub fn update(&self, change: impl FnOnce(&mut Controller) + Send + 'static) {
        self.send(Body::Update(Box::new(change)));
    }

    pub fn report(&self, change: impl FnOnce(&mut Controller, bool) + Send + 'static) {
        self.send(Body::Report(Box::new(change)));
    }

    fn send(&self, body: Body) {
        let _ = self.events.send(Event::Task(TaskMessage {
            kind: self.kind,
            generation: self.generation,
            body,
        }));
    }
}

struct Wanted {
    kind: TaskKind,
    generation: u64,
    cancel: CancelToken,
    superseded: bool,
    recover: Recover,
    busy: Option<Busy>,
    waiting: Option<Work>,
}

#[derive(Default)]
pub(super) struct Tasks {
    wanted: Vec<Wanted>,
    working: Vec<(TaskKind, CancelToken)>,
    generation: u64,
}

impl Tasks {
    pub fn is_empty(&self) -> bool {
        self.wanted.is_empty()
    }

    pub fn has(&self, kind: TaskKind) -> bool {
        self.wanted.iter().any(|task| task.kind == kind)
    }

    pub fn acting(&self) -> bool {
        self.wanted.iter().any(|task| task.kind.changes_disk())
    }

    pub fn newest(&self, kinds: &[TaskKind]) -> Option<TaskKind> {
        self.wanted
            .iter()
            .filter(|task| !task.superseded)
            .map(|task| task.kind)
            .rfind(|kind| kinds.contains(kind))
    }

    pub fn cancel(&self, kind: TaskKind) {
        for task in self.wanted.iter().filter(|task| task.kind == kind) {
            task.cancel.cancel();
        }
        for (_, cancel) in self.working.iter().filter(|(working, _)| *working == kind) {
            cancel.cancel();
        }
    }

    pub fn supersede(&mut self, kind: TaskKind) {
        for task in self.wanted.iter_mut().filter(|task| task.kind == kind) {
            task.superseded = true;
        }
        self.cancel(kind);
    }

    pub fn cancel_all(&self) {
        for cancel in self
            .wanted
            .iter()
            .map(|task| &task.cancel)
            .chain(self.working.iter().map(|(_, cancel)| cancel))
        {
            cancel.cancel();
        }
    }

    fn position(&self, kind: TaskKind, generation: u64) -> Option<usize> {
        self.wanted
            .iter()
            .position(|task| task.kind == kind && task.generation == generation)
    }
}

impl Controller {
    pub(super) fn run(
        &mut self,
        kind: TaskKind,
        busy: Option<Busy>,
        recover: Recover,
        work: impl FnOnce(&Task) -> Result<()> + Send + 'static,
    ) {
        if self.leaving {
            return;
        }
        if kind.changes_disk() && self.tasks.acting() {
            self.state.notify(
                "A change is already running; wait for it to finish.",
                Tone::Warn,
            );
            return;
        }
        self.tasks.cancel(kind);
        self.tasks.generation += 1;
        let mut wanted = Wanted {
            kind,
            generation: self.tasks.generation,
            cancel: CancelToken::new(),
            superseded: false,
            recover,
            busy,
            waiting: Some(Box::new(work)),
        };
        self.tasks.wanted.retain(|task| task.kind != kind);
        let begin = if self
            .tasks
            .working
            .iter()
            .any(|(working, _)| *working == kind)
        {
            None
        } else {
            wanted.waiting.take()
        };
        self.tasks.wanted.push(wanted);
        self.sync_busy();
        if let Some(work) = begin {
            self.spawn(kind, work);
        }
    }

    fn spawn(&mut self, kind: TaskKind, work: Work) {
        let Some(wanted) = self.tasks.wanted.iter().find(|task| task.kind == kind) else {
            return;
        };
        let task = Task {
            services: self.services.clone(),
            cancel: wanted.cancel.clone(),
            kind,
            generation: wanted.generation,
            events: self.events.clone(),
        };
        let generation = task.generation;
        self.tasks.working.push((kind, task.cancel.clone()));
        let started = thread::Builder::new()
            .name(format!("disktop-{kind:?}").to_lowercase())
            .spawn(move || {
                let failure = match catch_unwind(AssertUnwindSafe(|| work(&task))) {
                    Ok(Ok(())) => None,
                    Ok(Err(Error::Cancelled)) => Some("Stopped.".to_owned()),
                    Ok(Err(error)) => Some(error.to_string()),
                    Err(_) => Some("The operation stopped unexpectedly.".to_owned()),
                };
                task.send(Body::Finished(failure));
            });
        if let Err(error) = started {
            self.finished(kind, generation, Some(error.to_string()));
        }
    }

    pub(super) fn task_message(&mut self, message: TaskMessage) {
        let TaskMessage {
            kind,
            generation,
            body,
        } = message;
        let wanted = self.tasks.position(kind, generation);
        match body {
            Body::Update(change) => {
                if wanted.is_some_and(|index| !self.tasks.wanted[index].cancel.is_cancelled()) {
                    change(self);
                }
            }
            Body::Report(change) => change(self, wanted.is_some()),
            Body::Finished(failure) => self.finished(kind, generation, failure),
        }
    }

    fn finished(&mut self, kind: TaskKind, generation: u64, failure: Option<String>) {
        self.tasks.working.retain(|(working, _)| *working != kind);
        let Some(index) = self.tasks.position(kind, generation) else {
            self.begin_waiting(kind);
            return;
        };
        let task = self.tasks.wanted.remove(index);
        self.sync_busy();
        let Some(message) = failure else { return };
        if task.superseded || self.leaving {
            return;
        }
        if task.cancel.is_cancelled() {
            if kind == TaskKind::Explore {
                explore::stopped(&mut self.state);
            } else {
                (task.recover)(self, &message);
            }
            self.state.notify("Stopped.", Tone::Warn);
        } else {
            (task.recover)(self, &message);
            self.state.notify(message, Tone::Danger);
        }
    }

    fn begin_waiting(&mut self, kind: TaskKind) {
        let Some(index) = self.tasks.wanted.iter().position(|task| task.kind == kind) else {
            return;
        };
        if self.leaving || self.tasks.wanted[index].cancel.is_cancelled() {
            let generation = self.tasks.wanted[index].generation;
            self.finished(kind, generation, Some("Stopped.".into()));
        } else if let Some(work) = self.tasks.wanted[index].waiting.take() {
            self.spawn(kind, work);
        }
    }

    fn sync_busy(&mut self) {
        self.state.busy = self
            .tasks
            .wanted
            .iter()
            .rev()
            .filter(|task| !task.superseded)
            .find_map(|task| task.busy.clone());
    }

    pub(super) fn busy(
        &self,
        label: &str,
        detail: Option<String>,
        cancellable: bool,
    ) -> Option<Busy> {
        Some(Busy {
            label: label.into(),
            started_at: self.services.now(),
            detail,
            cancellable,
        })
    }

    pub fn shutdown(&mut self, events: &Receiver<Event>, grace: Duration, insisted: impl Fn(i32)) {
        self.leaving = true;
        self.forget_password();
        self.tasks.cancel_all();
        let deadline = Instant::now() + grace;
        while !self.tasks.is_empty() {
            let event = if self.tasks.acting() {
                events.recv().ok()
            } else {
                events
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .ok()
            };
            match event {
                Some(Event::Task(message)) => self.task_message(message),
                Some(Event::Signal(signal)) => insisted(signal),
                Some(_) => {}
                None => break,
            }
        }
    }
}

pub(super) fn nothing_to_recover(_: &mut Controller, _: &str) {}
