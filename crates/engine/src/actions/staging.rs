use super::relocate::describe_copy;
use super::*;

pub(super) type Stopped = (&'static str, String, Outcome);

pub(super) struct Staged {
    pub(super) name: Vec<u8>,
    pub(super) identity: Identity,
    pub(super) kind: EntryKind,
    _pin: OwnedFd,
}

pub(super) struct Created {
    pub(super) identity: Identity,
    pub(super) pin: OwnedFd,
}

pub(super) enum Settled {
    Ready(Staged),
    Taken,
    Failed(Stopped),
}

pub(super) fn settle_staging(
    destination: libc::c_int,
    name: &[u8],
    kind: EntryKind,
    created: Option<Created>,
    outcome: std::io::Result<()>,
    record: &StagingRecord<'_>,
) -> Settled {
    let staged = created.map(|created| Staged {
        name: name.to_vec(),
        identity: created.identity,
        kind,
        _pin: created.pin,
    });
    match (outcome, staged) {
        (Ok(()), Some(staged)) => Settled::Ready(staged),
        (Ok(()), None) => Settled::Failed(describe_copy(std::io::Error::other(
            "the staged output's identity could not be read, so it was not published",
        ))),
        (Err(error), None) if error.raw_os_error() == Some(libc::EEXIST) => Settled::Taken,
        (Err(error), None) => {
            record.forget();
            Settled::Failed(describe_copy(error))
        }
        (Err(error), Some(staged)) => {
            Settled::Failed(abandon(destination, &staged, record, describe_copy(error)))
        }
    }
}

pub(super) struct StagingRecord<'a> {
    pub(super) journal: &'a Journal,
    pub(super) journal_id: &'a str,
    pub(super) position: u64,
    pub(super) directory: &'a [u8],
}

impl StagingRecord<'_> {
    pub(super) fn record(
        &self,
        name: &[u8],
        descriptor: libc::c_int,
        created: &mut Option<Created>,
    ) -> std::io::Result<()> {
        let metadata = sys::metadata_of(descriptor)?;
        let identity = Identity::from_metadata(&metadata);
        *created = Some(Created {
            identity,
            pin: sys::duplicate(descriptor)?,
        });
        self.record_identity(name, &identity)
    }

    pub(super) fn record_identity(&self, name: &[u8], identity: &Identity) -> std::io::Result<()> {
        self.journal
            .record_staging(self.journal_id, self.position, &self.path(name), identity)
            .map_err(|error| {
                std::io::Error::other(format!("what was staged could not be journalled: {error}"))
            })
    }

    pub(super) fn path(&self, name: &[u8]) -> Vec<u8> {
        let mut path = self.directory.to_vec();
        path.push(b'/');
        path.extend_from_slice(name);
        path
    }

    pub(super) fn forget(&self) {
        let _ = self.journal.clear_staging(self.journal_id, self.position);
    }
}

impl Staged {
    pub(super) fn is(&self, live: &sys::Metadata) -> bool {
        live.device == self.identity.device
            && live.inode == self.identity.inode
            && live.kind == self.identity.kind
    }
}

fn discard_staged(destination: libc::c_int, staged: &Staged) -> std::io::Result<()> {
    match sys::metadata_at(destination, &staged.name) {
        Ok(live) if staged.is(&live) => remove_staged(destination, &staged.name, staged.kind),
        Ok(_) => Ok(()),
        Err(error) if error.raw_os_error() == Some(libc::ENOENT) => Ok(()),
        Err(error) => Err(error),
    }
}

pub(super) fn abandon(
    destination: libc::c_int,
    staged: &Staged,
    record: &StagingRecord<'_>,
    stopped: Stopped,
) -> Stopped {
    match discard_staged(destination, staged) {
        Ok(()) => {
            record.forget();
            stopped
        }
        Err(error) => (
            stopped.0,
            format!(
                "It stopped with '{}' before anything was published and the original was not \
                 touched, but what had been staged could not be removed and is still at '{}': \
                 {error}",
                stopped.0,
                String::from_utf8_lossy(&record.path(&staged.name)),
            ),
            Outcome::Uncertain,
        ),
    }
}

pub fn release_abandoned_staging(journal: &Journal, euid: u32) -> rusqlite::Result<u64> {
    if euid == 0 {
        return Ok(0);
    }
    let mut released = 0;
    for left in journal.abandoned_staging()? {
        let display = String::from_utf8_lossy(&left.path).into_owned();
        let note = match release_one(&left) {
            Released::Unreachable => continue,
            Released::Removed => {
                released += 1;
                "What Disktop had staged for this item was removed; it was never published."
                    .to_owned()
            }
            Released::Gone => {
                "Nothing remains under the name Disktop staged this item at.".to_owned()
            }
            Released::Kept => format!(
                "Something may remain at {display}; it is not what Disktop staged, so it was left in place."
            ),
        };
        journal.resolve_staging(&left.action_id, left.position, &note)?;
    }
    Ok(released)
}

enum Released {
    Removed,
    Gone,
    Kept,
    Unreachable,
}

fn release_one(left: &crate::journal::AbandonedStaging) -> Released {
    let Some(identity) = left.identity else {
        return Released::Kept;
    };
    let Ok(parent) = guard::resolve_parent(&left.path) else {
        return Released::Unreachable;
    };
    match sys::metadata_at(parent.descriptor(), &parent.name) {
        Ok(live) if identity.same_object(&live) => {
            match remove_staged(parent.descriptor(), &parent.name, live.kind) {
                Ok(()) => Released::Removed,
                Err(_) => Released::Unreachable,
            }
        }
        Ok(live)
            if (Identity {
                device: live.device,
                ..identity
            })
            .same_object(&live) =>
        {
            Released::Unreachable
        }
        Ok(_) => Released::Kept,
        Err(error)
            if error.raw_os_error() == Some(libc::ENOENT)
                && sys::metadata_of(parent.descriptor())
                    .is_ok_and(|directory| directory.device == identity.device) =>
        {
            Released::Gone
        }
        Err(_) => Released::Unreachable,
    }
}

pub(super) fn staging_name(name: &[u8], attempt: u32) -> Vec<u8> {
    let tail = format!(".disktop-partial-{}-{attempt}", std::process::id());
    fitted(name, tail.as_bytes(), NAME_MAX)
}
