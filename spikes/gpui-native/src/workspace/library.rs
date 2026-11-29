//! Shared-library coordination across every tab and window of the process.
//!
//! All live sessions share one library root: `boards/<id>/doc.loro`, each board's `assets.json`
//! catalog and the `.lock` owners. Several things happen against it at once — a save on one tab, an
//! import on another, a cross-board copy staging blobs, and possibly the user moving the whole
//! library to a new folder.
//!
//! This module is the pure state machine that serializes them. It never touches the filesystem:
//!
//! - every disk job takes a [`JobId`] and gives it back when it finishes, so the shell can drain
//!   the in-flight work of the old root before it copies anything,
//! - while a migration runs, new jobs are refused ([`Refused::Migrating`]) instead of writing into
//!   a folder that is being copied, and a second migration is refused outright,
//! - the caller runs `ref_core::library::move_library_dir` (which already keeps the source when
//!   verification fails) and reports the outcome: a failure keeps the old root and reopens the job
//!   gate, a success publishes the new root exactly once and bumps the generation so every session
//!   drops paths and caches captured for the old root.
//!
//! Migration ownership is desktop-side because only the shell knows when its jobs finish; the core
//! keeps `move_library_dir`'s copy/verify/switch contract and its "old root untouched on failure"
//! guarantee.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// One kind of disk job that reads or writes the shared library root.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum JobKind {
    /// Persisting a board snapshot and its `board.json`.
    Save,
    /// Reading, hashing and storing imported media.
    Import,
    /// Staging and publishing blobs for a cross-board copy.
    Transfer,
    /// Rewriting a board's `assets.json` or the library `studio-sync.json`.
    Catalog,
}

/// Identity of one in-flight disk job, unique for the life of the coordinator.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct JobId(u64);

impl JobId {
    /// Numeric identity, unique for the life of the process.
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Identity of one library-root migration, unique for the life of the coordinator.
///
/// Completion callbacks carry this id because a cancelled copy can deliver its result after a new
/// migration started: without it the coordinator would publish whichever target is current.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MigrationId(u64);

impl MigrationId {
    /// Numeric identity, unique for the life of the process.
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Why the coordinator refused a job or a migration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// A library-root migration is running: retry after it publishes or is cancelled.
    Migrating,
    /// Another migration already owns the root, so this one would overlap it.
    MigrationRunning,
    /// The target folder is already the active library root.
    SameRoot,
    /// The copy cannot start: jobs of the old root are still writing.
    NotDrained,
    /// No migration with that id is draining or copying (a stale or already-finished operation).
    UnknownMigration,
    /// The migration is still draining, so this transition comes too early.
    NotCopying,
}

/// How a finished migration ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MigrationOutcome {
    /// The copy verified: the new root is active and every session must refresh.
    Published {
        /// The active library root.
        root: PathBuf,
        /// Root generation after the switch; sessions compare it to detect a stale root.
        generation: u64,
    },
    /// The copy failed: the old root stays active, with the reported reason.
    Retained {
        /// The still-active library root.
        root: PathBuf,
        /// User-facing failure reason reported by the migration.
        reason: String,
    },
}

/// Where a migration is in its drain-copy lifecycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MigrationPhase {
    /// Waiting for the old root's jobs to finish before anything is copied.
    Draining,
    /// The copy runs; only this phase may publish a root.
    Copying,
    /// The user cancelled: the root is untouched, but the job gate stays closed until the worker
    /// can no longer write to either root.
    Cancelling,
}

/// The one migration currently draining, copying or cancelling.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Migration {
    id: MigrationId,
    /// Folder the library is being moved to.
    target: PathBuf,
    phase: MigrationPhase,
}

/// The single library root shared by every tab, with its disk-job gate.
#[derive(Debug)]
pub struct LibraryCoordinator {
    root: PathBuf,
    generation: u64,
    next_job: u64,
    next_migration: u64,
    /// Jobs holding the current root; a migration waits for this map to empty.
    jobs: BTreeMap<JobId, JobKind>,
    migration: Option<Migration>,
}

impl LibraryCoordinator {
    /// Create the coordinator for the active library root.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            // Generations start at one, so `0` always means "no root published yet".
            generation: 1,
            next_job: 1,
            next_migration: 1,
            jobs: BTreeMap::new(),
            migration: None,
        }
    }

    /// The active library root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Root generation, bumped by every published migration.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Whether a migration is draining, copying or cancelling.
    pub fn migrating(&self) -> bool {
        self.migration.is_some()
    }

    /// The migration currently draining, copying or cancelling, if any.
    pub fn migration_id(&self) -> Option<MigrationId> {
        self.migration.as_ref().map(|migration| migration.id)
    }

    /// Number of disk jobs still running against the active root.
    pub fn in_flight(&self) -> usize {
        self.jobs.len()
    }

    /// Start a disk job against the active root.
    ///
    /// Refused with [`Refused::Migrating`] while a migration runs, so no job writes into a folder
    /// that is being copied away.
    pub fn begin_job(&mut self, kind: JobKind) -> Result<JobId, Refused> {
        if self.migration.is_some() {
            return Err(Refused::Migrating);
        }
        let id = JobId(self.next_job);
        self.next_job += 1;
        self.jobs.insert(id, kind);
        Ok(id)
    }

    /// Finish one job. `false` when the id is unknown or already finished.
    pub fn finish_job(&mut self, job: JobId) -> bool {
        self.jobs.remove(&job).is_some()
    }

    /// Start moving the library to `target` and return the operation's identity.
    ///
    /// Refuses while another migration runs or when `target` is already the active root. The
    /// caller then drains ([`Self::drained`]) and calls [`Self::begin_copy`] with this id before
    /// starting the off-thread copy.
    pub fn begin_migration(&mut self, target: impl Into<PathBuf>) -> Result<MigrationId, Refused> {
        if self.migration.is_some() {
            return Err(Refused::MigrationRunning);
        }
        let target = target.into();
        if target == self.root {
            return Err(Refused::SameRoot);
        }
        let id = MigrationId(self.next_migration);
        self.next_migration += 1;
        self.migration = Some(Migration { id, target, phase: MigrationPhase::Draining });
        Ok(id)
    }

    /// Whether the identified migration may copy: it is still draining and every old-root job ended.
    pub fn drained(&self, id: MigrationId) -> bool {
        self.migration.as_ref().is_some_and(|migration| {
            migration.id == id && migration.phase == MigrationPhase::Draining && self.jobs.is_empty()
        })
    }

    /// Close the drain phase and let the copy start. Only a drained migration may copy.
    pub fn begin_copy(&mut self, id: MigrationId) -> Result<(), Refused> {
        let Some(migration) = self.migration.as_mut() else {
            return Err(Refused::UnknownMigration);
        };
        if migration.id != id {
            return Err(Refused::UnknownMigration);
        }
        match migration.phase {
            MigrationPhase::Draining if self.jobs.is_empty() => {
                migration.phase = MigrationPhase::Copying;
                Ok(())
            }
            MigrationPhase::Draining => Err(Refused::NotDrained),
            MigrationPhase::Copying | MigrationPhase::Cancelling => Err(Refused::NotCopying),
        }
    }

    /// Report the outcome of the identified migration.
    ///
    /// A verified copy of the copying operation publishes its target and bumps the generation; a
    /// failure keeps the old root, so sessions keep their folder and only the job gate reopens.
    /// A result for a different id (a cancelled or already-finished copy) is ignored, and a result
    /// that arrives while the migration is still draining cannot publish a root. A cancelled
    /// migration's late result only opens the gate: the worker can no longer modify storage.
    pub fn finish_migration(
        &mut self,
        id: MigrationId,
        result: Result<(), String>,
    ) -> Option<MigrationOutcome> {
        let Some(migration) = self.migration.as_ref() else { return None };
        if migration.id != id {
            return None;
        }
        match migration.phase {
            MigrationPhase::Draining => None,
            MigrationPhase::Cancelling => {
                self.migration = None;
                None
            }
            MigrationPhase::Copying => {
                let migration = self.migration.take()?;
                Some(match result {
                    Ok(()) => {
                        self.root = migration.target;
                        self.generation += 1;
                        MigrationOutcome::Published { root: self.root.clone(), generation: self.generation }
                    }
                    Err(reason) => MigrationOutcome::Retained { root: self.root.clone(), reason },
                })
            }
        }
    }

    /// Abandon the running migration (user cancelled) and return its id.
    ///
    /// The root is untouched, but jobs stay refused until [`Self::worker_stopped`] confirms the
    /// copy worker can no longer write: a cancelled worker must never race the next migration.
    /// `None` when no migration was draining or copying.
    pub fn cancel_migration(&mut self) -> Option<MigrationId> {
        let migration = self.migration.as_mut()?;
        if migration.phase == MigrationPhase::Cancelling {
            return None;
        }
        migration.phase = MigrationPhase::Cancelling;
        Some(migration.id)
    }

    /// The cancelled worker of `id` is gone: reopen the job gate. `false` for any other id.
    pub fn worker_stopped(&mut self, id: MigrationId) -> bool {
        if self.migration.as_ref().is_some_and(|migration| {
            migration.id == id && migration.phase == MigrationPhase::Cancelling
        }) {
            self.migration = None;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_root_migration_keeps_the_old_root_and_reopens_the_job_gate() {
        let mut library = LibraryCoordinator::new("/library/old");
        let save = library.begin_job(JobKind::Save).expect("a save may start");

        // A migration pauses new jobs and waits for the save to drain before copying anything.
        let first = library.begin_migration("/library/new").expect("first migration");
        assert_eq!(library.begin_job(JobKind::Import), Err(Refused::Migrating));
        assert_eq!(library.begin_migration("/library/other"), Err(Refused::MigrationRunning));
        assert!(!library.drained(first), "the save still holds the old root");
        assert!(library.finish_job(save));
        assert!(library.drained(first));
        assert_eq!(library.begin_copy(first), Ok(()));
        assert!(!library.finish_job(save), "a job finishes exactly once");

        // The copy failed: the old root stays active and jobs may start again.
        assert_eq!(
            library.finish_migration(first, Err("disk full".into())),
            Some(MigrationOutcome::Retained { root: "/library/old".into(), reason: "disk full".into() }),
        );
        assert_eq!(library.root(), Path::new("/library/old"));
        assert_eq!(library.generation(), 1, "a failed migration never publishes a root");
        assert!(!library.migrating());
        let transfer = library.begin_job(JobKind::Transfer).expect("jobs resume after a retained root");

        // A synchronized retry publishes the new root exactly once, after the resumed work drains.
        let second = library.begin_migration("/library/new").expect("retry migration");
        assert!(!library.drained(second), "the resumed transfer must still drain");
        assert!(library.finish_job(transfer));
        assert!(library.drained(second));
        assert_eq!(library.begin_copy(second), Ok(()));
        assert_eq!(
            library.finish_migration(second, Ok(())),
            Some(MigrationOutcome::Published { root: "/library/new".into(), generation: 2 }),
        );
        assert_eq!(library.root(), Path::new("/library/new"));
        assert_eq!(library.generation(), 2);
        assert_eq!(library.begin_migration("/library/new"), Err(Refused::SameRoot));
        assert_eq!(library.finish_migration(second, Ok(())), None, "nothing is published twice");
        assert!(library.begin_job(JobKind::Catalog).is_ok());
    }

    #[test]
    fn a_copy_never_starts_before_the_old_root_drained() {
        let mut library = LibraryCoordinator::new("/library/old");
        let import = library.begin_job(JobKind::Import).expect("an import may start");
        let id = library.begin_migration("/library/new").expect("migration");

        // A completion for a copy that was never allowed to start cannot publish anything.
        assert_eq!(library.begin_copy(id), Err(Refused::NotDrained));
        assert_eq!(library.finish_migration(id, Ok(())), None, "a draining phase never publishes");
        assert_eq!(library.root(), Path::new("/library/old"));
        assert!(library.migrating(), "the ignored completion leaves the migration running");
        assert_eq!(library.migration_id(), Some(id));

        // Only the drained transition enters the copy phase.
        assert!(library.finish_job(import));
        assert!(library.drained(id));
        assert_eq!(library.begin_copy(id), Ok(()));
        assert!(!library.drained(id), "a copying migration is no longer draining");
        assert_eq!(library.begin_copy(id), Err(Refused::NotCopying));
        assert_eq!(
            library.finish_migration(id, Ok(())),
            Some(MigrationOutcome::Published { root: "/library/new".into(), generation: 2 }),
        );
    }

    #[test]
    fn a_cancelled_copy_cannot_publish_a_later_migration_target() {
        let mut library = LibraryCoordinator::new("/library/old");
        let to_b = library.begin_migration("/library/b").expect("migration to B");

        // Cancelling keeps the gate closed: the worker may still write to either root.
        assert_eq!(library.cancel_migration(), Some(to_b));
        assert_eq!(library.cancel_migration(), None, "cancelling twice changes nothing");
        assert_eq!(library.begin_job(JobKind::Save), Err(Refused::Migrating));
        assert_eq!(library.begin_migration("/library/c"), Err(Refused::MigrationRunning));
        assert!(
            !library.worker_stopped(MigrationId(to_b.get() + 1)),
            "only the cancelled operation may open the gate"
        );

        // Once B's worker is gone, a migration to C may start and copy.
        assert!(library.worker_stopped(to_b));
        let reopened = library.begin_job(JobKind::Save).expect("the job gate reopened");
        assert!(library.finish_job(reopened));
        let to_c = library.begin_migration("/library/c").expect("migration to C");
        assert_ne!(to_c, to_b, "every migration has its own operation id");
        assert!(library.drained(to_c));
        assert_eq!(library.begin_copy(to_c), Ok(()));

        // B's delayed success arrives while C copies: it belongs to the cancelled operation and
        // must neither publish C nor stop it.
        assert_eq!(library.finish_migration(to_b, Ok(())), None, "a stale completion is ignored");
        assert_eq!(library.root(), Path::new("/library/old"));
        assert_eq!(library.migration_id(), Some(to_c));
        assert_eq!(
            library.finish_migration(to_c, Ok(())),
            Some(MigrationOutcome::Published { root: "/library/c".into(), generation: 2 }),
        );
        assert_eq!(library.root(), Path::new("/library/c"));
    }

    #[test]
    fn a_cancelled_workers_late_result_only_opens_the_gate() {
        let mut library = LibraryCoordinator::new("/library/old");
        let id = library.begin_migration("/library/new").expect("migration");
        assert_eq!(library.begin_copy(id), Ok(()));
        assert_eq!(library.cancel_migration(), Some(id));

        // The worker reports success after the cancel: the copy is not adopted, but its exit opens
        // the gate so the next migration can start from a clean root.
        assert_eq!(library.finish_migration(id, Ok(())), None);
        assert_eq!(library.root(), Path::new("/library/old"));
        assert_eq!(library.generation(), 1);
        assert!(!library.migrating());
        assert_eq!(library.begin_job(JobKind::Catalog).map(|_| ()), Ok(()));
    }
}
