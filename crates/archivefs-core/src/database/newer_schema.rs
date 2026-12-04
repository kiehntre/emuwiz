//! Reading a library database made by a newer EmuWiz.
//!
//! A build that meets a schema newer than any it knows cannot tell, from the
//! number alone, whether it can still read that database correctly. The
//! newer build has to say so. It does, in the migration ledger it already
//! keeps: from schema 31 on, every migration's description ends with
//! [`MIN_READER_TAG`] and a schema number, the **minimum reader**: the oldest
//! schema whose EmuWiz can still read a database at this version safely
//! (the migration only added things an older reader does not look at). A
//! migration that changes or removes anything older builds read names its
//! own version, so no older build reads past it.
//!
//! The rule, for a database at schema `V` newer than this build's `L`:
//!
//! - the ledger must hold this build's own migrations with this build's
//!   descriptions (the same lineage, [`super::verify_migration_lineage`]);
//! - the ledger row for `V` must carry the tag, and its minimum reader must
//!   be at or below `L`.
//!
//! Then, and only then, [`super::Database::open_read_only`] opens it, with
//! SQLite's read-only flag and `query_only` on. Every write-capable open
//! (`open_or_create`, `open_existing`, the protected upgrade) still refuses
//! it: they never migrate, downgrade or write a newer database. A row with
//! no tag (any migration written before this rule) means "not readable".
//!
//! Builds from before this rule (schema 30 and older, including installs
//! made before it existed) cannot learn it: they keep refusing every newer
//! database.

use rusqlite::Connection;

use super::{Migration, latest_known_version, verify_migration_lineage};
use crate::{ArchiveFsError, Result};

/// Ends the description of every migration from schema 31 on, followed by
/// the minimum reader's schema number and `]`.
pub(super) const MIN_READER_TAG: &str = " [min reader schema ";

/// The first schema whose migration must declare its minimum reader
/// (checked by a test over the migration list).
#[cfg(test)]
pub(super) const DECLARED_FROM_VERSION: i64 = 31;

/// The minimum reader a migration description declares, if it declares one.
pub(super) fn declared_min_reader(description: &str) -> Option<i64> {
    let (_, tail) = description.rsplit_once(MIN_READER_TAG)?;
    let digits = tail.strip_suffix(']')?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Why this build may not read a database at `version`, which is newer
/// than every migration in `migrations`; `None` when it may (read, never
/// write). Reads the ledger only.
fn why_not_readable(
    connection: &Connection,
    version: i64,
    migrations: &[Migration],
) -> Option<String> {
    if version <= latest_known_version(migrations) {
        return Some("is not newer after all".to_string());
    }
    // The database must have grown from this build's own schema.
    if let Err(error) = verify_migration_lineage(connection, migrations) {
        return Some(format!(
            "did not grow from this EmuWiz's own schema ({error})"
        ));
    }
    let description: Option<String> = match connection.query_row(
        "SELECT description FROM schema_migrations WHERE version = ?1",
        [version],
        |row| row.get(0),
    ) {
        Ok(description) => Some(description),
        Err(rusqlite::Error::QueryReturnedNoRows) => None,
        Err(error) => return Some(format!("its migration record could not be read ({error})")),
    };
    match description.as_deref().and_then(declared_min_reader) {
        Some(min_reader) if min_reader <= latest_known_version(migrations) => None,
        Some(min_reader) => Some(format!(
            "needs at least schema {min_reader} to be read correctly"
        )),
        None => Some("does not say that older versions can read it".to_string()),
    }
}

fn refusal(version: i64, latest: i64, why: &str) -> String {
    format!(
        "this library database was made by a newer EmuWiz (schema {version}; this EmuWiz \
         knows schema {latest}) and {why}. Nothing was changed; open it with the newer EmuWiz."
    )
}

/// `Ok(())` when this build may read (never write) a database at `version`,
/// newer than every migration in `migrations`; otherwise why not, in plain
/// words. Reads the ledger only; never writes.
pub(super) fn check_readable(
    connection: &Connection,
    version: i64,
    migrations: &[Migration],
) -> Result<()> {
    match why_not_readable(connection, version, migrations) {
        None => Ok(()),
        Some(why) => Err(ArchiveFsError::Database(refusal(
            version,
            latest_known_version(migrations),
            &why,
        ))),
    }
}

/// Words for a write-capable open of a newer database: it is refused either
/// way, and this says whether this build could at least show it.
pub(super) fn write_refusal(
    connection: &Connection,
    version: i64,
    migrations: &[Migration],
) -> String {
    let latest = latest_known_version(migrations);
    match why_not_readable(connection, version, migrations) {
        None => format!(
            "this library database was made by a newer EmuWiz (schema {version}; this EmuWiz \
             knows schema {latest}). This EmuWiz can show it but not change it: nothing can be \
             scanned, renamed, upgraded or saved into it here. Nothing was changed."
        ),
        Some(why) => refusal(version, latest, &why),
    }
}
