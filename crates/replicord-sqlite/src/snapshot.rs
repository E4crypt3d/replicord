//! Logical state snapshots for onboarding a fresh replica.
//!
//! A snapshot carries rows and the winning stamp for each row and column, not a
//! copy of the SQLite file. It can only be imported into a replica with no
//! operations, no peer progress, and no rows, so it never overwrites local
//! work. The baseline is recorded and later merges use the same deterministic
//! stamp comparison as the operation log.

use std::collections::BTreeSet;
use std::sync::Arc;

use replicord_core::{
    ChangeKind, PeerId, SqlValue, VersionVector, MAX_COUNTER, MAX_PK_VALUES, MAX_ROW_VALUES,
};
use rusqlite::types::Value;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::capture;
use crate::error::{Error, Result};
use crate::meta::TableMeta;
use crate::policy::ConflictPolicy;
use crate::schema;
use crate::store::{
    column_winner, counter_to_i64, insert_row, persist_clock, presence_winner, read_clock,
    read_row, update_column, CaptureOff, ImmediateTx, Replica, Stamp,
};
use crate::values;

/// Format version understood by this build.
pub const SNAPSHOT_FORMAT_VERSION: u16 = 1;
/// Default limit on rows in one snapshot.
pub const DEFAULT_MAX_SNAPSHOT_ROWS: usize = 1_000_000;
/// Default limit on the approximate encoded size of one snapshot.
pub const DEFAULT_MAX_SNAPSHOT_BYTES: usize = 256 * 1024 * 1024;

/// Size limits applied while exporting, importing, or decoding a snapshot.
#[derive(Clone, Copy, Debug)]
pub struct SnapshotLimits {
    /// Largest accepted number of rows across all tables.
    pub max_rows: usize,
    /// Largest approximate encoded size in bytes.
    pub max_bytes: usize,
}

impl Default for SnapshotLimits {
    fn default() -> Self {
        Self {
            max_rows: DEFAULT_MAX_SNAPSHOT_ROWS,
            max_bytes: DEFAULT_MAX_SNAPSHOT_BYTES,
        }
    }
}

/// A winning stamp copied from the operation log or a previous baseline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SnapshotStamp {
    /// Lamport value of the winning operation.
    pub lamport: u64,
    /// Origin of the winning operation.
    pub origin: PeerId,
    /// Per-origin counter of the winning operation.
    pub counter: u64,
}

impl SnapshotStamp {
    fn new(stamp: Stamp) -> Self {
        Self {
            lamport: stamp.lamport,
            origin: stamp.origin,
            counter: stamp.counter,
        }
    }

    fn validate(&self) -> Result<()> {
        if self.counter == 0 || self.counter > MAX_COUNTER {
            return Err(Error::CorruptMetadata(format!(
                "snapshot stamp counter {} is out of range",
                self.counter
            )));
        }
        if self.lamport == 0 || self.lamport > MAX_COUNTER {
            return Err(Error::CorruptMetadata(format!(
                "snapshot stamp lamport {} is out of range",
                self.lamport
            )));
        }
        Ok(())
    }
}

/// Header shared by every table in a snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotHeader {
    /// Snapshot format version.
    pub format_version: u16,
    /// Identity of the replica that produced the snapshot.
    pub source: PeerId,
    /// Schema fingerprint the snapshot was taken under.
    pub schema_fingerprint: [u8; 32],
    /// The source's applied prefix at export time.
    pub base: VersionVector,
    /// The source's Lamport clock at export time.
    pub lamport: u64,
    /// Digest over the schema, base, Lamport, source, and rows.
    pub snapshot_id: [u8; 32],
    /// Number of rows across all tables.
    pub rows: u64,
    /// Number of deleted-row tombstones across all tables.
    pub tombstones: u64,
}

/// One table in a snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotTable {
    /// Registered table name.
    pub name: String,
    /// All replicated columns in registered order.
    pub columns: Vec<String>,
    /// Non-primary-key columns, parallel to each row's `column_stamps`.
    pub stamp_columns: Vec<String>,
    /// Rows in canonical primary-key order.
    pub rows: Vec<SnapshotRow>,
    /// Rows known to be deleted, in canonical primary-key order.
    pub tombstones: Vec<SnapshotTombstone>,
}

/// One row and its provenance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotRow {
    /// Primary-key values in registered key order.
    pub pk: Vec<SqlValue>,
    /// All replicated column values in registered column order.
    pub values: Vec<SqlValue>,
    /// Winner of the row's last insert or delete.
    pub presence: SnapshotStamp,
    /// Winner for each entry of `SnapshotTable::stamp_columns`.
    pub column_stamps: Vec<SnapshotStamp>,
}

/// A deleted row and the stamp that deleted it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotTombstone {
    /// Primary-key values in registered key order.
    pub pk: Vec<SqlValue>,
    /// Winning delete stamp.
    pub presence: SnapshotStamp,
}

/// A complete logical snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    /// Snapshot header.
    pub header: SnapshotHeader,
    /// Tables in name order.
    pub tables: Vec<SnapshotTable>,
}

impl Snapshot {
    /// Serialize the snapshot with `postcard`.
    pub fn encode(&self) -> Result<Vec<u8>> {
        Ok(postcard::to_allocvec(self)?)
    }

    /// Decode and validate a snapshot, rejecting input larger than `max_bytes`.
    pub fn decode(bytes: &[u8], max_bytes: usize) -> Result<Self> {
        if bytes.len() > max_bytes {
            return Err(Error::ResourceLimit(format!(
                "snapshot of {} bytes exceeds the {max_bytes}-byte limit",
                bytes.len()
            )));
        }
        let snapshot: Self = postcard::from_bytes(bytes)?;
        snapshot.validate(&SnapshotLimits {
            max_rows: DEFAULT_MAX_SNAPSHOT_ROWS,
            max_bytes,
        })?;
        Ok(snapshot)
    }

    /// Check the header, structure, stamps, digest, and limits.
    pub fn validate(&self, limits: &SnapshotLimits) -> Result<()> {
        if self.header.format_version != SNAPSHOT_FORMAT_VERSION {
            return Err(Error::CorruptMetadata(format!(
                "snapshot format {} is not supported",
                self.header.format_version
            )));
        }
        if self.header.lamport > MAX_COUNTER {
            return Err(Error::CorruptMetadata(
                "snapshot Lamport is out of range".into(),
            ));
        }
        if self.header.base.len() > replicord_core::MAX_SUMMARY_ENTRIES {
            return Err(Error::ResourceLimit(format!(
                "snapshot base has {} origins, limit is {}",
                self.header.base.len(),
                replicord_core::MAX_SUMMARY_ENTRIES
            )));
        }
        for (origin, counter) in self.header.base.iter() {
            if *counter > MAX_COUNTER {
                return Err(Error::CorruptMetadata(format!(
                    "snapshot base for {} is out of range",
                    origin.to_hex()
                )));
            }
        }
        if self.tables.len() > 4096 {
            return Err(Error::ResourceLimit("snapshot has too many tables".into()));
        }
        let mut names = BTreeSet::new();
        let mut rows = 0usize;
        let mut tombstones = 0usize;
        let mut bytes = 0usize;
        for table in &self.tables {
            if table.name.len() > replicord_core::MAX_IDENTIFIER_LEN {
                return Err(Error::CorruptMetadata(
                    "snapshot table name too long".into(),
                ));
            }
            if !names.insert(table.name.as_str()) {
                return Err(Error::CorruptMetadata(format!(
                    "duplicate table `{}` in snapshot",
                    table.name
                )));
            }
            if table.columns.is_empty() || table.columns.len() > MAX_ROW_VALUES {
                return Err(Error::CorruptMetadata(format!(
                    "table `{}` has an invalid column count",
                    table.name
                )));
            }
            if table.stamp_columns.len() + 1 > table.columns.len() {
                return Err(Error::CorruptMetadata(format!(
                    "table `{}` has inconsistent stamp columns",
                    table.name
                )));
            }
            for column in &table.columns {
                if column.len() > replicord_core::MAX_IDENTIFIER_LEN {
                    return Err(Error::CorruptMetadata(
                        "snapshot column name too long".into(),
                    ));
                }
            }
            let mut row_keys = BTreeSet::new();
            for row in &table.rows {
                rows += 1;
                if rows > limits.max_rows {
                    return Err(Error::ResourceLimit(format!(
                        "snapshot has more than {} rows",
                        limits.max_rows
                    )));
                }
                if row.pk.is_empty() || row.pk.len() > MAX_PK_VALUES {
                    return Err(Error::CorruptMetadata(format!(
                        "row in `{}` has an invalid primary key",
                        table.name
                    )));
                }
                if row.values.len() != table.columns.len() {
                    return Err(Error::CorruptMetadata(format!(
                        "row in `{}` has the wrong column count",
                        table.name
                    )));
                }
                let row_bytes = row.values.iter().map(SqlValue::encoded_len).sum::<usize>();
                if row_bytes > replicord_core::MAX_ROW_BYTES {
                    return Err(Error::CorruptMetadata(format!(
                        "row in `{}` exceeds the row-size limit",
                        table.name
                    )));
                }
                if row.pk.iter().any(|value| matches!(value, SqlValue::Null)) {
                    return Err(Error::CorruptMetadata(format!(
                        "row in `{}` has a NULL primary key",
                        table.name
                    )));
                }
                if row.column_stamps.len() != table.stamp_columns.len() {
                    return Err(Error::CorruptMetadata(format!(
                        "row in `{}` has the wrong stamp count",
                        table.name
                    )));
                }
                row.presence.validate()?;
                for stamp in &row.column_stamps {
                    stamp.validate()?;
                }
                let key = postcard::to_allocvec(&row.pk)?;
                if !row_keys.insert(key) {
                    return Err(Error::CorruptMetadata(format!(
                        "duplicate primary key in `{}`",
                        table.name
                    )));
                }
                bytes = bytes
                    .saturating_add(row.values.iter().map(SqlValue::encoded_len).sum::<usize>())
                    .saturating_add(row.pk.iter().map(SqlValue::encoded_len).sum::<usize>())
                    .saturating_add(row.column_stamps.len().saturating_mul(56))
                    .saturating_add(table.name.len())
                    .saturating_add(96);
                if bytes > limits.max_bytes {
                    return Err(Error::ResourceLimit(format!(
                        "snapshot exceeds the {}-byte limit",
                        limits.max_bytes
                    )));
                }
            }
            let mut tombstone_keys = BTreeSet::new();
            for tombstone in &table.tombstones {
                tombstones += 1;
                if tombstones > limits.max_rows {
                    return Err(Error::ResourceLimit(format!(
                        "snapshot has more than {} tombstones",
                        limits.max_rows
                    )));
                }
                if tombstone.pk.is_empty() || tombstone.pk.len() > MAX_PK_VALUES {
                    return Err(Error::CorruptMetadata(format!(
                        "tombstone in `{}` has an invalid primary key",
                        table.name
                    )));
                }
                if tombstone
                    .pk
                    .iter()
                    .any(|value| matches!(value, SqlValue::Null))
                {
                    return Err(Error::CorruptMetadata(format!(
                        "tombstone in `{}` has a NULL primary key",
                        table.name
                    )));
                }
                tombstone.presence.validate()?;
                let key = postcard::to_allocvec(&tombstone.pk)?;
                if !tombstone_keys.insert(key.clone()) || row_keys.contains(&key) {
                    return Err(Error::CorruptMetadata(format!(
                        "contradictory tombstone in `{}`",
                        table.name
                    )));
                }
                bytes = bytes
                    .saturating_add(
                        tombstone
                            .pk
                            .iter()
                            .map(SqlValue::encoded_len)
                            .sum::<usize>(),
                    )
                    .saturating_add(96);
                if bytes > limits.max_bytes {
                    return Err(Error::ResourceLimit(format!(
                        "snapshot exceeds the {}-byte limit",
                        limits.max_bytes
                    )));
                }
            }
        }
        if tombstones as u64 != self.header.tombstones {
            return Err(Error::CorruptMetadata(format!(
                "snapshot header says {} tombstones, body has {tombstones}",
                self.header.tombstones
            )));
        }
        if rows as u64 != self.header.rows {
            return Err(Error::CorruptMetadata(format!(
                "snapshot header says {} rows, body has {rows}",
                self.header.rows
            )));
        }
        let computed = self.compute_id()?;
        if computed != self.header.snapshot_id {
            return Err(Error::CorruptMetadata(
                "snapshot digest does not match its contents".into(),
            ));
        }
        Ok(())
    }

    fn compute_id(&self) -> Result<[u8; 32]> {
        let body = (
            self.header.schema_fingerprint,
            &self.header.base,
            self.header.lamport,
            self.header.source,
            &self.tables,
        );
        let encoded = postcard::to_allocvec(&body)?;
        let mut hasher = Sha256::new();
        hasher.update(b"replicord-snapshot-v1\0");
        hasher.update(encoded);
        Ok(hasher.finalize().into())
    }

    fn seal(&mut self) -> Result<()> {
        self.header.snapshot_id = self.compute_id()?;
        Ok(())
    }
}

/// What an import inserted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SnapshotReport {
    /// Tables imported.
    pub tables: usize,
    /// Rows imported.
    pub rows: usize,
}

impl Replica {
    /// Export a consistent logical snapshot of all registered tables.
    ///
    /// The export runs in an immediate transaction, so no write can interleave.
    /// Rows written before Replicord captured history have no winning stamp and
    /// are rejected with `SnapshotUnsupported` rather than given invented
    /// provenance.
    pub fn snapshot(&self, limits: &SnapshotLimits) -> Result<Snapshot> {
        let tx = ImmediateTx::begin(&self.conn)?;
        let base = read_clock(tx.conn)?;
        let lamport: i64 = tx.conn.query_row(
            "SELECT lamport FROM _replicord_state WHERE id = 0",
            [],
            |row| row.get(0),
        )?;
        let lamport = u64::try_from(lamport)
            .map_err(|_| Error::CorruptMetadata("negative Lamport".into()))?;

        let mut tables = Vec::with_capacity(self.tables.len());
        let mut rows_total = 0usize;
        let mut tombstones_total = 0usize;
        let mut bytes_total = 0usize;
        for meta in self.tables.values() {
            let table = self.snapshot_table(
                tx.conn,
                meta,
                limits,
                &mut rows_total,
                &mut tombstones_total,
                &mut bytes_total,
            )?;
            tables.push(table);
        }
        tx.commit()?;

        let mut snapshot = Snapshot {
            header: SnapshotHeader {
                format_version: SNAPSHOT_FORMAT_VERSION,
                source: self.peer_id,
                schema_fingerprint: self.fingerprint,
                base,
                lamport,
                snapshot_id: [0; 32],
                rows: rows_total as u64,
                tombstones: tombstones_total as u64,
            },
            tables,
        };
        snapshot.seal()?;
        snapshot.validate(limits)?;
        Ok(snapshot)
    }

    fn snapshot_table(
        &self,
        conn: &rusqlite::Connection,
        meta: &TableMeta,
        limits: &SnapshotLimits,
        rows_total: &mut usize,
        tombstones_total: &mut usize,
        bytes_total: &mut usize,
    ) -> Result<SnapshotTable> {
        let columns = meta
            .columns
            .iter()
            .map(|column| capture::quote_ident(column))
            .collect::<Vec<_>>()
            .join(", ");
        let select = format!("SELECT {columns} FROM {}", capture::quote_ident(&meta.name));
        let stamp_columns = meta
            .columns
            .iter()
            .filter(|column| !meta.pk_columns.contains(column))
            .cloned()
            .collect::<Vec<_>>();

        let mut statement = conn.prepare(&select)?;
        let mut rows = statement.query([])?;
        let mut collected: Vec<(Vec<u8>, SnapshotRow)> = Vec::new();
        while let Some(row) = rows.next()? {
            let values = (0..meta.columns.len())
                .map(|index| row.get::<_, Value>(index).map(values::from_value))
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let pk = meta
                .pk_columns
                .iter()
                .map(|column| {
                    meta.column_index(column)
                        .and_then(|index| values.get(index).cloned())
                        .ok_or_else(|| {
                            Error::CorruptMetadata(format!(
                                "table `{}` lost primary-key column `{column}`",
                                meta.name
                            ))
                        })
                })
                .collect::<Result<Vec<_>>>()?;
            let presence = presence_winner(conn, meta, &pk, self.has_baseline)?
                .ok_or_else(|| {
                    Error::SnapshotUnsupported(format!(
                        "row in `{}` has no captured provenance; seed it with a consistent copy and rekey",
                        meta.name
                    ))
                })?
                .stamp;
            let mut column_stamps = Vec::with_capacity(stamp_columns.len());
            for column in &stamp_columns {
                let stamp = column_winner(conn, meta, &pk, column, self.has_baseline)?.ok_or_else(
                    || {
                        Error::SnapshotUnsupported(format!(
                            "column `{column}` of `{}` has no captured provenance",
                            meta.name
                        ))
                    },
                )?;
                column_stamps.push(SnapshotStamp::new(stamp));
            }
            let row = SnapshotRow {
                pk: pk.clone(),
                values,
                presence: SnapshotStamp::new(presence),
                column_stamps,
            };
            *rows_total += 1;
            if *rows_total > limits.max_rows {
                return Err(Error::ResourceLimit(format!(
                    "snapshot has more than {} rows",
                    limits.max_rows
                )));
            }
            *bytes_total = bytes_total
                .saturating_add(row_size(&row))
                .saturating_add(meta.name.len());
            if *bytes_total > limits.max_bytes {
                return Err(Error::ResourceLimit(format!(
                    "snapshot exceeds the {}-byte limit",
                    limits.max_bytes
                )));
            }
            let key = values::encode_row(&pk)?;
            collected.push((key, row));
        }
        collected.sort_by(|left, right| left.0.cmp(&right.0));
        let row_keys = collected
            .iter()
            .map(|(key, _)| key.clone())
            .collect::<BTreeSet<_>>();
        let mut deleted: std::collections::BTreeMap<Vec<u8>, Stamp> =
            std::collections::BTreeMap::new();
        let mut statement = conn.prepare_cached(
            "SELECT pk, lamport, origin_id, counter FROM _replicord_baseline_presence
             WHERE table_name = ?1 AND kind = 3",
        )?;
        let mut rows = statement.query([&meta.name])?;
        while let Some(row) = rows.next()? {
            let key: Vec<u8> = row.get(0)?;
            if row_keys.contains(&key) {
                continue;
            }
            let lamport = u64::try_from(row.get::<_, i64>(1)?)
                .map_err(|_| Error::CorruptMetadata("negative baseline delete lamport".into()))?;
            let origin: Vec<u8> = row.get(2)?;
            let counter = u64::try_from(row.get::<_, i64>(3)?)
                .map_err(|_| Error::CorruptMetadata("negative baseline delete counter".into()))?;
            deleted.insert(
                key,
                Stamp {
                    lamport,
                    origin: schema::decode_peer_id(&origin)?,
                    counter,
                },
            );
        }
        let mut statement = conn.prepare(
            "SELECT pk, lamport, origin_id, counter FROM _replicord_ops
             WHERE table_name = ?1 AND kind = 3
             ORDER BY lamport DESC, origin_id DESC, counter DESC",
        )?;
        let mut rows = statement.query([&meta.name])?;
        while let Some(row) = rows.next()? {
            let key: Vec<u8> = row.get(0)?;
            if row_keys.contains(&key) {
                continue;
            }
            let lamport = u64::try_from(row.get::<_, i64>(1)?)
                .map_err(|_| Error::CorruptMetadata("negative delete lamport".into()))?;
            let origin: Vec<u8> = row.get(2)?;
            let counter = u64::try_from(row.get::<_, i64>(3)?)
                .map_err(|_| Error::CorruptMetadata("negative delete counter".into()))?;
            let candidate = Stamp {
                lamport,
                origin: schema::decode_peer_id(&origin)?,
                counter,
            };
            match deleted.get(&key) {
                Some(existing) if *existing >= candidate => {}
                _ => {
                    deleted.insert(key, candidate);
                }
            }
        }
        let mut tombstones = Vec::with_capacity(deleted.len());
        for (key, stamp) in deleted {
            let pk = values::decode_row(&key)?;
            *tombstones_total += 1;
            if *tombstones_total > limits.max_rows {
                return Err(Error::ResourceLimit(format!(
                    "snapshot has more than {} tombstones",
                    limits.max_rows
                )));
            }
            *bytes_total = bytes_total.saturating_add(key.len()).saturating_add(96);
            if *bytes_total > limits.max_bytes {
                return Err(Error::ResourceLimit(format!(
                    "snapshot exceeds the {}-byte limit",
                    limits.max_bytes
                )));
            }
            tombstones.push(SnapshotTombstone {
                pk,
                presence: SnapshotStamp::new(stamp),
            });
        }
        Ok(SnapshotTable {
            name: meta.name.clone(),
            columns: meta.columns.clone(),
            stamp_columns,
            rows: collected.into_iter().map(|(_, row)| row).collect(),
            tombstones,
        })
    }

    /// Import a snapshot into a fresh replica.
    ///
    /// The target must have no operations, no peer progress, no conflicts, and
    /// no rows in registered tables. The import is one transaction: either all
    /// rows, baseline stamps, clock, and boundary records are written, or
    /// nothing is.
    pub fn import_snapshot(
        &mut self,
        snapshot: &Snapshot,
        limits: &SnapshotLimits,
    ) -> Result<SnapshotReport> {
        snapshot.validate(limits)?;
        if snapshot.header.schema_fingerprint != self.fingerprint {
            return Err(Error::SnapshotSchemaMismatch);
        }
        if snapshot.header.source == self.peer_id {
            return Err(Error::SnapshotUnsupported(
                "a replica cannot import its own snapshot".into(),
            ));
        }
        if snapshot.header.base.get(&self.peer_id) > 0 {
            return Err(Error::SnapshotUnsupported(
                "the snapshot already contains history for this replica's identity".into(),
            ));
        }
        if self.has_baseline {
            return Err(Error::SnapshotTargetNotEmpty(
                "a baseline is already installed".into(),
            ));
        }
        for (label, sql) in [
            ("operations", "SELECT count(*) FROM _replicord_ops"),
            (
                "pending operations",
                "SELECT count(*) FROM _replicord_pending",
            ),
            ("conflicts", "SELECT count(*) FROM _replicord_conflicts"),
            ("peer progress", "SELECT count(*) FROM _replicord_peers"),
            ("pruning boundaries", "SELECT count(*) FROM _replicord_gc"),
            (
                "baseline presence stamps",
                "SELECT count(*) FROM _replicord_baseline_presence",
            ),
            (
                "baseline column stamps",
                "SELECT count(*) FROM _replicord_baseline_column",
            ),
        ] {
            let count: i64 = self.conn.query_row(sql, [], |row| row.get(0))?;
            if count != 0 {
                return Err(Error::SnapshotTargetNotEmpty(format!(
                    "the target has {count} {label}"
                )));
            }
        }
        if !read_clock(&self.conn)?.is_empty() {
            return Err(Error::SnapshotTargetNotEmpty(
                "the target already applied operations".into(),
            ));
        }
        for meta in self.tables.values() {
            let count: i64 = self.conn.query_row(
                &format!("SELECT count(*) FROM {}", capture::quote_ident(&meta.name)),
                [],
                |row| row.get(0),
            )?;
            if count != 0 {
                return Err(Error::SnapshotTargetNotEmpty(format!(
                    "table `{}` already has {count} rows",
                    meta.name
                )));
            }
        }
        if snapshot.tables.len() != self.tables.len() {
            return Err(Error::SnapshotUnsupported(format!(
                "snapshot has {} tables but this replica registers {}",
                snapshot.tables.len(),
                self.tables.len()
            )));
        }

        let tx = ImmediateTx::begin(&self.conn)?;
        tx.conn.execute_batch("PRAGMA defer_foreign_keys = ON")?;
        let _capture = CaptureOff::new(Arc::clone(&self.capture));
        let mut imported = SnapshotReport::default();
        for table in &snapshot.tables {
            let meta = self.tables.get(&table.name).ok_or_else(|| {
                Error::SnapshotUnsupported(format!(
                    "snapshot table `{}` is not registered",
                    table.name
                ))
            })?;
            if table.columns != meta.columns {
                return Err(Error::SnapshotUnsupported(format!(
                    "snapshot table `{}` has different columns",
                    table.name
                )));
            }
            let expected_stamp_columns = meta
                .columns
                .iter()
                .filter(|column| !meta.pk_columns.contains(column))
                .cloned()
                .collect::<Vec<_>>();
            if table.stamp_columns != expected_stamp_columns {
                return Err(Error::SnapshotUnsupported(format!(
                    "snapshot table `{}` has different stamp columns",
                    table.name
                )));
            }
            let insert = &self
                .sql
                .get(&table.name)
                .ok_or_else(|| Error::TableNotRegistered {
                    table: table.name.clone(),
                })?
                .insert;
            for row in &table.rows {
                if row.values.len() != meta.columns.len() || row.pk.len() != meta.pk_columns.len() {
                    return Err(Error::CorruptMetadata(format!(
                        "row shape does not match table `{}`",
                        table.name
                    )));
                }
                for (key_index, column) in meta.pk_columns.iter().enumerate() {
                    let value_index = meta.column_index(column).ok_or_else(|| {
                        Error::CorruptMetadata(format!(
                            "table `{}` lost primary-key column `{column}`",
                            table.name
                        ))
                    })?;
                    if row.pk[key_index] != row.values[value_index] {
                        return Err(Error::CorruptMetadata(format!(
                            "row primary key does not match its values in `{}`",
                            table.name
                        )));
                    }
                }
                insert_row(tx.conn, insert, &row.values)?;
                let pk = values::encode_row(&row.pk)?;
                tx.conn.execute(
                    "INSERT INTO _replicord_baseline_presence
                         (table_name, pk, kind, lamport, origin_id, counter)
                     VALUES (?1, ?2, 1, ?3, ?4, ?5)",
                    rusqlite::params![
                        table.name,
                        pk,
                        counter_to_i64(row.presence.lamport)?,
                        row.presence.origin.as_bytes().as_slice(),
                        counter_to_i64(row.presence.counter)?
                    ],
                )?;
                for (column, stamp) in table.stamp_columns.iter().zip(&row.column_stamps) {
                    tx.conn.execute(
                        "INSERT INTO _replicord_baseline_column
                             (table_name, pk, column_name, lamport, origin_id, counter)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        rusqlite::params![
                            table.name,
                            pk,
                            column,
                            counter_to_i64(stamp.lamport)?,
                            stamp.origin.as_bytes().as_slice(),
                            counter_to_i64(stamp.counter)?
                        ],
                    )?;
                }
                imported.rows += 1;
            }
            for tombstone in &table.tombstones {
                if tombstone.pk.len() != meta.pk_columns.len() {
                    return Err(Error::CorruptMetadata(format!(
                        "tombstone shape does not match table `{}`",
                        table.name
                    )));
                }
                let pk = values::encode_row(&tombstone.pk)?;
                tx.conn.execute(
                    "INSERT INTO _replicord_baseline_presence
                         (table_name, pk, kind, lamport, origin_id, counter)
                     VALUES (?1, ?2, 3, ?3, ?4, ?5)",
                    rusqlite::params![
                        table.name,
                        pk,
                        counter_to_i64(tombstone.presence.lamport)?,
                        tombstone.presence.origin.as_bytes().as_slice(),
                        counter_to_i64(tombstone.presence.counter)?
                    ],
                )?;
            }
            imported.tables += 1;
        }

        persist_clock(tx.conn, &snapshot.header.base)?;
        for (origin, counter) in snapshot.header.base.iter() {
            tx.conn.execute(
                "INSERT INTO _replicord_gc(origin_id, pruned_through) VALUES (?1, ?2)
                 ON CONFLICT(origin_id) DO UPDATE
                 SET pruned_through = MAX(pruned_through, excluded.pruned_through)",
                rusqlite::params![origin.as_bytes().as_slice(), counter_to_i64(*counter)?],
            )?;
        }
        let encoded_base = postcard::to_allocvec(&snapshot.header.base)?;
        tx.conn.execute(
            "INSERT INTO _replicord_baseline(id, snapshot_id, source, base, lamport)
             VALUES (0, ?1, ?2, ?3, ?4)",
            rusqlite::params![
                snapshot.header.snapshot_id.as_slice(),
                snapshot.header.source.as_bytes().as_slice(),
                encoded_base,
                counter_to_i64(snapshot.header.lamport)?
            ],
        )?;
        tx.conn.execute(
            "UPDATE _replicord_state SET lamport = MAX(lamport, ?1) WHERE id = 0",
            [counter_to_i64(snapshot.header.lamport)?],
        )?;
        tx.commit()?;
        self.has_baseline = true;
        self.invalidate_pending_drain();
        Ok(imported)
    }
}

fn row_size(row: &SnapshotRow) -> usize {
    row.values
        .iter()
        .map(SqlValue::encoded_len)
        .sum::<usize>()
        .saturating_add(row.pk.iter().map(SqlValue::encoded_len).sum::<usize>())
        .saturating_add(row.column_stamps.len().saturating_mul(56))
        .saturating_add(96)
}

/// Outcome of a merge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SnapshotMergeReport {
    /// Rows inserted because the target had none.
    pub inserted: usize,
    /// Rows whose values or presence changed.
    pub updated: usize,
    /// Rows skipped because the target had an equal or newer stamp.
    pub skipped: usize,
}

impl Replica {
    /// Merge a snapshot into a replica that may already contain local rows.
    ///
    /// Only a table with a resolved (LWW or custom) policy is merged
    /// column-by-column. A report-only table only receives rows that are absent
    /// locally; existing local rows are never overwritten or deleted.
    ///
    /// The target must have no pending operations, no pruning boundary, and no
    /// baseline. A target row that overlaps a snapshot row but has no capture
    /// provenance is refused, because its age cannot be compared safely.
    /// Rows local to the target but absent from the snapshot are never deleted.
    pub fn merge_snapshot(
        &mut self,
        snapshot: &Snapshot,
        limits: &SnapshotLimits,
    ) -> Result<SnapshotMergeReport> {
        snapshot.validate(limits)?;
        if snapshot.header.schema_fingerprint != self.fingerprint {
            return Err(Error::SnapshotSchemaMismatch);
        }
        if snapshot.header.source == self.peer_id {
            return Err(Error::SnapshotUnsupported(
                "a replica cannot merge its own snapshot".into(),
            ));
        }
        if snapshot.header.base.get(&self.peer_id) > 0 {
            return Err(Error::SnapshotUnsupported(
                "the snapshot already contains history for this replica's identity".into(),
            ));
        }
        if self.has_baseline {
            return Err(Error::SnapshotTargetNotEmpty(
                "a baseline is already installed; use import_snapshot on a fresh target".into(),
            ));
        }
        let pending: i64 =
            self.conn
                .query_row("SELECT count(*) FROM _replicord_pending", [], |row| {
                    row.get(0)
                })?;
        if pending != 0 {
            return Err(Error::SnapshotTargetNotEmpty(format!(
                "the target has {pending} pending operations"
            )));
        }
        let boundaries: i64 =
            self.conn
                .query_row("SELECT count(*) FROM _replicord_gc", [], |row| row.get(0))?;
        if boundaries != 0 {
            return Err(Error::SnapshotTargetNotEmpty(
                "the target has a pruning boundary; its missing provenance cannot be merged safely"
                    .into(),
            ));
        }
        if snapshot.tables.len() != self.tables.len() {
            return Err(Error::SnapshotUnsupported(format!(
                "snapshot has {} tables but this replica registers {}",
                snapshot.tables.len(),
                self.tables.len()
            )));
        }

        let tx = ImmediateTx::begin(&self.conn)?;
        tx.conn.execute_batch("PRAGMA defer_foreign_keys = ON")?;
        let _capture = CaptureOff::new(Arc::clone(&self.capture));
        let mut report = SnapshotMergeReport::default();
        for table in &snapshot.tables {
            let meta = self.tables.get(&table.name).ok_or_else(|| {
                Error::SnapshotUnsupported(format!(
                    "snapshot table `{}` is not registered",
                    table.name
                ))
            })?;
            if table.columns != meta.columns {
                return Err(Error::SnapshotUnsupported(format!(
                    "snapshot table `{}` has different columns",
                    table.name
                )));
            }
            let expected_stamp_columns = meta
                .columns
                .iter()
                .filter(|column| !meta.pk_columns.contains(column))
                .cloned()
                .collect::<Vec<_>>();
            if table.stamp_columns != expected_stamp_columns {
                return Err(Error::SnapshotUnsupported(format!(
                    "snapshot table `{}` has different stamp columns",
                    table.name
                )));
            }
            let sql = self
                .sql
                .get(&table.name)
                .ok_or_else(|| Error::TableNotRegistered {
                    table: table.name.clone(),
                })?;
            let presence_lww = matches!(meta.policy.default, ConflictPolicy::Lww);
            let lww_columns = meta
                .columns
                .iter()
                .filter(|column| matches!(meta.policy.for_column(column), ConflictPolicy::Lww))
                .cloned()
                .collect::<BTreeSet<_>>();

            for row in &table.rows {
                if row.values.len() != meta.columns.len() || row.pk.len() != meta.pk_columns.len() {
                    return Err(Error::CorruptMetadata(format!(
                        "row shape does not match table `{}`",
                        table.name
                    )));
                }
                let pk = values::encode_row(&row.pk)?;
                let current = read_row(tx.conn, sql, meta.columns.len(), &row.pk)?;
                let presence = presence_winner(tx.conn, meta, &row.pk, true)?;
                if let Some(winner) = &presence {
                    if winner.kind == ChangeKind::Delete && winner.stamp >= row.presence.into() {
                        report.skipped += 1;
                        continue;
                    }
                }
                match current {
                    None => {
                        insert_row(tx.conn, &sql.insert, &row.values)?;
                        upsert_baseline_presence(
                            tx.conn,
                            &table.name,
                            &pk,
                            ChangeKind::Insert,
                            row.presence,
                        )?;
                        for (column, stamp) in table.stamp_columns.iter().zip(&row.column_stamps) {
                            upsert_baseline_column(tx.conn, &table.name, &pk, column, *stamp)?;
                        }
                        report.inserted += 1;
                    }
                    Some(_) if !presence_lww && lww_columns.is_empty() => {
                        report.skipped += 1;
                    }
                    Some(_) => {
                        let presence = presence.ok_or_else(|| {
                            Error::SnapshotUnsupported(format!(
                                "local row in `{}` has no captured provenance; refusing to merge over it",
                                table.name
                            ))
                        })?;
                        let mut changed = false;
                        for (column, stamp) in table.stamp_columns.iter().zip(&row.column_stamps) {
                            if !lww_columns.contains(column) {
                                continue;
                            }
                            let target_stamp = column_winner(tx.conn, meta, &row.pk, column, true)?;
                            if target_stamp.is_none_or(|current| *stamp > current.into()) {
                                let index = meta.column_index(column).ok_or_else(|| {
                                    Error::CorruptMetadata(format!(
                                        "table `{}` lost column `{column}`",
                                        table.name
                                    ))
                                })?;
                                update_column(tx.conn, sql, &row.pk, column, &row.values[index])?;
                                upsert_baseline_column(tx.conn, &table.name, &pk, column, *stamp)?;
                                changed = true;
                            }
                        }
                        if presence_lww && Stamp::from(row.presence) > presence.stamp {
                            upsert_baseline_presence(
                                tx.conn,
                                &table.name,
                                &pk,
                                ChangeKind::Insert,
                                row.presence,
                            )?;
                            changed = true;
                        }
                        if changed {
                            report.updated += 1;
                        } else {
                            report.skipped += 1;
                        }
                    }
                }
            }

            if presence_lww {
                for tombstone in &table.tombstones {
                    if tombstone.pk.len() != meta.pk_columns.len() {
                        return Err(Error::CorruptMetadata(format!(
                            "tombstone shape does not match table `{}`",
                            table.name
                        )));
                    }
                    let pk = values::encode_row(&tombstone.pk)?;
                    let presence = presence_winner(tx.conn, meta, &tombstone.pk, true)?;
                    if presence
                        .as_ref()
                        .is_some_and(|winner| winner.stamp >= tombstone.presence.into())
                    {
                        report.skipped += 1;
                        continue;
                    }
                    let current = read_row(tx.conn, sql, meta.columns.len(), &tombstone.pk)?;
                    if current.is_some() && presence.is_none() {
                        return Err(Error::SnapshotUnsupported(format!(
                            "local row in `{}` has no captured provenance; refusing to delete it",
                            table.name
                        )));
                    }
                    tx.conn.execute(
                        &sql.delete,
                        rusqlite::params_from_iter(tombstone.pk.iter().map(values::Param)),
                    )?;
                    upsert_baseline_presence(
                        tx.conn,
                        &table.name,
                        &pk,
                        ChangeKind::Delete,
                        tombstone.presence,
                    )?;
                    report.updated += 1;
                }
            }
        }

        let mut clock = read_clock(tx.conn)?;
        clock.merge(&snapshot.header.base);
        persist_clock(tx.conn, &clock)?;
        for (origin, counter) in snapshot.header.base.iter() {
            let logged: i64 = tx.conn.query_row(
                "SELECT COALESCE(MAX(counter), 0) FROM _replicord_ops WHERE origin_id = ?1",
                [origin.as_bytes().as_slice()],
                |row| row.get(0),
            )?;
            if (logged as u64) < *counter {
                tx.conn.execute(
                    "INSERT INTO _replicord_gc(origin_id, pruned_through) VALUES (?1, ?2)
                     ON CONFLICT(origin_id) DO UPDATE
                     SET pruned_through = MAX(pruned_through, excluded.pruned_through)",
                    rusqlite::params![origin.as_bytes().as_slice(), counter_to_i64(*counter)?],
                )?;
            }
        }
        let encoded_base = postcard::to_allocvec(&clock)?;
        tx.conn.execute(
            "INSERT INTO _replicord_baseline(id, snapshot_id, source, base, lamport)
             VALUES (0, ?1, ?2, ?3, ?4)",
            rusqlite::params![
                snapshot.header.snapshot_id.as_slice(),
                snapshot.header.source.as_bytes().as_slice(),
                encoded_base,
                counter_to_i64(snapshot.header.lamport)?
            ],
        )?;
        tx.conn.execute(
            "UPDATE _replicord_state SET lamport = MAX(lamport, ?1) WHERE id = 0",
            [counter_to_i64(snapshot.header.lamport)?],
        )?;
        tx.commit()?;
        self.has_baseline = true;
        self.invalidate_pending_drain();
        Ok(report)
    }
}

impl From<Stamp> for SnapshotStamp {
    fn from(stamp: Stamp) -> Self {
        Self::new(stamp)
    }
}

impl From<SnapshotStamp> for Stamp {
    fn from(stamp: SnapshotStamp) -> Self {
        Self {
            lamport: stamp.lamport,
            origin: stamp.origin,
            counter: stamp.counter,
        }
    }
}

fn upsert_baseline_presence(
    conn: &rusqlite::Connection,
    table: &str,
    pk: &[u8],
    kind: ChangeKind,
    stamp: SnapshotStamp,
) -> Result<()> {
    let existing: Option<(i64, Vec<u8>, i64)> = conn
        .query_row(
            "SELECT lamport, origin_id, counter FROM _replicord_baseline_presence
             WHERE table_name = ?1 AND pk = ?2",
            rusqlite::params![table, pk],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    if let Some((lamport, origin, counter)) = existing {
        let current = Stamp {
            lamport: u64::try_from(lamport)
                .map_err(|_| Error::CorruptMetadata("negative baseline lamport".into()))?,
            origin: schema::decode_peer_id(&origin)?,
            counter: u64::try_from(counter)
                .map_err(|_| Error::CorruptMetadata("negative baseline counter".into()))?,
        };
        if current >= stamp.into() {
            return Ok(());
        }
    }
    conn.execute(
        "INSERT INTO _replicord_baseline_presence
             (table_name, pk, kind, lamport, origin_id, counter)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(table_name, pk) DO UPDATE SET
             kind = excluded.kind,
             lamport = excluded.lamport,
             origin_id = excluded.origin_id,
             counter = excluded.counter",
        rusqlite::params![
            table,
            pk,
            kind.to_code(),
            counter_to_i64(stamp.lamport)?,
            stamp.origin.as_bytes().as_slice(),
            counter_to_i64(stamp.counter)?
        ],
    )?;
    Ok(())
}

fn upsert_baseline_column(
    conn: &rusqlite::Connection,
    table: &str,
    pk: &[u8],
    column: &str,
    stamp: SnapshotStamp,
) -> Result<()> {
    let existing: Option<(i64, Vec<u8>, i64)> = conn
        .query_row(
            "SELECT lamport, origin_id, counter FROM _replicord_baseline_column
             WHERE table_name = ?1 AND pk = ?2 AND column_name = ?3",
            rusqlite::params![table, pk, column],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    if let Some((lamport, origin, counter)) = existing {
        let current = Stamp {
            lamport: u64::try_from(lamport)
                .map_err(|_| Error::CorruptMetadata("negative baseline lamport".into()))?,
            origin: schema::decode_peer_id(&origin)?,
            counter: u64::try_from(counter)
                .map_err(|_| Error::CorruptMetadata("negative baseline counter".into()))?,
        };
        if current >= stamp.into() {
            return Ok(());
        }
    }
    conn.execute(
        "INSERT INTO _replicord_baseline_column
             (table_name, pk, column_name, lamport, origin_id, counter)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(table_name, pk, column_name) DO UPDATE SET
             lamport = excluded.lamport,
             origin_id = excluded.origin_id,
             counter = excluded.counter",
        rusqlite::params![
            table,
            pk,
            column,
            counter_to_i64(stamp.lamport)?,
            stamp.origin.as_bytes().as_slice(),
            counter_to_i64(stamp.counter)?
        ],
    )?;
    Ok(())
}
