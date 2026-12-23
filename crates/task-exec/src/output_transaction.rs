//! Replacing a workspace's task outputs so that a crash or a second writer
//! cannot leave them half-replaced.
//!
//! A task's outputs land in the workspace by moving the old ones into a backup
//! beside it, moving the new ones in, and discarding the backup. Two things
//! can go wrong in the middle of that:
//!
//! - Another writer, a second cuenv process or a second task with overlapping
//!   outputs, runs the same steps at the same time. Each could back up what
//!   the other just installed, and the workspace would end up with some files
//!   from one and some from the other. A lock per workspace, held in the cache
//!   root, makes the writers take turns.
//! - The process dies after the old outputs moved into the backup and before
//!   the new ones are in. The old outputs are then in a scratch directory
//!   nobody will look at. A journal in the backup records each move before it
//!   happens; the next writer reads a journal that was never completed and
//!   puts everything back as it was.
//!
//! Only a writer holding the lock reads journals, and a journal is only ever
//! written under the lock, so a journal found there belongs to a writer that
//! is gone.

use cuenv_core::{Error, Result};
use cuenv_vcs::SCRATCH_PREFIX;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use super::exec_root::{
    ScratchDir, backup_owned_output, install_staged_output, remove_existing, rollback_outputs,
    safe_join, secure_destination,
};

/// Name of the journal inside a backup directory.
const JOURNAL: &str = "journal";

/// One step of a replacement, written before it is taken.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "lowercase")]
enum Step {
    /// The path at `path` moves into the backup.
    Backup { path: String },
    /// A new path is moved in at `path`.
    Install { path: String },
    /// Everything is in place; the backup is only waiting to be discarded.
    Done,
}

/// The turn to replace the outputs of one workspace.
#[derive(Debug)]
pub struct OutputLock {
    _file: File,
}

impl OutputLock {
    /// Wait for the turn of the writers of `workdir`, whose lock lives under
    /// `cache_root`. The lock is released when this value is dropped, and by
    /// the operating system if the process dies.
    pub fn acquire(cache_root: &Path, workdir: &Path) -> Result<Self> {
        let directory = cache_root.join("output-locks");
        std::fs::create_dir_all(&directory).map_err(|e| {
            Error::io_with_path("create output lock directory", directory.clone(), e)
        })?;
        let name = hex::encode(Sha256::digest(workdir.to_string_lossy().as_bytes()));
        let path = directory.join(name);
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|e| Error::io_with_path("open output lock", path.clone(), e))?;
        file.lock()
            .map_err(|e| Error::io_with_path("take the output lock", path, e))?;
        Ok(Self { _file: file })
    }
}

/// A replacement in progress: the backup of what is being replaced, a journal
/// of the moves made, and what has to move back if it fails.
pub struct Transaction {
    backup: ScratchDir,
    journal: File,
    installed: Vec<PathBuf>,
    backed_up: Vec<(PathBuf, PathBuf)>,
}

impl Transaction {
    /// Start a replacement in `workdir`.
    pub fn begin(workdir: &Path) -> Result<Self> {
        let backup = ScratchDir::create(workdir)?;
        let path = backup.path().join(JOURNAL);
        let journal = File::create(&path)
            .map_err(|e| Error::io_with_path("create output journal", path, e))?;
        Ok(Self {
            backup,
            journal,
            installed: Vec::new(),
            backed_up: Vec::new(),
        })
    }

    /// Move what is at `relative` into the backup, if anything is.
    pub fn back_up(&mut self, workdir: &Path, relative: &Path) -> Result<()> {
        self.record(&Step::Backup {
            path: utf8(relative)?,
        })?;
        if let Some(moved) = backup_owned_output(self.backup.path(), workdir, relative)? {
            self.backed_up.push(moved);
        }
        Ok(())
    }

    /// Move the staged output at `relative` into place.
    pub fn install(&mut self, staging: &Path, workdir: &Path, relative: &Path) -> Result<()> {
        self.record(&Step::Install {
            path: utf8(relative)?,
        })?;
        let destination = install_staged_output(staging, workdir, relative)?;
        self.installed.push(destination);
        Ok(())
    }

    /// Mark the replacement complete and discard the backup.
    pub fn complete(mut self) -> Result<()> {
        self.record(&Step::Done)
    }

    /// Put everything back as it was before the replacement began.
    pub fn roll_back(self) {
        rollback_outputs(&self.installed, &self.backed_up);
    }

    fn record(&mut self, step: &Step) -> Result<()> {
        let mut line = serde_json::to_vec(step)
            .map_err(|e| Error::configuration(format!("encode output journal: {e}")))?;
        line.push(b'\n');
        self.journal
            .write_all(&line)
            .and_then(|()| self.journal.sync_data())
            .map_err(|e| {
                Error::io_with_path("write output journal", self.backup.path().join(JOURNAL), e)
            })
    }
}

fn utf8(relative: &Path) -> Result<String> {
    relative.to_str().map(str::to_owned).ok_or_else(|| {
        Error::configuration(format!("output path {} is not UTF-8", relative.display()))
    })
}

/// Undo every replacement in `workdir` that a writer began and never finished.
///
/// The caller holds the workspace's [`OutputLock`], so a journal found here
/// was left by a writer that died. A finished one is only discarded. An
/// unfinished one is rolled back: what it installed is removed and what it
/// moved aside is moved back. Trouble is logged and never stops the writer
/// that is cleaning up: a backup that cannot be restored stays where it is.
pub fn recover_interrupted(workdir: &Path) {
    let Ok(entries) = std::fs::read_dir(workdir) else {
        return;
    };
    for entry in entries.flatten() {
        let scratch = entry.path();
        let named = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(SCRATCH_PREFIX));
        if !named {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(scratch.join(JOURNAL)) else {
            continue;
        };
        // A write cut short leaves a last line that does not parse; it never
        // took effect, because a step is journaled before it is taken.
        let steps: Vec<Step> = text
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        if steps.contains(&Step::Done) {
            discard(&scratch);
            continue;
        }
        if roll_back_journal(workdir, &scratch, &steps) {
            tracing::warn!(
                backup = %scratch.display(),
                "a task run was interrupted while replacing its outputs; restored the previous ones"
            );
            discard(&scratch);
        }
    }
}

/// Undo `steps`; whether everything moved aside is back.
fn roll_back_journal(workdir: &Path, scratch: &Path, steps: &[Step]) -> bool {
    for step in steps.iter().rev() {
        if let Step::Install { path } = step
            && let Ok(destination) = secure_destination(workdir, Path::new(path))
            && let Err(error) = remove_existing(&destination)
        {
            tracing::error!(path = %destination.display(), %error, "could not remove a half-installed output");
            return false;
        }
    }
    let mut restored = true;
    for step in steps.iter().rev() {
        let Step::Backup { path } = step else {
            continue;
        };
        let (Ok(saved), Ok(destination)) = (
            safe_join(scratch, Path::new(path)),
            secure_destination(workdir, Path::new(path)),
        ) else {
            continue;
        };
        if std::fs::symlink_metadata(&saved).is_err() {
            continue;
        }
        if let Some(parent) = destination.parent()
            && let Err(error) = std::fs::create_dir_all(parent)
        {
            tracing::error!(path = %parent.display(), %error, "could not recreate an output's parent");
            restored = false;
            continue;
        }
        if let Err(error) = std::fs::rename(&saved, &destination) {
            tracing::error!(from = %saved.display(), to = %destination.display(), %error, "could not restore an output");
            restored = false;
        }
    }
    restored
}

fn discard(scratch: &Path) {
    if let Err(error) = std::fs::remove_dir_all(scratch) {
        tracing::warn!(path = %scratch.display(), %error, "could not remove an old backup");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use tempfile::TempDir;

    fn leftovers(workdir: &Path) -> Vec<String> {
        std::fs::read_dir(workdir)
            .unwrap()
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| name.starts_with(SCRATCH_PREFIX))
            .collect()
    }

    /// A staged replacement of `dist/a.txt` and `dist/b.txt` holding `text`.
    fn stage(workdir: &Path, text: &str) -> ScratchDir {
        let staging = ScratchDir::create(workdir).unwrap();
        std::fs::create_dir_all(staging.path().join("dist")).unwrap();
        std::fs::write(staging.path().join("dist/a.txt"), text).unwrap();
        std::fs::write(staging.path().join("dist/b.txt"), text).unwrap();
        staging
    }

    fn outputs() -> Vec<PathBuf> {
        vec![PathBuf::from("dist/a.txt"), PathBuf::from("dist/b.txt")]
    }

    #[test]
    fn writers_with_overlapping_outputs_take_turns() {
        let tmp = TempDir::new().unwrap();
        let workdir = tmp.path().join("work");
        let cache = tmp.path().join("cache");
        std::fs::create_dir_all(workdir.join("dist")).unwrap();
        std::fs::write(workdir.join("dist/a.txt"), "original").unwrap();
        std::fs::write(workdir.join("dist/b.txt"), "original").unwrap();

        let writers = 8;
        for _round in 0..20 {
            let barrier = Arc::new(Barrier::new(writers));
            let handles: Vec<_> = (0..writers)
                .map(|writer| {
                    let (workdir, cache, barrier) =
                        (workdir.clone(), cache.clone(), Arc::clone(&barrier));
                    std::thread::spawn(move || {
                        let staging = stage(&workdir, &format!("writer {writer}"));
                        barrier.wait();
                        super::super::exec_root::commit_staged_outputs(
                            staging.path(),
                            &workdir,
                            super::super::exec_root::OutputPaths {
                                resolved: &outputs(),
                                existing: &outputs(),
                                cache_root: &cache,
                            },
                        )
                    })
                })
                .collect();
            for handle in handles {
                handle.join().unwrap().unwrap();
            }
            let a = std::fs::read_to_string(workdir.join("dist/a.txt")).unwrap();
            let b = std::fs::read_to_string(workdir.join("dist/b.txt")).unwrap();
            assert_eq!(a, b, "one writer's whole set, never a mix");
            assert!(a.starts_with("writer "), "{a}");
            assert_eq!(leftovers(&workdir), Vec::<String>::new());
        }
    }

    #[test]
    fn an_interrupted_replacement_is_rolled_back() {
        let tmp = TempDir::new().unwrap();
        let workdir = tmp.path().join("work");
        std::fs::create_dir_all(workdir.join("dist")).unwrap();
        std::fs::write(workdir.join("dist/a.txt"), "original a").unwrap();
        std::fs::write(workdir.join("dist/b.txt"), "original b").unwrap();
        let staging = stage(&workdir, "new");

        // The writer backs everything up, installs one new output, and dies.
        let mut transaction = Transaction::begin(&workdir).unwrap();
        for relative in outputs() {
            transaction.back_up(&workdir, &relative).unwrap();
        }
        transaction
            .install(staging.path(), &workdir, &outputs()[0])
            .unwrap();
        assert!(!workdir.join("dist/b.txt").exists(), "b is in the backup");
        std::mem::forget(transaction);

        recover_interrupted(&workdir);

        assert_eq!(
            std::fs::read_to_string(workdir.join("dist/a.txt")).unwrap(),
            "original a"
        );
        assert_eq!(
            std::fs::read_to_string(workdir.join("dist/b.txt")).unwrap(),
            "original b"
        );
        assert_eq!(leftovers(&workdir), vec![staging_name(&staging)]);
    }

    #[test]
    fn a_replacement_that_finished_is_kept() {
        let tmp = TempDir::new().unwrap();
        let workdir = tmp.path().join("work");
        std::fs::create_dir_all(workdir.join("dist")).unwrap();
        std::fs::write(workdir.join("dist/a.txt"), "original a").unwrap();
        let staging = stage(&workdir, "new");

        let mut transaction = Transaction::begin(&workdir).unwrap();
        transaction.back_up(&workdir, &outputs()[0]).unwrap();
        transaction
            .install(staging.path(), &workdir, &outputs()[0])
            .unwrap();
        // Dies after the last step, before the backup is discarded.
        let finished = transaction.record(&Step::Done);
        finished.unwrap();
        std::mem::forget(transaction);

        recover_interrupted(&workdir);

        assert_eq!(
            std::fs::read_to_string(workdir.join("dist/a.txt")).unwrap(),
            "new"
        );
        assert_eq!(leftovers(&workdir), vec![staging_name(&staging)]);
    }

    #[test]
    fn the_next_writer_recovers_before_it_replaces_anything() {
        let tmp = TempDir::new().unwrap();
        let workdir = tmp.path().join("work");
        let cache = tmp.path().join("cache");
        std::fs::create_dir_all(workdir.join("dist")).unwrap();
        std::fs::write(workdir.join("dist/a.txt"), "original a").unwrap();
        std::fs::write(workdir.join("dist/b.txt"), "original b").unwrap();

        let mut transaction = Transaction::begin(&workdir).unwrap();
        for relative in outputs() {
            transaction.back_up(&workdir, &relative).unwrap();
        }
        std::mem::forget(transaction);

        // A later run owns only `dist/a.txt`. Without recovery `dist/b.txt`
        // would stay in an old scratch directory forever.
        let staging = ScratchDir::create(&workdir).unwrap();
        std::fs::create_dir_all(staging.path().join("dist")).unwrap();
        std::fs::write(staging.path().join("dist/a.txt"), "fresh a").unwrap();
        super::super::exec_root::commit_staged_outputs(
            staging.path(),
            &workdir,
            super::super::exec_root::OutputPaths {
                resolved: &[PathBuf::from("dist/a.txt")],
                existing: &[PathBuf::from("dist/a.txt")],
                cache_root: &cache,
            },
        )
        .unwrap();

        assert_eq!(
            std::fs::read_to_string(workdir.join("dist/a.txt")).unwrap(),
            "fresh a"
        );
        assert_eq!(
            std::fs::read_to_string(workdir.join("dist/b.txt")).unwrap(),
            "original b",
            "what the dead writer moved aside came back"
        );
    }

    fn staging_name(staging: &ScratchDir) -> String {
        staging
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned()
    }
}
