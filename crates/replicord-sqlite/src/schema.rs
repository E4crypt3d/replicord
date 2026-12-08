use rusqlite::{Connection, OptionalExtension};
use sha2::{Digest, Sha256};

use replicord_core::{PeerId, VersionVector, WIRE_VERSION};

use crate::error::{Error, Result};

/// On-disk layout version of the replication metadata tables.
pub const METADATA_SCHEMA_VERSION: i64 = 5;

const DDL: &str = r#"
CREATE TABLE IF NOT EXISTS _replicord_state (
    id              INTEGER PRIMARY KEY CHECK (id = 0),
    peer_id         BLOB    NOT NULL CHECK (length(peer_id) = 32),
    schema_version  INTEGER NOT NULL,
    protocol_version INTEGER NOT NULL,
    lamport         INTEGER NOT NULL DEFAULT 0 CHECK (lamport >= 0)
) STRICT;

CREATE TABLE IF NOT EXISTS _replicord_clock (
    origin_id BLOB    PRIMARY KEY CHECK (length(origin_id) = 32),
    applied   INTEGER NOT NULL CHECK (applied >= 0)
) STRICT;

CREATE TABLE IF NOT EXISTS _replicord_ops (
    local_seq   INTEGER PRIMARY KEY AUTOINCREMENT,
    origin_id   BLOB    NOT NULL CHECK (length(origin_id) = 32),
    counter     INTEGER NOT NULL CHECK (counter > 0),
    lamport     INTEGER NOT NULL CHECK (lamport > 0),
    table_name  TEXT    NOT NULL,
    pk          BLOB    NOT NULL,
    kind        INTEGER NOT NULL CHECK (kind IN (1, 2, 3)),
    column_name TEXT,
    before_val  BLOB,
    after_val   BLOB,
    status      INTEGER NOT NULL CHECK (status IN (0, 1, 2)),
    UNIQUE (origin_id, counter)
) STRICT;

CREATE TABLE IF NOT EXISTS _replicord_op_deps (
    origin_id  BLOB    NOT NULL,
    counter    INTEGER NOT NULL,
    dep_origin BLOB    NOT NULL,
    dep_counter INTEGER NOT NULL,
    PRIMARY KEY (origin_id, counter, dep_origin)
) STRICT;

CREATE TABLE IF NOT EXISTS _replicord_pending (
    origin_id BLOB    NOT NULL,
    counter   INTEGER NOT NULL,
    op        BLOB    NOT NULL,
    PRIMARY KEY (origin_id, counter)
) STRICT;

CREATE TABLE IF NOT EXISTS _replicord_conflicts (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    op_origin   BLOB    NOT NULL,
    op_counter  INTEGER NOT NULL,
    table_name  TEXT    NOT NULL,
    pk          BLOB    NOT NULL,
    column_name TEXT,
    reason      TEXT    NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS _replicord_tables (
    table_name  TEXT PRIMARY KEY,
    columns     BLOB NOT NULL,
    pk_columns  BLOB NOT NULL,
    fingerprint BLOB NOT NULL,
    policy      BLOB NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS _replicord_peers (
    peer_id    BLOB    PRIMARY KEY CHECK (length(peer_id) = 32),
    applied    BLOB    NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS _replicord_gc (
    origin_id      BLOB    PRIMARY KEY CHECK (length(origin_id) = 32),
    pruned_through INTEGER NOT NULL CHECK (pruned_through >= 0)
) STRICT;

CREATE TABLE IF NOT EXISTS _replicord_baseline (
    id          INTEGER PRIMARY KEY CHECK (id = 0),
    snapshot_id BLOB    NOT NULL CHECK (length(snapshot_id) = 32),
    source      BLOB    NOT NULL CHECK (length(source) = 32),
    base        BLOB    NOT NULL,
    lamport     INTEGER NOT NULL CHECK (lamport >= 0)
) STRICT;

CREATE TABLE IF NOT EXISTS _replicord_baseline_presence (
    table_name TEXT    NOT NULL,
    pk         BLOB    NOT NULL,
    kind       INTEGER NOT NULL,
    lamport    INTEGER NOT NULL,
    origin_id  BLOB    NOT NULL CHECK (length(origin_id) = 32),
    counter    INTEGER NOT NULL,
    PRIMARY KEY (table_name, pk)
) STRICT;

CREATE TABLE IF NOT EXISTS _replicord_baseline_column (
    table_name  TEXT    NOT NULL,
    pk          BLOB    NOT NULL,
    column_name TEXT    NOT NULL,
    lamport     INTEGER NOT NULL,
    origin_id   BLOB    NOT NULL CHECK (length(origin_id) = 32),
    counter     INTEGER NOT NULL,
    PRIMARY KEY (table_name, pk, column_name)
) STRICT;
"#;

fn migrate(conn: &Connection, from: i64) -> Result<()> {
    let mut version = from;
    while version < METADATA_SCHEMA_VERSION {
        match version {
            1 => {
                let tx = conn.unchecked_transaction()?;
                tx.execute_batch("ALTER TABLE _replicord_tables ADD COLUMN policy BLOB")?;
                let default_policy = postcard::to_allocvec(&crate::policy::TablePolicy::default())?;
                tx.execute("UPDATE _replicord_tables SET policy = ?1", [default_policy])?;
                tx.execute("UPDATE _replicord_state SET schema_version = 2", [])?;
                tx.commit()?;
                version = 2;
            }
            2 => {
                let tx = conn.unchecked_transaction()?;
                tx.execute_batch(
                    "ALTER TABLE _replicord_state ADD COLUMN lamport INTEGER NOT NULL DEFAULT 0",
                )?;
                tx.execute(
                    "UPDATE _replicord_state
                     SET lamport = COALESCE((SELECT MAX(lamport) FROM _replicord_ops), 0)
                     WHERE id = 0",
                    [],
                )?;
                tx.execute("UPDATE _replicord_state SET schema_version = 3", [])?;
                tx.commit()?;
                version = 3;
            }
            3 => {
                let tx = conn.unchecked_transaction()?;
                tx.execute_batch(
                    "CREATE TABLE IF NOT EXISTS _replicord_gc (
                         origin_id      BLOB    PRIMARY KEY CHECK (length(origin_id) = 32),
                         pruned_through INTEGER NOT NULL CHECK (pruned_through >= 0)
                     ) STRICT;
                     UPDATE _replicord_state SET schema_version = 4 WHERE id = 0;",
                )?;
                tx.commit()?;
                version = 4;
            }
            4 => {
                let tx = conn.unchecked_transaction()?;
                tx.execute_batch(
                    "CREATE TABLE IF NOT EXISTS _replicord_baseline (
                         id          INTEGER PRIMARY KEY CHECK (id = 0),
                         snapshot_id BLOB    NOT NULL CHECK (length(snapshot_id) = 32),
                         source      BLOB    NOT NULL CHECK (length(source) = 32),
                         base        BLOB    NOT NULL,
                         lamport     INTEGER NOT NULL CHECK (lamport >= 0)
                     ) STRICT;
                     CREATE TABLE IF NOT EXISTS _replicord_baseline_presence (
                         table_name TEXT    NOT NULL,
                         pk         BLOB    NOT NULL,
                         kind       INTEGER NOT NULL,
                         lamport    INTEGER NOT NULL,
                         origin_id  BLOB    NOT NULL CHECK (length(origin_id) = 32),
                         counter    INTEGER NOT NULL,
                         PRIMARY KEY (table_name, pk)
                     ) STRICT;
                     CREATE TABLE IF NOT EXISTS _replicord_baseline_column (
                         table_name  TEXT    NOT NULL,
                         pk          BLOB    NOT NULL,
                         column_name TEXT    NOT NULL,
                         lamport     INTEGER NOT NULL,
                         origin_id   BLOB    NOT NULL CHECK (length(origin_id) = 32),
                         counter     INTEGER NOT NULL,
                         PRIMARY KEY (table_name, pk, column_name)
                     ) STRICT;
                     UPDATE _replicord_state SET schema_version = 5 WHERE id = 0;",
                )?;
                tx.commit()?;
                version = 5;
            }
            other => return Err(Error::MetadataUnsupported { found: other }),
        }
    }
    Ok(())
}

/// The applied clock and the operation log must agree: every origin's applied
/// prefix must be the newest operation in the log, and every origin in the log
/// must have a clock row. A restored-from-backup database can violate this,
/// because its counters and log can come from different points in time.
pub(crate) fn load_baseline_base(conn: &Connection) -> Result<Option<VersionVector>> {
    let encoded: Option<Vec<u8>> = conn
        .query_row(
            "SELECT base FROM _replicord_baseline WHERE id = 0",
            [],
            |row| row.get(0),
        )
        .optional()?;
    encoded
        .map(|bytes| {
            postcard::from_bytes::<VersionVector>(&bytes)
                .map_err(|error| Error::CorruptMetadata(format!("snapshot base: {error}")))
        })
        .transpose()
}

pub fn verify_clock_against_log(conn: &Connection) -> Result<()> {
    let baseline = load_baseline_base(conn)?;
    let mut statement = conn.prepare(
        "SELECT c.origin_id, c.applied,
                COALESCE((SELECT MAX(o.counter) FROM _replicord_ops o
                          WHERE o.origin_id = c.origin_id), 0)
         FROM _replicord_clock c",
    )?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, Vec<u8>>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (origin, applied, logged) in rows {
        let origin = decode_peer_id(&origin)?;
        let applied = u64::try_from(applied)
            .map_err(|_| Error::CorruptMetadata("negative applied prefix".into()))?;
        let logged = u64::try_from(logged)
            .map_err(|_| Error::CorruptMetadata("negative logged counter".into()))?;
        if applied != logged {
            let covered = baseline
                .as_ref()
                .is_some_and(|base| applied <= base.get(&origin) && logged <= applied);
            if !covered {
                return Err(Error::CounterRegression {
                    origin: origin.to_hex(),
                    clock: applied,
                    logged,
                });
            }
        }
    }

    let missing: Option<Vec<u8>> = conn
        .query_row(
            "SELECT o.origin_id FROM _replicord_ops o
             LEFT JOIN _replicord_clock c ON c.origin_id = o.origin_id
             WHERE c.origin_id IS NULL LIMIT 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(origin) = missing {
        let origin = decode_peer_id(&origin)?;
        return Err(Error::CounterRegression {
            origin: origin.to_hex(),
            clock: 0,
            logged: 1,
        });
    }
    Ok(())
}

/// The winner index is only needed when at least one table resolves conflicts.
/// Keeping it out of report-only databases avoids a large index write on every
/// captured operation.
pub fn ensure_winner_index(conn: &Connection, needed: bool) -> Result<()> {
    if needed {
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS _replicord_ops_winner
             ON _replicord_ops(table_name, pk, lamport DESC, origin_id DESC, counter DESC)",
        )?;
    } else {
        conn.execute_batch("DROP INDEX IF EXISTS _replicord_ops_winner")?;
    }
    Ok(())
}

pub fn metadata_exists(conn: &Connection) -> Result<bool> {
    let exists: Option<String> = conn
        .query_row(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = '_replicord_state'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    Ok(exists.is_some())
}

/// Create or upgrade the replication metadata schema.
///
/// This is forward-only. A database written by a newer build is rejected with
/// a typed error instead of being modified.
pub fn initialize(conn: &Connection, peer_id: PeerId) -> Result<()> {
    if !metadata_exists(conn)? {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(DDL)?;
        tx.execute(
            "INSERT INTO _replicord_state(id, peer_id, schema_version, protocol_version, lamport)
             VALUES (0, ?1, ?2, ?3, 0)",
            rusqlite::params![
                peer_id.as_bytes().as_slice(),
                METADATA_SCHEMA_VERSION,
                WIRE_VERSION as i64
            ],
        )?;
        tx.execute(
            "INSERT INTO _replicord_clock(origin_id, applied) VALUES (?1, 0)",
            [peer_id.as_bytes().as_slice()],
        )?;
        tx.commit()?;
        return Ok(());
    }

    let (stored_peer, version): (Vec<u8>, i64) = conn.query_row(
        "SELECT peer_id, schema_version FROM _replicord_state WHERE id = 0",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;

    if version > METADATA_SCHEMA_VERSION {
        return Err(Error::MetadataTooNew {
            found: version,
            supported: METADATA_SCHEMA_VERSION,
        });
    }
    // Reject a mismatched identity before migrating: a refused open must not
    // modify the database it refuses.
    let stored_peer = decode_peer_id(&stored_peer)?;
    if stored_peer != peer_id {
        return Err(Error::PeerIdentityMismatch {
            stored: stored_peer.to_hex(),
            configured: peer_id.to_hex(),
        });
    }
    if version < METADATA_SCHEMA_VERSION {
        migrate(conn, version)?;
    }
    conn.execute_batch(DDL)?;
    let has_own_clock: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM _replicord_clock WHERE origin_id = ?1)",
        [peer_id.as_bytes().as_slice()],
        |row| row.get(0),
    )?;
    if !has_own_clock {
        conn.execute(
            "INSERT INTO _replicord_clock(origin_id, applied) VALUES (?1, 0)",
            [peer_id.as_bytes().as_slice()],
        )?;
    }
    Ok(())
}

/// Clear all replication history while keeping user data, registered tables,
/// triggers, and the replica identity.
///
/// This is a recovery operation for a database whose metadata was restored
/// from a different point in time than its data. It is destructive to
/// replication history: peers must still hold the operations this replica
/// needs, and user rows that already exist will be reported as conflicts when
/// their inserts arrive again.
pub fn reset_replication_metadata(path: &std::path::Path) -> Result<()> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    if !metadata_exists(&conn)? {
        return Ok(());
    }
    let (stored_peer, version): (Vec<u8>, i64) = conn.query_row(
        "SELECT peer_id, schema_version FROM _replicord_state WHERE id = 0",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if version > METADATA_SCHEMA_VERSION {
        return Err(Error::MetadataTooNew {
            found: version,
            supported: METADATA_SCHEMA_VERSION,
        });
    }
    if version < METADATA_SCHEMA_VERSION {
        migrate(&conn, version)?;
    }
    let peer = decode_peer_id(&stored_peer)?;

    let tx = conn.unchecked_transaction()?;
    tx.execute_batch(
        "DELETE FROM _replicord_ops;
         DELETE FROM _replicord_op_deps;
         DELETE FROM _replicord_pending;
         DELETE FROM _replicord_conflicts;
         DELETE FROM _replicord_peers;
         DELETE FROM _replicord_gc;
         DELETE FROM _replicord_baseline;
         DELETE FROM _replicord_baseline_presence;
         DELETE FROM _replicord_baseline_column;
         DELETE FROM _replicord_clock;
         UPDATE _replicord_state SET lamport = 0 WHERE id = 0;",
    )?;
    tx.execute(
        "INSERT INTO _replicord_clock(origin_id, applied) VALUES (?1, 0)",
        [peer.as_bytes().as_slice()],
    )?;
    tx.commit()?;
    Ok(())
}

pub fn decode_peer_id(bytes: &[u8]) -> Result<PeerId> {
    let array: [u8; 32] = bytes
        .try_into()
        .map_err(|_| Error::CorruptMetadata("peer id is not 32 bytes".into()))?;
    Ok(PeerId::from_bytes(array))
}

pub fn global_fingerprint(tables: &crate::meta::TableRegistry) -> Result<[u8; 32]> {
    let mut hasher = Sha256::new();
    hasher.update(b"replicord-schema-v1");
    let mut sorted: Vec<_> = tables.values().cloned().collect();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));
    for table in sorted {
        hasher.update((table.name.len() as u64).to_le_bytes());
        hasher.update(table.name.as_bytes());
        hasher.update(table.fingerprint);
        let policy = postcard::to_allocvec(&table.policy)?;
        hasher.update((policy.len() as u64).to_le_bytes());
        hasher.update(policy);
    }
    Ok(hasher.finalize().into())
}
