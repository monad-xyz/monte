//! One writer per archive tree.
//!
//! Recording and a backfill that both point `MARKET_DATA_ROOT` at the same venue
//! race: they publish the same windows, and the loser reports "the existing
//! file has different rows" long after the real mistake, which reads like
//! corrupted data rather than a second process. The sanctioned backfill path
//! avoids this by writing to its own staging root and promoting afterwards,
//! but nothing enforced that -- a binary pointed at the live tree simply wrote
//! there.
//!
//! An exclusive `flock` on the venue directory makes the discipline binding.
//! It also covers what staging cannot: a duplicate recording of one venue, which
//! shares the live tree by definition.
use crate::process_lock::{self, LockError};
use anyhow::{Context, Result, bail};
use std::{
    fs::{self, DirBuilder, File},
    os::unix::fs::DirBuilderExt,
    path::Path,
};

const LOCK_FILE: &str = ".writer.lock";

fn ensure_dir(dir: &Path) -> Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true).mode(0o755);
    builder
        .create(dir)
        .with_context(|| format!("failed to create {}", dir.display()))
}

/// Claim `dir` for this process, failing if another writer already holds it.
///
/// Call once at startup, after the archive root is resolved, and never from a
/// path that runs again (such as a config reload): a second claim from this
/// process conflicts with its own lock. Readers and replay never call this:
/// the lock is about who may publish.
pub fn claim(dir: &Path) -> Result<()> {
    process_lock::hold_for_process(acquire(dir)?)
}

/// Claim one category of a venue that records each category in its own
/// process, such as Binance spot beside Binance USD-M.
///
/// Takes the category directory exclusively, so a second writer of the
/// category fails, and the venue lock shared, so category writers coexist
/// while a whole-venue writer ([`claim`]) still conflicts with all of them.
/// Call once at startup per category this process records.
pub fn claim_category(venue_dir: &Path, category: &str) -> Result<()> {
    // The category first, so the venue lock is never held shared by a writer
    // that has yet to name itself in a category lock.
    process_lock::hold_for_process(acquire(&venue_dir.join(category))?)?;
    process_lock::hold_for_process(acquire_shared(venue_dir)?)
}

fn acquire_shared(dir: &Path) -> Result<File> {
    ensure_dir(dir)?;
    match process_lock::try_shared(&dir.join(LOCK_FILE)) {
        Ok(file) => Ok(file),
        Err(LockError::Other(error)) => Err(error),
        Err(LockError::Held { holder }) => bail!(
            "{} is being written whole by {holder}, so no category of it can be recorded \
             beside it. Stop that writer first.",
            dir.display(),
        ),
    }
}

/// Take the lock and return the open file. The caller decides how long it
/// lives; [`claim`] keeps it for the process.
fn acquire(dir: &Path) -> Result<File> {
    ensure_dir(dir)?;
    match process_lock::try_exclusive(&dir.join(LOCK_FILE)) {
        Ok(file) => Ok(file),
        Err(LockError::Other(error)) => Err(error),
        Err(LockError::Held { holder }) => bail!(
            "{} is already being written by {}. Two writers on one archive publish the \
             same windows and corrupt each other. Run a backfill against its own staging root \
             and promote it afterwards, or stop the other writer first.",
            dir.display(),
            category_holders(dir).unwrap_or(holder),
        ),
    }
}

/// Name the category writers holding `dir`, for the message above. They hold
/// it shared and so record themselves only in their own category locks
/// ([`claim_category`]); the record in `dir`'s own lock is whatever
/// whole-venue writer last held it, which may be long gone. `None` when no
/// category of `dir` is being written, which leaves that record as the only
/// name there is.
fn category_holders(dir: &Path) -> Option<String> {
    let mut holders = fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| {
            let holder = process_lock::exclusive_holder(&entry.path().join(LOCK_FILE))?;
            Some(format!(
                "{holder} recording {}",
                entry.file_name().to_string_lossy()
            ))
        })
        .collect::<Vec<_>>();
    if holders.is_empty() {
        return None;
    }
    holders.sort();
    Some(holders.join(", "))
}

#[cfg(test)]
#[path = "archive_lock_tests.rs"]
mod tests;
