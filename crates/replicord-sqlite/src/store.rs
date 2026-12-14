use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use replicord_core::{
    ApplyReport, Change, ChangeKind, Op, OpId, PeerId, ReplicaStore, Result as CoreResult,
    SqlValue, VersionVector,
};
use rusqlite::types::{ToSqlOutput, Value, ValueRef};
use rusqlite::{Connection, ErrorCode, OptionalExtension};

use crate::capture;
use crate::error::{Error, Result};
use crate::meta::{self, TableMeta, TableRegistry};
use crate::policy::{
    ConflictPolicy, Resolution, ResolveContext, Resolver, ResolverRegistry, TablePolicy,
};
use crate::schema;
use crate::values;

/// How strongly a commit must be flushed before it is acknowledged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Synchronous {
    /// Leave the application's `PRAGMA synchronous` untouched.
    AppDefault,
    /// `PRAGMA synchronous = FULL`: acknowledged commits survive power loss.
    Full,
}

/// How a replica is opened.
#[derive(Clone, Debug)]
pub struct ReplicaConfig {
    /// Stable identity of this replica. Must match the database on reopen.
    pub peer_id: PeerId,
    /// Commit durability.
    pub synchronous: Synchronous,
    /// How long to wait for a write lock.
    pub busy_timeout: Duration,
    /// Ceiling on operations parked because a dependency is missing.
    pub max_pending_ops: usize,
    /// Ceiling on the encoded bytes parked because a dependency is missing.
    ///
    /// Parked operations are resent and must not exhaust memory or disk while
    /// a gap in the log is repaired.
    pub max_pending_bytes: usize,
    /// Ceiling on peers whose progress is remembered for pruning safety.
    ///
    /// A remote id is recorded on every handshake and acknowledgement. Without
    /// a bound, a peer rotating identities could grow the table forever.
    pub max_known_peers: usize,
    /// Enable SQLite recursive triggers on this connection.
    ///
    /// Required for `INSERT OR REPLACE` to emit the implicit delete to the
    /// capture triggers. Off by default because it also changes how
    /// application-defined triggers interact.
    pub recursive_triggers: bool,
}

impl ReplicaConfig {
    /// Defaults: full durability, 5 s busy timeout, bounded pending, no
    /// recursive triggers.
    pub fn new(peer_id: PeerId) -> Self {
        Self {
            peer_id,
            synchronous: Synchronous::Full,
            busy_timeout: Duration::from_secs(5),
            max_pending_ops: 100_000,
            max_pending_bytes: 64 * 1024 * 1024,
            max_known_peers: 4096,
            recursive_triggers: false,
        }
    }
}

/// A SQLite database managed by Replicord.
///
/// All writes to replicated tables must go through this connection (or a
/// connection with the capture functions registered), because the capture
/// triggers call a connection-scoped function.
pub struct Replica {
    pub(crate) conn: Connection,
    pub(crate) peer_id: PeerId,
    pub(crate) capture: Arc<AtomicBool>,
    pub(crate) tables: TableRegistry,
    pub(crate) fingerprint: [u8; 32],
    pub(crate) has_baseline: bool,
    max_pending_ops: usize,
    max_pending_bytes: usize,
    max_known_peers: usize,
    pub(crate) sql: std::collections::BTreeMap<String, TableSql>,
    deps_sql_cache: DepsSqlCache,
    statement_cache_capacity: usize,
    resolvers: ResolverRegistry,
    pending_drain: Mutex<Option<PendingDrainState>>,
}

impl std::fmt::Debug for Replica {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Replica")
            .field("peer_id", &self.peer_id)
            .field("tables", &self.tables.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl Replica {
    /// Open or create a database and prepare it for replication.
    pub fn open(path: impl AsRef<Path>, config: ReplicaConfig) -> Result<Self> {
        let conn = Connection::open(path)?;
        Self::from_connection(conn, config)
    }

    /// Open a database whose registered tables changed on purpose, so they can
    /// be registered again with their new shape.
    ///
    /// This skips the schema-drift check only. Every other integrity check and
    /// migration still runs. Call `register_table_migrated` for the changed
    /// tables before writing to them.
    pub fn open_for_migration(path: impl AsRef<Path>, config: ReplicaConfig) -> Result<Self> {
        let conn = Connection::open(path)?;
        Self::from_connection_inner(conn, config, false)
    }

    /// Open a private in-memory database.
    pub fn open_in_memory(config: ReplicaConfig) -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::from_connection(conn, config)
    }

    /// Adopt an existing connection. The connection is used for all
    /// replication and must not have an open transaction.
    pub fn from_connection(conn: Connection, config: ReplicaConfig) -> Result<Self> {
        Self::from_connection_inner(conn, config, true)
    }

    fn from_connection_inner(
        conn: Connection,
        config: ReplicaConfig,
        verify_schema: bool,
    ) -> Result<Self> {
        check_sqlite_version()?;
        conn.busy_timeout(config.busy_timeout)?;
        if config.synchronous == Synchronous::Full {
            conn.pragma_update(None, "synchronous", "FULL")?;
        }
        if config.recursive_triggers {
            conn.pragma_update(None, "recursive_triggers", true)?;
        }
        schema::initialize(&conn, config.peer_id)?;

        let capture = Arc::new(AtomicBool::new(true));
        capture::register_functions(&conn, Arc::clone(&capture))?;

        schema::verify_clock_against_log(&conn)?;
        let tables = meta::load_tables(&conn)?;
        if verify_schema {
            meta::verify_registered_tables(&conn, &tables)?;
            // Recreate capture triggers so a dropped or edited trigger cannot
            // silently stop capturing writes.
            for meta in tables.values() {
                capture::install_triggers(&conn, meta)?;
            }
        }
        schema::ensure_winner_index(&conn)?;
        let fingerprint = schema::global_fingerprint(&tables)?;
        let statement_cache_capacity = statement_cache_capacity_for(&tables);
        conn.set_prepared_statement_cache_capacity(statement_cache_capacity);
        let has_baseline: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM _replicord_baseline WHERE id = 0)",
            [],
            |row| row.get(0),
        )?;
        let sql = tables
            .values()
            .map(|meta| (meta.name.clone(), build_table_sql(meta)))
            .collect();

        Ok(Self {
            conn,
            peer_id: config.peer_id,
            capture,
            tables,
            fingerprint,
            has_baseline,
            max_pending_ops: config.max_pending_ops,
            max_pending_bytes: config.max_pending_bytes,
            max_known_peers: config.max_known_peers,
            sql,
            deps_sql_cache: Mutex::new(std::collections::BTreeMap::new()),
            statement_cache_capacity,
            resolvers: ResolverRegistry::new(),
            pending_drain: Mutex::new(None),
        })
    }

    /// Grow (never shrink) the statement cache to cover the live tables.
    fn refresh_statement_cache_capacity(&mut self) {
        let needed = statement_cache_capacity_for(&self.tables);
        if needed > self.statement_cache_capacity {
            self.statement_cache_capacity = needed;
            self.conn.set_prepared_statement_cache_capacity(needed);
        }
    }

    /// The connection that owns the capture functions and triggers.
    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    /// This replica's configured identity.
    pub fn peer_id(&self) -> PeerId {
        self.peer_id
    }

    /// Give a copied database a new replica identity.
    ///
    /// This is for manual seeding: take a consistent copy of a stopped
    /// database, open the copy, call `rekey` with an unused identity, and use
    /// it as a new replica. The copied history remains valid and can be served;
    /// new writes use the new origin with a fresh counter. It is not a
    /// synchronization mechanism and must not be called on a database that
    /// another connection is writing.
    pub fn rekey(&mut self, peer_id: PeerId) -> Result<()> {
        if peer_id == self.peer_id {
            return Ok(());
        }
        let tx = ImmediateTx::begin(&self.conn)?;
        let used: bool = tx.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM _replicord_ops WHERE origin_id = ?1)
                 OR EXISTS(SELECT 1 FROM _replicord_clock
                           WHERE origin_id = ?1 AND applied > 0)
                 OR EXISTS(SELECT 1 FROM _replicord_baseline WHERE source = ?1)
                 OR EXISTS(SELECT 1 FROM _replicord_baseline_presence WHERE origin_id = ?1)
                 OR EXISTS(SELECT 1 FROM _replicord_baseline_column WHERE origin_id = ?1)",
            [peer_id.as_bytes().as_slice()],
            |row| row.get(0),
        )?;
        if used {
            return Err(Error::IdentityInUse(peer_id.to_hex()));
        }
        // A replica that has this identity as a known peer, a parked origin, or
        // a retained-history boundary is a live peer in this database's world.
        // Reusing it would create two replicas claiming one identity.
        let known: bool = tx.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM _replicord_peers WHERE peer_id = ?1)
                 OR EXISTS(SELECT 1 FROM _replicord_pending WHERE origin_id = ?1)
                 OR EXISTS(SELECT 1 FROM _replicord_gc WHERE origin_id = ?1)",
            [peer_id.as_bytes().as_slice()],
            |row| row.get(0),
        )?;
        if known {
            return Err(Error::IdentityAlreadyPeer(peer_id.to_hex()));
        }
        tx.conn.execute(
            "UPDATE _replicord_state SET peer_id = ?1 WHERE id = 0",
            [peer_id.as_bytes().as_slice()],
        )?;
        tx.conn.execute(
            "INSERT OR IGNORE INTO _replicord_clock(origin_id, applied) VALUES (?1, 0)",
            [peer_id.as_bytes().as_slice()],
        )?;
        tx.commit()?;
        self.peer_id = peer_id;
        self.invalidate_pending_drain();
        Ok(())
    }

    /// Fingerprint of registered table shapes and policies.
    pub fn schema_fingerprint(&self) -> [u8; 32] {
        self.fingerprint
    }

    /// Registered tables and their definitions.
    pub fn registered_tables(&self) -> impl Iterator<Item = &TableMeta> {
        self.tables.values()
    }

    /// Register a table for capture and replication with the report-only
    /// policy, or keep the policy it was already registered with.
    ///
    /// The table must already exist and have a non-null primary key. Calling
    /// this again with an unchanged definition reinstalls the triggers.
    pub fn register_table(&mut self, table: &str) -> Result<TableMeta> {
        let policy = self
            .tables
            .get(table)
            .map(|meta| meta.policy.clone())
            .unwrap_or_default();
        self.register_table_with_policy(table, policy)
    }

    /// Register a table and choose how concurrent writes are resolved.
    ///
    /// The policy is part of the replicated schema contract: peers whose
    /// policies differ refuse to synchronize. Changing a policy after data has
    /// been exchanged does not retroactively resolve recorded conflicts.
    pub fn register_table_with_policy(
        &mut self,
        table: &str,
        policy: TablePolicy,
    ) -> Result<TableMeta> {
        let lower = table.to_ascii_lowercase();
        let temporary: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_temp_master WHERE type = 'table' AND name = ?1)",
            [table],
            |row| row.get(0),
        )?;
        if temporary {
            return Err(Error::UnsupportedTable {
                table: table.to_owned(),
                reason: "temporary tables do not survive a reopen".into(),
            });
        }
        if lower.starts_with("_replicord_") || lower.starts_with("sqlite_") {
            return Err(Error::UnsupportedTable {
                table: table.to_owned(),
                reason: "reserved metadata or SQLite table namespace".into(),
            });
        }
        if self
            .tables
            .keys()
            .any(|name| name.eq_ignore_ascii_case(table) && name != table)
        {
            return Err(Error::UnsupportedTable {
                table: table.to_owned(),
                reason: "the table is already registered under a different case".into(),
            });
        }
        let mut inspected = meta::inspect_table(&self.conn, table)?;
        if let Some(existing) = self.tables.get(table) {
            if existing.fingerprint != inspected.fingerprint {
                return Err(Error::SchemaDrift {
                    table: table.to_owned(),
                });
            }
        }
        for column in policy.columns.keys() {
            if inspected.column_index(column).is_none() {
                return Err(Error::UnsupportedTable {
                    table: table.to_owned(),
                    reason: format!("policy names unknown column `{column}`"),
                });
            }
        }
        for choice in std::iter::once(&policy.default).chain(policy.columns.values()) {
            if let ConflictPolicy::Custom(name) = choice {
                if !self.resolvers.contains_key(name) {
                    return Err(Error::UnknownResolver(name.clone()));
                }
            }
        }
        inspected.policy = policy;

        let tx = ImmediateTx::begin(&self.conn)?;
        meta::save_table(tx.conn, &inspected)?;
        capture::install_triggers(tx.conn, &inspected)?;
        tx.commit()?;

        self.sql
            .insert(table.to_owned(), build_table_sql(&inspected));
        self.tables.insert(table.to_owned(), inspected.clone());
        self.refresh_statement_cache_capacity();
        schema::ensure_winner_index(&self.conn)?;
        self.fingerprint = schema::global_fingerprint(&self.tables)?;
        Ok(inspected)
    }

    /// Replace the stored definition of a table whose shape changed.
    ///
    /// The explicit migration counterpart of `register_table`. Old operations
    /// that reference removed columns will fail validation on peers; migrate
    /// every replica and expect the schema fingerprint to change.
    pub fn register_table_migrated(
        &mut self,
        table: &str,
        policy: TablePolicy,
    ) -> Result<TableMeta> {
        let mut inspected = meta::inspect_table(&self.conn, table)?;
        for column in policy.columns.keys() {
            if inspected.column_index(column).is_none() {
                return Err(Error::UnsupportedTable {
                    table: table.to_owned(),
                    reason: format!("policy names unknown column `{column}`"),
                });
            }
        }
        for choice in std::iter::once(&policy.default).chain(policy.columns.values()) {
            if let ConflictPolicy::Custom(name) = choice {
                if !self.resolvers.contains_key(name) {
                    return Err(Error::UnknownResolver(name.clone()));
                }
            }
        }
        inspected.policy = policy;

        let tx = ImmediateTx::begin(&self.conn)?;
        meta::save_table(tx.conn, &inspected)?;
        capture::install_triggers(tx.conn, &inspected)?;
        tx.commit()?;

        self.sql
            .insert(table.to_owned(), build_table_sql(&inspected));
        self.tables.insert(table.to_owned(), inspected.clone());
        self.refresh_statement_cache_capacity();
        schema::ensure_winner_index(&self.conn)?;
        self.fingerprint = schema::global_fingerprint(&self.tables)?;
        Ok(inspected)
    }

    /// Stop replicating a table without deleting its data or history.
    ///
    /// Capture triggers are removed and the registration is forgotten, so the
    /// table can be dropped or renamed without breaking the next open. Existing
    /// operations for the table remain in the log; peers that still replicate
    /// it will refuse to synchronize because the schema fingerprint changed.
    /// Call this on every replica before dropping the table.
    pub fn unregister_table(&mut self, table: &str) -> Result<bool> {
        let key = self
            .tables
            .keys()
            .find(|name| name.eq_ignore_ascii_case(table))
            .cloned()
            .unwrap_or_else(|| table.to_owned());
        let tx = ImmediateTx::begin(&self.conn)?;
        capture::drop_capture_triggers(tx.conn, &key)?;
        for (op, _) in load_pending(tx.conn)? {
            if op.table.eq_ignore_ascii_case(&key) {
                delete_pending(tx.conn, op.id)?;
            }
        }
        let deleted = tx.conn.execute(
            "DELETE FROM _replicord_tables WHERE table_name = ?1",
            [&key],
        )?;
        tx.commit()?;

        self.tables.remove(&key);
        self.sql.remove(&key);
        self.refresh_statement_cache_capacity();
        schema::ensure_winner_index(&self.conn)?;
        self.fingerprint = schema::global_fingerprint(&self.tables)?;
        self.invalidate_pending_drain();
        Ok(deleted > 0)
    }

    /// Register a named resolver used by `ConflictPolicy::Custom`.
    ///
    /// Resolvers must be deterministic. The registry is not persisted; it must
    /// be rebuilt after opening the database.
    pub fn register_resolver(&mut self, name: &str, resolver: Arc<dyn Resolver>) {
        self.resolvers.insert(name.to_owned(), resolver);
    }

    /// Highest local counter in use; the next local operation uses +1.
    pub fn local_counter(&self) -> Result<u64> {
        let applied: i64 = self.conn.query_row(
            "SELECT applied FROM _replicord_clock WHERE origin_id = ?1",
            [self.peer_id.as_bytes().as_slice()],
            |row| row.get(0),
        )?;
        u64::try_from(applied).map_err(|_| Error::CorruptMetadata("negative local counter".into()))
    }

    /// Operations parked on a missing dependency.
    pub fn pending_count(&self) -> Result<usize> {
        let count: i64 =
            self.conn
                .query_row("SELECT count(*) FROM _replicord_pending", [], |row| {
                    row.get(0)
                })?;
        Ok(count as usize)
    }

    /// Total operations in the log, local and remote.
    pub fn op_count(&self) -> Result<usize> {
        let count: i64 = self
            .conn
            .query_row("SELECT count(*) FROM _replicord_ops", [], |row| row.get(0))?;
        Ok(count as usize)
    }

    /// Conflicts persisted for application inspection, oldest first.
    ///
    /// Loads every conflict. Use [`Replica::conflicts_page`] when the table may
    /// be large.
    pub fn conflicts(&self) -> Result<Vec<ConflictRecord>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT id, op_origin, op_counter, table_name, pk, column_name, reason
             FROM _replicord_conflicts ORDER BY id",
        )?;
        let rows = statement
            .query_map([], conflict_columns)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        decode_conflicts(rows)
    }

    /// One page of persisted conflicts, oldest first.
    ///
    /// `after_id` continues from the last id of the previous page. `limit` is
    /// capped at 1,000 entries so a single call cannot exhaust memory.
    pub fn conflicts_page(
        &self,
        limit: usize,
        after_id: Option<i64>,
    ) -> Result<Vec<ConflictRecord>> {
        let limit = limit.min(1_000);
        if limit == 0 {
            return Ok(Vec::new());
        }
        let after = after_id.unwrap_or(0);
        let mut statement = self.conn.prepare_cached(
            "SELECT id, op_origin, op_counter, table_name, pk, column_name, reason
             FROM _replicord_conflicts WHERE id > ?1 ORDER BY id LIMIT ?2",
        )?;
        let rows = statement
            .query_map(rusqlite::params![after, limit as i64], conflict_columns)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        decode_conflicts(rows)
    }

    /// Mark one persisted conflict as handled by the application.
    pub fn dismiss_conflict(&self, id: i64) -> Result<bool> {
        let deleted = self
            .conn
            .execute("DELETE FROM _replicord_conflicts WHERE id = ?1", [id])?;
        Ok(deleted > 0)
    }

    /// Remove every persisted conflict. Returns how many were removed.
    pub fn clear_conflicts(&self) -> Result<usize> {
        let deleted = self.conn.execute("DELETE FROM _replicord_conflicts", [])?;
        Ok(deleted)
    }

    /// Everything this replica holds, as a contiguous prefix per origin.
    pub fn summary(&self) -> Result<VersionVector> {
        read_clock(&self.conn)
    }

    /// Incremental export: operations this replica holds that `peer` does not.
    ///
    /// Returns [`Error::HistoryPruned`] when the peer needs an operation below
    /// the prefix this replica has retained. Sending the remaining suffix would
    /// not be applicable, so the caller must seed the peer instead.
    pub fn ops_after(
        &self,
        peer: &VersionVector,
        limit: usize,
        max_bytes: usize,
    ) -> Result<Vec<Op>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let clock = read_clock(&self.conn)?;
        let deficits: Vec<(PeerId, u64)> = clock
            .iter()
            .filter(|(origin, applied)| **applied > peer.get(origin))
            .map(|(origin, applied)| (*origin, *applied))
            .collect();
        if deficits.is_empty() {
            return Ok(Vec::new());
        }
        let per_origin = (limit / deficits.len()).max(1);

        let mut pruned = self
            .conn
            .prepare_cached("SELECT pruned_through FROM _replicord_gc WHERE origin_id = ?1")?;
        for (origin, _applied) in &deficits {
            let from = peer.get(origin);
            let through: Option<i64> = pruned
                .query_row([origin.as_bytes().as_slice()], |row| row.get(0))
                .optional()?;
            if let Some(through) = through {
                let through = u64::try_from(through).unwrap_or(0);
                if from < through {
                    return Err(Error::HistoryPruned {
                        origin: origin.to_hex(),
                        needed: from.saturating_add(1),
                        retained_from: through.saturating_add(1),
                    });
                }
            }
        }

        let mut result = Vec::new();
        let mut total_bytes = 0usize;
        let mut next: Vec<u64> = deficits
            .iter()
            .map(|(origin, _)| peer.get(origin))
            .collect();
        for (index, (origin, applied)) in deficits.iter().enumerate() {
            if result.len() >= limit {
                break;
            }
            let take = (limit - result.len()).min(per_origin);
            if self.append_ops_from_origin(
                *origin,
                *applied,
                &mut next[index],
                take,
                max_bytes,
                &mut total_bytes,
                &mut result,
            )? {
                return Ok(result);
            }
        }
        // The fair share can leave capacity unused when an origin has fewer
        // operations than its allotment. Give the remainder to origins that
        // still have history, so a mixed batch is not artificially small.
        for (index, (origin, applied)) in deficits.iter().enumerate() {
            if result.len() >= limit {
                break;
            }
            let take = limit - result.len();
            if self.append_ops_from_origin(
                *origin,
                *applied,
                &mut next[index],
                take,
                max_bytes,
                &mut total_bytes,
                &mut result,
            )? {
                break;
            }
        }
        Ok(result)
    }

    /// Append up to `take` operations from one origin, starting at `from`.
    /// Returns true when the byte budget stopped the export.
    #[allow(clippy::too_many_arguments)]
    fn append_ops_from_origin(
        &self,
        origin: PeerId,
        applied: u64,
        from: &mut u64,
        take: usize,
        max_bytes: usize,
        total_bytes: &mut usize,
        result: &mut Vec<Op>,
    ) -> Result<bool> {
        if take == 0 || *from >= applied {
            return Ok(false);
        }
        let to = applied.min(from.saturating_add(take as u64));
        let mut statement = self.conn.prepare_cached(
            "SELECT counter, lamport, table_name, pk, kind, column_name, before_val, after_val
             FROM _replicord_ops
             WHERE origin_id = ?1 AND counter > ?2 AND counter <= ?3
             ORDER BY counter LIMIT ?4",
        )?;
        let rows = statement
            .query_map(
                rusqlite::params![
                    origin.as_bytes().as_slice(),
                    counter_to_i64(*from)?,
                    counter_to_i64(applied)?,
                    take as i64
                ],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Vec<u8>>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, Option<String>>(5)?,
                        row.get::<_, Option<Vec<u8>>>(6)?,
                        row.get::<_, Option<Vec<u8>>>(7)?,
                    ))
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut deps = read_deps_range(&self.conn, &origin, *from, to)?;
        for (counter, lamport, table, pk, kind, column, before, after) in rows {
            let counter = u64::try_from(counter)
                .map_err(|_| Error::CorruptMetadata("negative op counter".into()))?;
            let lamport = u64::try_from(lamport)
                .map_err(|_| Error::CorruptMetadata("negative lamport".into()))?;
            let kind = ChangeKind::from_code(kind)
                .ok_or_else(|| Error::CorruptMetadata(format!("unknown change kind {kind}")))?;
            let op = Op {
                id: OpId::new(origin, counter),
                deps: deps.remove(&counter).unwrap_or_default(),
                lamport,
                table,
                pk: values::decode_row(&pk)?,
                change: match kind {
                    ChangeKind::Insert => Change::Insert {
                        row: values::decode_row(after.as_deref().ok_or_else(|| {
                            Error::CorruptMetadata("insert op without row".into())
                        })?)?,
                    },
                    ChangeKind::Delete => Change::Delete {
                        row: values::decode_row(before.as_deref().ok_or_else(|| {
                            Error::CorruptMetadata("delete op without row".into())
                        })?)?,
                    },
                    ChangeKind::Update => Change::Update {
                        column: column.ok_or_else(|| {
                            Error::CorruptMetadata("update op without column".into())
                        })?,
                        before: values::decode_value(before.as_deref().ok_or_else(|| {
                            Error::CorruptMetadata("update op without before value".into())
                        })?)?,
                        after: values::decode_value(after.as_deref().ok_or_else(|| {
                            Error::CorruptMetadata("update op without after value".into())
                        })?)?,
                    },
                },
            };
            let size = op
                .approximate_size()
                .saturating_add(op.deps.len().saturating_mul(40));
            if !result.is_empty() && total_bytes.saturating_add(size) > max_bytes {
                return Ok(true);
            }
            *total_bytes = total_bytes.saturating_add(size);
            *from = (*from).max(counter);
            result.push(op);
        }
        Ok(false)
    }

    /// Store what a peer reported holding. Used for pruning safety.
    pub fn record_peer_progress(&self, peer: PeerId, applied: &VersionVector) -> Result<()> {
        let known: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM _replicord_peers WHERE peer_id = ?1)",
            [peer.as_bytes().as_slice()],
            |row| row.get(0),
        )?;
        if !known {
            let count: i64 =
                self.conn
                    .query_row("SELECT count(*) FROM _replicord_peers", [], |row| {
                        row.get(0)
                    })?;
            if count as usize >= self.max_known_peers {
                return Err(Error::ResourceLimit(format!(
                    "peer table reached the configured maximum of {} entries",
                    self.max_known_peers
                )));
            }
        }
        let encoded = postcard::to_allocvec(applied)?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs() as i64)
            .unwrap_or(0);
        self.conn.execute(
            "INSERT INTO _replicord_peers(peer_id, applied, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(peer_id) DO UPDATE SET applied = excluded.applied, updated_at = excluded.updated_at",
            rusqlite::params![peer.as_bytes().as_slice(), encoded, now],
        )?;
        Ok(())
    }

    /// Last acknowledged prefix reported by a peer.
    pub fn peer_progress(&self, peer: PeerId) -> Result<Option<VersionVector>> {
        let encoded: Option<Vec<u8>> = self
            .conn
            .query_row(
                "SELECT applied FROM _replicord_peers WHERE peer_id = ?1",
                [peer.as_bytes().as_slice()],
                |row| row.get(0),
            )
            .optional()?;
        encoded
            .map(|bytes| {
                postcard::from_bytes::<VersionVector>(&bytes).map_err(|error| {
                    Error::CorruptMetadata(format!("peer progress vector: {error}"))
                })
            })
            .transpose()
    }

    /// How many peers have reported an acknowledged prefix.
    pub fn peer_count(&self) -> Result<usize> {
        let count: i64 =
            self.conn
                .query_row("SELECT count(*) FROM _replicord_peers", [], |row| {
                    row.get(0)
                })?;
        Ok(count as usize)
    }

    /// Delete operation history that every known peer has already applied.
    ///
    /// Pruning is conservative: it does nothing if no peer has reported
    /// progress, never deletes the newest `min_retained_per_origin` operations
    /// of an origin, and keeps the winning operation for every row and column
    /// of tables that use a resolved (LWW or custom) policy, because those
    /// operations are needed to decide future conflicts.
    pub fn prune_history(&self, policy: &PrunePolicy) -> Result<PruneReport> {
        let retain = policy.min_retained_per_origin.max(1);
        let peers = self.known_peer_progress()?;
        if peers.is_empty() {
            return Ok(PruneReport::default());
        }
        let clock = read_clock(&self.conn)?;
        if clock.is_empty() {
            return Ok(PruneReport::default());
        }

        let tx = ImmediateTx::begin(&self.conn)?;
        let before: i64 = tx
            .conn
            .query_row("SELECT count(*) FROM _replicord_ops", [], |row| row.get(0))?;

        let lww_tables: Vec<&str> = self
            .tables
            .values()
            .filter(|meta| policy_is_resolved(&meta.policy))
            .map(|meta| meta.name.as_str())
            .collect();

        tx.conn
            .execute_batch("DROP TABLE IF EXISTS temp._replicord_keep")?;
        tx.conn.execute_batch(
            "CREATE TEMP TABLE _replicord_keep(
                 origin_id BLOB NOT NULL,
                 counter   INTEGER NOT NULL,
                 PRIMARY KEY (origin_id, counter)
             )",
        )?;
        if !lww_tables.is_empty() {
            let names = lww_tables
                .iter()
                .map(|name| capture::quote_literal_for_sql(name))
                .collect::<Vec<_>>()
                .join(", ");
            // Presence winners (insert/delete) and per-column winners are the
            // only operations future conflict decisions can reference.
            tx.conn.execute_batch(&format!(
                "INSERT OR IGNORE INTO temp._replicord_keep
                 SELECT origin_id, counter FROM (
                     SELECT origin_id, counter,
                            ROW_NUMBER() OVER (
                                PARTITION BY table_name, pk
                                ORDER BY lamport DESC, origin_id DESC, counter DESC
                            ) AS rank
                     FROM _replicord_ops
                     WHERE kind IN (1, 3) AND table_name IN ({names})
                 ) WHERE rank = 1;
                 INSERT OR IGNORE INTO temp._replicord_keep
                 SELECT origin_id, counter FROM (
                     SELECT origin_id, counter,
                            ROW_NUMBER() OVER (
                                PARTITION BY table_name, pk, column_name
                                ORDER BY lamport DESC, origin_id DESC, counter DESC
                            ) AS rank
                     FROM _replicord_ops
                     WHERE kind = 2 AND table_name IN ({names})
                 ) WHERE rank = 1;"
            ))?;
        }

        for (origin, applied) in clock.iter() {
            let mut safe = *applied;
            for (_, progress) in &peers {
                safe = safe.min(progress.get(origin));
            }
            let threshold = safe.min(applied.saturating_sub(retain));
            if threshold == 0 {
                continue;
            }
            let deleted: Option<i64> = tx
                .conn
                .query_row(
                    "SELECT MAX(counter) FROM _replicord_ops
                     WHERE origin_id = ?1 AND counter <= ?2
                       AND NOT EXISTS (
                           SELECT 1 FROM temp._replicord_keep k
                           WHERE k.origin_id = _replicord_ops.origin_id
                             AND k.counter = _replicord_ops.counter
                       )",
                    rusqlite::params![origin.as_bytes().as_slice(), counter_to_i64(threshold)?],
                    |row| row.get::<_, Option<i64>>(0),
                )
                .optional()?
                .flatten();
            tx.conn.execute(
                "DELETE FROM _replicord_ops
                 WHERE origin_id = ?1 AND counter <= ?2
                   AND NOT EXISTS (
                       SELECT 1 FROM temp._replicord_keep k
                       WHERE k.origin_id = _replicord_ops.origin_id
                         AND k.counter = _replicord_ops.counter
                   )",
                rusqlite::params![origin.as_bytes().as_slice(), counter_to_i64(threshold)?],
            )?;
            if let Some(deleted) = deleted {
                tx.conn.execute(
                    "INSERT INTO _replicord_gc(origin_id, pruned_through) VALUES (?1, ?2)
                     ON CONFLICT(origin_id) DO UPDATE
                     SET pruned_through = MAX(pruned_through, excluded.pruned_through)",
                    rusqlite::params![origin.as_bytes().as_slice(), deleted],
                )?;
            }
        }

        tx.conn.execute(
            "DELETE FROM _replicord_op_deps
             WHERE NOT EXISTS (
                 SELECT 1 FROM _replicord_ops o
                 WHERE o.origin_id = _replicord_op_deps.origin_id
                   AND o.counter = _replicord_op_deps.counter
             )",
            [],
        )?;
        tx.conn
            .execute_batch("DROP TABLE IF EXISTS temp._replicord_keep")?;

        let after: i64 = tx
            .conn
            .query_row("SELECT count(*) FROM _replicord_ops", [], |row| row.get(0))?;
        tx.commit()?;
        Ok(PruneReport {
            deleted_ops: (before - after).max(0) as usize,
            retained_ops: after.max(0) as usize,
        })
    }

    fn known_peer_progress(&self) -> Result<Vec<(PeerId, VersionVector)>> {
        let mut statement = self
            .conn
            .prepare_cached("SELECT peer_id, applied FROM _replicord_peers")?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.into_iter()
            .map(|(peer, applied)| {
                let peer = schema::decode_peer_id(&peer)?;
                let applied = postcard::from_bytes::<VersionVector>(&applied)
                    .map_err(|error| Error::CorruptMetadata(format!("peer progress: {error}")))?;
                Ok((peer, applied))
            })
            .collect()
    }

    fn with_pending_drain<R>(&self, f: impl FnOnce(&mut Option<PendingDrainState>) -> R) -> R {
        match self.pending_drain.lock() {
            Ok(mut guard) => f(&mut guard),
            Err(poisoned) => f(&mut poisoned.into_inner()),
        }
    }

    fn pending_drain_state(&self) -> Option<PendingDrainState> {
        self.with_pending_drain(|state| state.clone())
    }

    fn store_pending_drain_state(&self, state: PendingDrainState) {
        self.with_pending_drain(|current| *current = Some(state));
    }

    pub(crate) fn invalidate_pending_drain(&self) {
        self.with_pending_drain(|current| *current = None);
    }

    /// Validate and apply a batch atomically. Safe to call with duplicates and
    /// with operations whose dependencies have not arrived yet.
    pub fn apply_ops(&self, ops: &[Op]) -> Result<ApplyReport> {
        if ops.is_empty() {
            return Ok(ApplyReport::default());
        }
        if ops.len() > replicord_core::MAX_OPS_PER_MESSAGE {
            return Err(Error::ResourceLimit(format!(
                "batch has {} operations, limit is {}",
                ops.len(),
                replicord_core::MAX_OPS_PER_MESSAGE
            )));
        }
        // Read before BEGIN: a read inside the write transaction may not
        // reflect commits from other connections made before it. Own
        // connection writes do not change this counter.
        let data_version: i64 = self
            .conn
            .pragma_query_value(None, "data_version", |row| row.get::<_, i64>(0))?;
        let tx = ImmediateTx::begin(&self.conn)?;
        let capture_guard = CaptureOff::new(Arc::clone(&self.capture));
        let mut clock = read_clock(tx.conn)?;
        let mut report = ApplyReport::default();
        let mut pending = pending_usage(tx.conn)?;
        // The stored state is a fixpoint claim: at its clock, no parked
        // operation was ready. A parked count that no longer matches the
        // claim means the pending set changed outside apply_ops (another
        // connection parked or removed operations), so the claim is stale.
        // A data_version change means another connection committed since
        // the claim, which can swap the parked set for a different one of
        // the same size; the claim is stale then too.
        let mut drain_state = self.pending_drain_state();
        if drain_state.as_ref().is_some_and(|state| {
            state.pending_ops != pending.ops || state.data_version != data_version
        }) {
            drain_state = None;
        }
        let mut max_lamport = 0u64;
        let mut new_blockers: BTreeSet<PeerId> = BTreeSet::new();

        for op in ops {
            max_lamport = max_lamport.max(self.consider(
                tx.conn,
                op,
                &mut clock,
                &mut report,
                &mut pending,
                &mut new_blockers,
            )?);
        }
        // Ready parked operations can only appear when an origin that a
        // parked operation depends on (or the origin of a parked operation
        // itself, for duplicate cleanup) has advanced past the fixpoint
        // clock. Advancement of any other origin cannot change readiness,
        // because dependencies against every other origin were already
        // satisfied at the fixpoint and remain satisfied.
        let should_drain = match &drain_state {
            None => true,
            Some(state) => state
                .blockers
                .iter()
                .chain(new_blockers.iter())
                .any(|origin| clock.get(origin) > state.clock.get(origin)),
        };
        let mut drained_blockers: BTreeSet<PeerId> = BTreeSet::new();
        if should_drain {
            let (drain_max, blockers) =
                self.drain_pending(tx.conn, &mut clock, &mut report, &mut pending)?;
            max_lamport = max_lamport.max(drain_max);
            drained_blockers = blockers;
        }
        advance_lamport(tx.conn, max_lamport)?;

        // Durability only needs the final prefix per origin for this commit;
        // intermediate values were evaluated in memory.
        persist_clock(tx.conn, &clock)?;
        tx.commit()?;
        drop(capture_guard);
        // Publish the fixpoint claim only after the commit succeeds. When the
        // drain was skipped, no blocker origin advanced, so the claim moves
        // to the current clock with the enlarged blocker set: operations
        // parked by this batch were verified not ready at this clock.
        let blockers = if should_drain {
            drained_blockers
        } else {
            let mut blockers = drain_state
                .as_ref()
                .map(|state| state.blockers.clone())
                .unwrap_or_default();
            blockers.extend(new_blockers);
            blockers
        };
        // The batch-start data_version is stored with the claim. The
        // IMMEDIATE transaction blocked other writers during the batch
        // and own writes do not change the counter, so the value is exact
        // at publication; external commits after publication bump it and
        // are detected at the next batch.
        self.store_pending_drain_state(PendingDrainState {
            clock,
            blockers,
            pending_ops: pending.ops,
            data_version,
        });
        Ok(report)
    }

    fn consider(
        &self,
        conn: &Connection,
        op: &Op,
        clock: &mut VersionVector,
        report: &mut ApplyReport,
        pending_usage: &mut PendingUsage,
        new_blockers: &mut BTreeSet<PeerId>,
    ) -> Result<u64> {
        op.validate().map_err(|error| Error::InvalidOperation {
            op: op.id.to_string(),
            table: op.table.clone(),
            reason: error.to_string(),
        })?;
        ensure_counter_fits(op.id.counter)?;

        let held = clock.get(&op.id.origin);
        if op.id.origin == self.peer_id && op.id.counter > held {
            return Err(Error::InvalidOperation {
                op: op.id.to_string(),
                table: op.table.clone(),
                reason: "operation claims this replica's identity".into(),
            });
        }
        if op.id.counter <= held {
            report.duplicates += 1;
            return Ok(0);
        }
        if !deps_satisfied(&op.deps, clock) {
            new_blockers.insert(op.id.origin);
            for (dep_origin, dep_counter) in op.deps.iter() {
                if *dep_counter > clock.get(dep_origin) {
                    new_blockers.insert(*dep_origin);
                }
            }
            if pending_contains(conn, op.id)? {
                report.duplicates += 1;
            } else {
                let encoded = postcard::to_allocvec(op)?;
                if pending_usage.ops >= self.max_pending_ops {
                    return Err(Error::ResourceLimit(format!(
                        "{} parked operations reached the configured maximum of {}",
                        pending_usage.ops, self.max_pending_ops
                    )));
                }
                let projected = pending_usage.bytes.saturating_add(encoded.len());
                if projected > self.max_pending_bytes {
                    return Err(Error::ResourceLimit(format!(
                        "this operation would park {projected} bytes, above the configured maximum of {}",
                        self.max_pending_bytes
                    )));
                }
                store_pending(conn, op, &encoded)?;
                pending_usage.ops += 1;
                pending_usage.bytes = projected;
                report.buffered += 1;
            }
            return Ok(0);
        }
        self.apply_ready(conn, op, clock, report)
    }

    fn apply_ready(
        &self,
        conn: &Connection,
        op: &Op,
        clock: &mut VersionVector,
        report: &mut ApplyReport,
    ) -> Result<u64> {
        let expected = clock.get(&op.id.origin) + 1;
        if op.id.counter != expected {
            return Err(Error::InvalidOperation {
                op: op.id.to_string(),
                table: op.table.clone(),
                reason: format!("expected counter {expected}, got {}", op.id.counter),
            });
        }
        if clock.get(&op.id.origin) == 0 && clock.len() >= replicord_core::MAX_SUMMARY_ENTRIES {
            return Err(Error::ResourceLimit(format!(
                "more than {} origin peers",
                replicord_core::MAX_SUMMARY_ENTRIES
            )));
        }
        let meta = self
            .tables
            .get(&op.table)
            .ok_or_else(|| Error::TableNotRegistered {
                table: op.table.clone(),
            })?;
        validate_for_table(op, meta)?;

        let outcome = self.write_change(conn, op, meta)?;
        log_op(conn, &self.deps_sql_cache, op, outcome.status())?;
        if let Outcome::Conflict(reason) = &outcome {
            record_conflict(conn, op, meta, reason)?;
            report.conflicts += 1;
        }
        if matches!(outcome, Outcome::Superseded) {
            report.superseded += 1;
        }

        clock.observe(op.id.origin, op.id.counter);
        report.applied += 1;
        Ok(op.lamport)
    }

    fn write_change(&self, conn: &Connection, op: &Op, meta: &TableMeta) -> Result<Outcome> {
        let sql = self
            .sql
            .get(&meta.name)
            .ok_or_else(|| Error::TableNotRegistered {
                table: meta.name.clone(),
            })?;
        match &op.change {
            Change::Insert { row } => match &meta.policy.default {
                ConflictPolicy::ReportOnly => self.report_only_insert(conn, sql, row),
                // Presence conflicts have no single column on which a custom
                // resolver could decide, so custom tables use the same
                // deterministic rule as LWW for insert/delete.
                ConflictPolicy::Lww | ConflictPolicy::Custom(_) => {
                    self.lww_insert(conn, op, meta, sql, row)
                }
            },
            Change::Delete { row } => match &meta.policy.default {
                ConflictPolicy::ReportOnly => self.report_only_delete(conn, op, meta, sql, row),
                ConflictPolicy::Lww | ConflictPolicy::Custom(_) => {
                    self.lww_delete(conn, op, meta, sql)
                }
            },
            Change::Update {
                column,
                before,
                after,
            } => match meta.policy.for_column(column).clone() {
                ConflictPolicy::ReportOnly => {
                    self.report_only_update(conn, op, meta, sql, column, before, after)
                }
                ConflictPolicy::Lww => self.lww_update(conn, op, meta, sql, column, after),
                ConflictPolicy::Custom(_) => self.custom_update(conn, op, meta, sql, column, after),
            },
        }
    }

    fn report_only_insert(
        &self,
        conn: &Connection,
        sql: &TableSql,
        row: &[SqlValue],
    ) -> Result<Outcome> {
        match insert_row(conn, &sql.insert, row) {
            Ok(()) => Ok(Outcome::Applied),
            Err(Error::Sqlite(error)) if is_constraint_violation(&error) => {
                Ok(Outcome::Conflict(format!("constraint violation: {error}")))
            }
            Err(error) => Err(error),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn report_only_update(
        &self,
        conn: &Connection,
        op: &Op,
        meta: &TableMeta,
        sql: &TableSql,
        column: &str,
        before: &SqlValue,
        after: &SqlValue,
    ) -> Result<Outcome> {
        if column_winner(conn, meta, &op.pk, column, self.has_baseline)?.is_none()
            && presence_winner(conn, meta, &op.pk, self.has_baseline)?.is_none()
        {
            return Ok(Outcome::Conflict(
                "row exists outside the replication log".into(),
            ));
        }
        // Conditional update: a single statement covers the common case, and
        // the before-value comparison is null-safe (`IS`).
        let statement =
            sql.update_report_only
                .get(column)
                .ok_or_else(|| Error::TableNotRegistered {
                    table: op.table.clone(),
                })?;
        let mut params = Vec::with_capacity(op.pk.len() + 2);
        params.push(after);
        params.extend(op.pk.iter());
        params.push(before);
        let executed = {
            let mut update = conn.prepare_cached(statement)?;
            update.execute(rusqlite::params_from_iter(
                params.iter().copied().map(values::Param),
            ))
        };
        match executed {
            Ok(1) => Ok(Outcome::Applied),
            Ok(_) => match read_column(conn, sql, &op.pk, column)? {
                None => Ok(Outcome::Conflict("row does not exist for update".into())),
                Some(current) if current == *after => Ok(Outcome::Noop),
                Some(_) => Ok(Outcome::Conflict(
                    "local value changed since the operation was created".into(),
                )),
            },
            Err(error) if is_constraint_violation(&error) => {
                Ok(Outcome::Conflict(format!("constraint violation: {error}")))
            }
            Err(error) => Err(error.into()),
        }
    }

    fn report_only_delete(
        &self,
        conn: &Connection,
        op: &Op,
        meta: &TableMeta,
        sql: &TableSql,
        before: &[SqlValue],
    ) -> Result<Outcome> {
        if presence_winner(conn, meta, &op.pk, self.has_baseline)?.is_none() {
            return Ok(Outcome::Conflict(
                "row exists outside the replication log".into(),
            ));
        }
        match read_row(conn, sql, meta.columns.len(), &op.pk)? {
            None => Ok(Outcome::Noop),
            Some(current) if current != before => Ok(Outcome::Conflict(
                "row changed since the operation was created".into(),
            )),
            Some(_) => {
                let executed = {
                    let mut delete = conn.prepare_cached(&sql.delete)?;
                    delete.execute(rusqlite::params_from_iter(op.pk.iter().map(values::Param)))
                };
                match executed {
                    Ok(0) => Ok(Outcome::Noop),
                    Ok(_) => Ok(Outcome::Applied),
                    Err(error) if is_constraint_violation(&error) => {
                        Ok(Outcome::Conflict(format!("constraint violation: {error}")))
                    }
                    Err(error) => Err(error.into()),
                }
            }
        }
    }

    /// Keep columns whose logged winner is newer than an insert that replaces
    /// the row. Without this, an insert authored before a concurrent column
    /// update would overwrite it whenever it arrived second.
    fn merge_insert_over(
        &self,
        conn: &Connection,
        meta: &TableMeta,
        pk: &[SqlValue],
        incoming: &[SqlValue],
        existing: &[SqlValue],
        stamp: Stamp,
    ) -> Result<Vec<SqlValue>> {
        let mut merged = incoming.to_vec();
        for (index, column) in meta.columns.iter().enumerate() {
            if meta.pk_columns.contains(column) {
                continue;
            }
            if let Some(winner) = column_winner(conn, meta, pk, column, self.has_baseline)? {
                if winner > stamp {
                    merged[index] = existing[index].clone();
                }
            }
        }
        Ok(merged)
    }

    fn lww_insert(
        &self,
        conn: &Connection,
        op: &Op,
        meta: &TableMeta,
        sql: &TableSql,
        row: &[SqlValue],
    ) -> Result<Outcome> {
        let incoming = stamp_of(op);
        let winner = presence_winner(conn, meta, &op.pk, self.has_baseline)?;
        match read_row(conn, sql, meta.columns.len(), &op.pk)? {
            Some(existing) => match winner {
                Some(winner) if incoming > winner.stamp => {
                    // An insert replaces the row, but a column whose logged
                    // winner is newer than this insert must survive. Otherwise
                    // delivery order decides between a concurrent insert and a
                    // newer update.
                    let merged =
                        self.merge_insert_over(conn, meta, &op.pk, row, &existing, incoming)?;
                    if merged == existing {
                        return Ok(Outcome::Noop);
                    }
                    match replace_row(conn, sql, &op.pk, &merged)? {
                        None => Ok(Outcome::Applied),
                        Some(reason) => Ok(Outcome::Conflict(reason)),
                    }
                }
                Some(_) => Ok(Outcome::Superseded),
                // A row with no logged provenance is left alone: replacing it
                // would destroy data this replica never captured.
                None => Ok(Outcome::Conflict(
                    "row exists outside the replication log".into(),
                )),
            },
            None => {
                if let Some(winner) = winner {
                    if winner.kind == ChangeKind::Delete && incoming <= winner.stamp {
                        return Ok(Outcome::Superseded);
                    }
                }
                self.report_only_insert(conn, sql, row)
            }
        }
    }

    fn lww_delete(
        &self,
        conn: &Connection,
        op: &Op,
        meta: &TableMeta,
        sql: &TableSql,
    ) -> Result<Outcome> {
        if read_row(conn, sql, meta.columns.len(), &op.pk)?.is_none() {
            return Ok(Outcome::Noop);
        }
        let incoming = stamp_of(op);
        match presence_winner(conn, meta, &op.pk, self.has_baseline)? {
            Some(winner) if incoming <= winner.stamp => return Ok(Outcome::Superseded),
            None => {
                return Ok(Outcome::Conflict(
                    "row exists outside the replication log".into(),
                ))
            }
            Some(_) => {}
        }
        let executed = {
            let mut delete = conn.prepare_cached(&sql.delete)?;
            delete.execute(rusqlite::params_from_iter(op.pk.iter().map(values::Param)))
        };
        match executed {
            Ok(_) => Ok(Outcome::Applied),
            Err(error) if is_constraint_violation(&error) => {
                Ok(Outcome::Conflict(format!("constraint violation: {error}")))
            }
            Err(error) => Err(error.into()),
        }
    }

    fn lww_update(
        &self,
        conn: &Connection,
        op: &Op,
        meta: &TableMeta,
        sql: &TableSql,
        column: &str,
        after: &SqlValue,
    ) -> Result<Outcome> {
        let incoming = stamp_of(op);
        let current = read_column(conn, sql, &op.pk, column)?;
        let Some(current) = current else {
            return Ok(
                match presence_winner(conn, meta, &op.pk, self.has_baseline)? {
                    Some(winner)
                        if winner.kind == ChangeKind::Delete && incoming > winner.stamp =>
                    {
                        Outcome::Conflict("update of a deleted row".into())
                    }
                    Some(_) => Outcome::Superseded,
                    None => Outcome::Conflict("row does not exist for update".into()),
                },
            );
        };
        let winner = column_winner(conn, meta, &op.pk, column, self.has_baseline)?;
        if winner.is_none() && presence_winner(conn, meta, &op.pk, self.has_baseline)?.is_none() {
            return Ok(Outcome::Conflict(
                "row exists outside the replication log".into(),
            ));
        }
        if let Some(winner) = winner {
            if incoming <= winner {
                return Ok(Outcome::Superseded);
            }
        }
        if current == *after {
            return Ok(Outcome::Noop);
        }
        match update_column(conn, sql, &op.pk, column, after) {
            Ok(()) => Ok(Outcome::Applied),
            Err(Error::Sqlite(error)) if is_constraint_violation(&error) => {
                Ok(Outcome::Conflict(format!("constraint violation: {error}")))
            }
            Err(error) => Err(error),
        }
    }

    fn custom_update(
        &self,
        conn: &Connection,
        op: &Op,
        meta: &TableMeta,
        sql: &TableSql,
        column: &str,
        after: &SqlValue,
    ) -> Result<Outcome> {
        let name = match meta.policy.for_column(column) {
            ConflictPolicy::Custom(name) => name,
            _ => {
                return Err(Error::CorruptMetadata(
                    "custom resolver invoked for a non-custom column".into(),
                ))
            }
        };
        let resolver = self
            .resolvers
            .get(name)
            .ok_or_else(|| Error::UnknownResolver(name.to_owned()))?;
        let Some(local) = read_column(conn, sql, &op.pk, column)? else {
            return Ok(Outcome::Conflict("row does not exist for update".into()));
        };
        if column_winner(conn, meta, &op.pk, column, self.has_baseline)?.is_none()
            && presence_winner(conn, meta, &op.pk, self.has_baseline)?.is_none()
        {
            return Ok(Outcome::Conflict(
                "row exists outside the replication log".into(),
            ));
        }
        let context = ResolveContext {
            table: &meta.name,
            column,
            pk: &op.pk,
            local: &local,
            remote: after,
            remote_lamport: op.lamport,
            remote_origin: op.id.origin,
            remote_counter: op.id.counter,
        };
        let resolution =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| resolver.resolve(&context)));
        let value = match resolution {
            Ok(Resolution::KeepLocal) => return Ok(Outcome::Superseded),
            Ok(Resolution::TakeRemote) => after.clone(),
            Ok(Resolution::Replace(value)) => value,
            Err(_) => {
                return Err(Error::ResolverPanicked {
                    name: name.to_owned(),
                })
            }
        };
        if local == value {
            return Ok(Outcome::Noop);
        }
        match update_column(conn, sql, &op.pk, column, &value) {
            Ok(()) => Ok(Outcome::Applied),
            Err(Error::Sqlite(error)) if is_constraint_violation(&error) => {
                Ok(Outcome::Conflict(format!("constraint violation: {error}")))
            }
            Err(error) => Err(error),
        }
    }

    fn drain_pending(
        &self,
        conn: &Connection,
        clock: &mut VersionVector,
        report: &mut ApplyReport,
        pending_usage: &mut PendingUsage,
    ) -> Result<(u64, BTreeSet<PeerId>)> {
        let mut highest = 0u64;
        if pending_usage.ops == 0 {
            return Ok((highest, BTreeSet::new()));
        }
        // Load and decode the parked operations once. Each pass scans the
        // remaining operations in load order; a pass that makes progress
        // removes at least one operation, so the loop reaches a fixpoint.
        // Database deletions follow the same order as before: a duplicate is
        // deleted before it is counted, and a ready operation is applied
        // before its parked copy is deleted. The surrounding transaction
        // rolls every partial pass back on error.
        let mut remaining = load_pending(conn)?;
        loop {
            if remaining.is_empty() {
                break;
            }
            let mut progressed = false;
            let mut next: Vec<(Op, usize)> = Vec::with_capacity(remaining.len());
            for (op, encoded_len) in remaining {
                if op.id.counter <= clock.get(&op.id.origin) {
                    // The same operation arrived in this batch and was applied
                    // before the parked copy was drained.
                    delete_pending(conn, op.id)?;
                    pending_usage.ops = pending_usage.ops.saturating_sub(1);
                    pending_usage.bytes = pending_usage.bytes.saturating_sub(encoded_len);
                    report.duplicates += 1;
                    progressed = true;
                } else if deps_satisfied(&op.deps, clock) {
                    highest = highest.max(self.apply_ready(conn, &op, clock, report)?);
                    delete_pending(conn, op.id)?;
                    pending_usage.ops = pending_usage.ops.saturating_sub(1);
                    pending_usage.bytes = pending_usage.bytes.saturating_sub(encoded_len);
                    report.drained += 1;
                    progressed = true;
                } else {
                    next.push((op, encoded_len));
                }
            }
            remaining = next;
            if !progressed {
                break;
            }
        }
        let mut blockers: BTreeSet<PeerId> = BTreeSet::new();
        for (op, _) in &remaining {
            blockers.insert(op.id.origin);
            for (dep_origin, dep_counter) in op.deps.iter() {
                if *dep_counter > clock.get(dep_origin) {
                    blockers.insert(*dep_origin);
                }
            }
        }
        Ok((highest, blockers))
    }
}

impl ReplicaStore for Replica {
    fn peer_id(&self) -> PeerId {
        self.peer_id
    }

    fn schema_fingerprint(&self) -> [u8; 32] {
        self.fingerprint
    }

    fn summary(&self) -> CoreResult<VersionVector> {
        Ok(Replica::summary(self)?)
    }

    fn ops_after(
        &self,
        peer: &VersionVector,
        limit: usize,
        max_bytes: usize,
    ) -> CoreResult<Vec<Op>> {
        Ok(Replica::ops_after(self, peer, limit, max_bytes)?)
    }

    fn apply(&mut self, ops: &[Op]) -> CoreResult<ApplyReport> {
        Ok(Replica::apply_ops(self, ops)?)
    }

    fn record_peer_progress(&mut self, peer: PeerId, applied: &VersionVector) -> CoreResult<()> {
        Ok(Replica::record_peer_progress(self, peer, applied)?)
    }

    fn peer_progress(&self, peer: PeerId) -> CoreResult<Option<VersionVector>> {
        Ok(Replica::peer_progress(self, peer)?)
    }
}

/// How aggressively history is pruned.
#[derive(Clone, Copy, Debug)]
pub struct PrunePolicy {
    /// Always keep at least this many newest operations per origin.
    pub min_retained_per_origin: u64,
}

impl Default for PrunePolicy {
    fn default() -> Self {
        Self {
            min_retained_per_origin: 1_000,
        }
    }
}

/// What a pruning pass removed.
#[must_use]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PruneReport {
    /// Operations deleted.
    pub deleted_ops: usize,
    /// Operations left in the log.
    pub retained_ops: usize,
}

fn policy_is_resolved(policy: &TablePolicy) -> bool {
    if !matches!(policy.default, ConflictPolicy::ReportOnly) {
        return true;
    }
    policy
        .columns
        .values()
        .any(|choice| !matches!(choice, ConflictPolicy::ReportOnly))
}

/// A conflict persisted for application inspection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictRecord {
    /// Row id in `_replicord_conflicts`, for `dismiss_conflict`.
    pub id: i64,
    /// Operation that was not applied.
    pub op_id: OpId,
    /// Table it targeted.
    pub table: String,
    /// Primary-key values of the affected row.
    pub pk: Vec<SqlValue>,
    /// Column, for updates.
    pub column: Option<String>,
    /// Why it was not applied.
    pub reason: String,
}

#[derive(Clone, Debug)]
enum Outcome {
    Applied,
    Noop,
    Superseded,
    Conflict(String),
}

impl Outcome {
    fn status(&self) -> i64 {
        match self {
            Outcome::Applied => 0,
            Outcome::Noop | Outcome::Superseded => 2,
            Outcome::Conflict(_) => 1,
        }
    }
}

fn check_sqlite_version() -> Result<()> {
    const MINIMUM: (u32, u32, u32) = (3, 45, 0);
    let version = rusqlite::version();
    let mut parts = version.split('.');
    let parsed = (
        parts.next().and_then(|part| part.parse::<u32>().ok()),
        parts.next().and_then(|part| part.parse::<u32>().ok()),
        parts.next().and_then(|part| part.parse::<u32>().ok()),
    );
    match parsed {
        (Some(major), Some(minor), Some(patch)) if (major, minor, patch) >= MINIMUM => Ok(()),
        _ => Err(Error::UnsupportedSqlite {
            found: version.to_owned(),
        }),
    }
}

/// A write transaction that takes the write lock immediately.
///
/// A deferred transaction that upgrades to a write lock can fail with
/// `SQLITE_BUSY` after doing work; `BEGIN IMMEDIATE` serializes writers up
/// front. The guard rolls back if the transaction is dropped without commit.
pub(crate) struct ImmediateTx<'c> {
    pub(crate) conn: &'c Connection,
    active: bool,
}

impl<'c> ImmediateTx<'c> {
    pub(crate) fn begin(conn: &'c Connection) -> Result<Self> {
        if !conn.is_autocommit() {
            return Err(Error::NestedTransaction);
        }
        conn.execute_batch("BEGIN IMMEDIATE")?;
        Ok(Self { conn, active: true })
    }

    pub(crate) fn commit(mut self) -> Result<()> {
        self.conn.execute_batch("COMMIT")?;
        self.active = false;
        Ok(())
    }
}

impl Drop for ImmediateTx<'_> {
    fn drop(&mut self) {
        if self.active {
            let _ = self.conn.execute_batch("ROLLBACK");
        }
    }
}

/// Suppresses capture for the duration of an apply transaction.
pub(crate) struct CaptureOff {
    flag: Arc<AtomicBool>,
    previous: bool,
}

impl CaptureOff {
    pub(crate) fn new(flag: Arc<AtomicBool>) -> Self {
        let previous = flag.swap(false, Ordering::SeqCst);
        Self { flag, previous }
    }
}

impl Drop for CaptureOff {
    fn drop(&mut self) {
        self.flag.store(self.previous, Ordering::SeqCst);
    }
}

pub(crate) fn read_clock(conn: &Connection) -> Result<VersionVector> {
    let mut statement =
        conn.prepare_cached("SELECT origin_id, applied FROM _replicord_clock WHERE applied > 0")?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, i64>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut clock = VersionVector::new();
    for (origin, applied) in rows {
        let origin = schema::decode_peer_id(&origin)?;
        let applied = u64::try_from(applied)
            .map_err(|_| Error::CorruptMetadata("negative applied prefix".into()))?;
        clock.set(origin, applied);
    }
    Ok(clock)
}

fn read_deps_range(
    conn: &Connection,
    origin: &PeerId,
    from: u64,
    to: u64,
) -> Result<std::collections::BTreeMap<u64, VersionVector>> {
    let mut statement = conn.prepare_cached(
        "SELECT counter, dep_origin, dep_counter FROM _replicord_op_deps
         WHERE origin_id = ?1 AND counter > ?2 AND counter <= ?3
         ORDER BY counter",
    )?;
    let rows = statement
        .query_map(
            rusqlite::params![
                origin.as_bytes().as_slice(),
                counter_to_i64(from)?,
                counter_to_i64(to)?
            ],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut deps: std::collections::BTreeMap<u64, VersionVector> =
        std::collections::BTreeMap::new();
    for (counter, dep_origin, dep_counter) in rows {
        let counter = u64::try_from(counter)
            .map_err(|_| Error::CorruptMetadata("negative op counter".into()))?;
        let dep_origin = schema::decode_peer_id(&dep_origin)?;
        let dep_counter = u64::try_from(dep_counter)
            .map_err(|_| Error::CorruptMetadata("negative dependency counter".into()))?;
        deps.entry(counter)
            .or_default()
            .observe(dep_origin, dep_counter);
    }
    Ok(deps)
}

pub(crate) fn persist_clock(conn: &Connection, clock: &VersionVector) -> Result<()> {
    let mut statement = conn.prepare_cached(
        "INSERT INTO _replicord_clock(origin_id, applied) VALUES (?1, ?2)
         ON CONFLICT(origin_id) DO UPDATE SET applied = excluded.applied
         WHERE excluded.applied > _replicord_clock.applied",
    )?;
    for (origin, counter) in clock.iter() {
        statement.execute(rusqlite::params![
            origin.as_bytes().as_slice(),
            counter_to_i64(*counter)?
        ])?;
    }
    Ok(())
}

type RawConflict = (i64, Vec<u8>, i64, String, Vec<u8>, Option<String>, String);

fn conflict_columns(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawConflict> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
    ))
}

fn decode_conflicts(rows: Vec<RawConflict>) -> Result<Vec<ConflictRecord>> {
    rows.into_iter()
        .map(|(id, origin, counter, table, pk, column, reason)| {
            Ok(ConflictRecord {
                id,
                op_id: OpId::new(
                    schema::decode_peer_id(&origin)?,
                    u64::try_from(counter)
                        .map_err(|_| Error::CorruptMetadata("negative op counter".into()))?,
                ),
                table,
                pk: values::decode_row(&pk)?,
                column,
                reason,
            })
        })
        .collect()
}

fn advance_lamport(conn: &Connection, lamport: u64) -> Result<()> {
    if lamport == 0 {
        return Ok(());
    }
    conn.execute(
        "UPDATE _replicord_state SET lamport = MAX(lamport, ?1) WHERE id = 0",
        [counter_to_i64(lamport)?],
    )?;
    Ok(())
}

fn deps_satisfied(deps: &VersionVector, clock: &VersionVector) -> bool {
    deps.iter()
        .all(|(origin, counter)| clock.get(origin) >= *counter)
}

fn pending_contains(conn: &Connection, id: OpId) -> Result<bool> {
    let mut statement = conn.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM _replicord_pending WHERE origin_id = ?1 AND counter = ?2)",
    )?;
    let exists: bool = statement.query_row(
        rusqlite::params![id.origin.as_bytes().as_slice(), counter_to_i64(id.counter)?],
        |row| row.get(0),
    )?;
    Ok(exists)
}

fn store_pending(conn: &Connection, op: &Op, encoded: &[u8]) -> Result<()> {
    let mut statement = conn.prepare_cached(
        "INSERT OR IGNORE INTO _replicord_pending(origin_id, counter, op) VALUES (?1, ?2, ?3)",
    )?;
    statement.execute(rusqlite::params![
        op.id.origin.as_bytes().as_slice(),
        counter_to_i64(op.id.counter)?,
        encoded
    ])?;
    Ok(())
}

fn delete_pending(conn: &Connection, id: OpId) -> Result<()> {
    let mut statement = conn
        .prepare_cached("DELETE FROM _replicord_pending WHERE origin_id = ?1 AND counter = ?2")?;
    statement.execute(rusqlite::params![
        id.origin.as_bytes().as_slice(),
        counter_to_i64(id.counter)?
    ])?;
    Ok(())
}

/// Fixpoint claim for the parked set at `clock`: no parked operation is
/// ready there. `blockers` holds every origin whose advancement could make
/// a parked operation ready or supersede its parked copy, `pending_ops` is
/// the parked count the claim was made for, and `data_version` is SQLite's
/// per-connection counter for commits by other connections at claim time.
#[derive(Clone, Debug)]
struct PendingDrainState {
    clock: VersionVector,
    blockers: BTreeSet<PeerId>,
    pending_ops: usize,
    data_version: i64,
}

#[derive(Clone, Copy, Debug, Default)]
struct PendingUsage {
    ops: usize,
    bytes: usize,
}

fn pending_usage(conn: &Connection) -> Result<PendingUsage> {
    let (ops, bytes): (i64, i64) = conn.query_row(
        "SELECT count(*), COALESCE(SUM(length(op)), 0) FROM _replicord_pending",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok(PendingUsage {
        ops: usize::try_from(ops).unwrap_or(usize::MAX),
        bytes: usize::try_from(bytes).unwrap_or(usize::MAX),
    })
}

fn load_pending(conn: &Connection) -> Result<Vec<(Op, usize)>> {
    let mut statement = conn.prepare_cached(
        "SELECT op, length(op) FROM _replicord_pending ORDER BY origin_id, counter",
    )?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, i64>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter()
        .map(|(bytes, len)| {
            let op = postcard::from_bytes::<Op>(&bytes)
                .map_err(|error| Error::CorruptMetadata(format!("pending operation: {error}")))?;
            Ok((op, usize::try_from(len).unwrap_or(usize::MAX)))
        })
        .collect()
}

/// Dependency-count-arity to multi-row deps insert SQL, built once per arity.
type DepsSqlCache = Mutex<std::collections::BTreeMap<usize, Arc<str>>>;

/// Arities above this bound build their deps insert SQL per operation instead
/// of retaining it, so peer-controlled dependency counts cannot grow this
/// cache without bound.
const MAX_CACHED_DEPS_ARITY: usize = 64;

fn deps_insert_sql_for(len: usize) -> String {
    use std::fmt::Write as _;
    let mut sql = String::from(
        "INSERT OR IGNORE INTO _replicord_op_deps(origin_id, counter, dep_origin, dep_counter) VALUES ",
    );
    for index in 0..len {
        if index > 0 {
            sql.push(',');
        }
        let base = index * 4;
        let _ = write!(
            sql,
            "(?{}, ?{}, ?{}, ?{})",
            base + 1,
            base + 2,
            base + 3,
            base + 4
        );
    }
    sql
}

fn deps_insert_sql(cache: &DepsSqlCache, len: usize) -> Arc<str> {
    if len <= MAX_CACHED_DEPS_ARITY {
        let mut cache = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache
            .entry(len)
            .or_insert_with(|| Arc::from(deps_insert_sql_for(len).as_str()))
            .clone()
    } else {
        Arc::from(deps_insert_sql_for(len).as_str())
    }
}

fn log_op(conn: &Connection, deps_sql_cache: &DepsSqlCache, op: &Op, status: i64) -> Result<()> {
    let (column, before, after): (Option<&str>, Option<Vec<u8>>, Option<Vec<u8>>) = match &op.change
    {
        Change::Insert { row } => (None, None, Some(values::encode_row(row)?)),
        Change::Delete { row } => (None, Some(values::encode_row(row)?), None),
        Change::Update {
            column,
            before,
            after,
        } => (
            Some(column.as_str()),
            Some(values::encode_value(before)?),
            Some(values::encode_value(after)?),
        ),
    };
    let mut statement = conn.prepare_cached(
        "INSERT INTO _replicord_ops(
             origin_id, counter, lamport, table_name, pk, kind, column_name, before_val, after_val, status
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    )?;
    statement.execute(rusqlite::params![
        op.id.origin.as_bytes().as_slice(),
        counter_to_i64(op.id.counter)?,
        counter_to_i64(op.lamport)?,
        op.table,
        values::encode_row(&op.pk)?,
        op.change.kind().to_code(),
        column,
        before,
        after,
        status,
    ])?;
    drop(statement);

    if !op.deps.is_empty() {
        let own_counter = counter_to_i64(op.id.counter)?;
        // The binding iterator below is infallible, so validate every counter
        // before executing, as the previous owned-params construction did.
        for (_, counter) in op.deps.iter() {
            counter_to_i64(*counter)?;
        }
        let sql = deps_insert_sql(deps_sql_cache, op.deps.len());
        let mut statement = conn.prepare_cached(&sql)?;
        let own = op.id.origin.as_bytes().as_slice();
        statement.execute(rusqlite::params_from_iter(op.deps.iter().flat_map(
            |(origin, counter)| {
                [
                    ToSqlOutput::Borrowed(ValueRef::Blob(own)),
                    ToSqlOutput::Borrowed(ValueRef::Integer(own_counter)),
                    ToSqlOutput::Borrowed(ValueRef::Blob(origin.as_bytes().as_slice())),
                    // Already validated above, so this conversion cannot fail.
                    ToSqlOutput::Borrowed(ValueRef::Integer(
                        counter_to_i64(*counter).unwrap_or(i64::MAX),
                    )),
                ]
            },
        )))?;
    }
    Ok(())
}

fn record_conflict(conn: &Connection, op: &Op, meta: &TableMeta, reason: &str) -> Result<()> {
    let column = match &op.change {
        Change::Update { column, .. } => Some(column.as_str()),
        _ => None,
    };
    let mut statement = conn.prepare_cached(
        "INSERT INTO _replicord_conflicts(op_origin, op_counter, table_name, pk, column_name, reason)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    statement.execute(rusqlite::params![
        op.id.origin.as_bytes().as_slice(),
        counter_to_i64(op.id.counter)?,
        meta.name,
        values::encode_row(&op.pk)?,
        column,
        reason,
    ])?;
    Ok(())
}

fn pk_predicate(meta: &TableMeta, first_param: usize) -> String {
    meta.pk_columns
        .iter()
        .enumerate()
        .map(|(index, column)| {
            format!(
                "{} = ?{}",
                capture::quote_ident(column),
                first_param + index
            )
        })
        .collect::<Vec<_>>()
        .join(" AND ")
}

/// Statements for one registered table, built once.
///
/// Apply runs one statement per operation; formatted SQL on that path would
/// allocate and defeat `prepare_cached`.
#[derive(Clone, Debug)]
pub(crate) struct TableSql {
    pub(crate) insert: String,
    pub(crate) delete: String,
    select_all: String,
    update_lww: std::collections::BTreeMap<String, String>,
    update_report_only: std::collections::BTreeMap<String, String>,
    select_column: std::collections::BTreeMap<String, String>,
}

const MIN_STATEMENT_CACHE_CAPACITY: usize = 128;
const FIXED_STATEMENT_CACHE_ALLOWANCE: usize = 64;

fn statement_cache_capacity_for(tables: &TableRegistry) -> usize {
    // `build_table_sql` creates insert, delete and select-all, plus three
    // per-column statements (both update forms and the per-column select),
    // for every column. The fixed allowance covers the internal cached
    // statements, including the multi-row deps insert for each cached
    // dependency count.
    let per_table = tables.values().fold(0usize, |total, meta| {
        total.saturating_add(3usize.saturating_add(3usize.saturating_mul(meta.columns.len())))
    });
    MIN_STATEMENT_CACHE_CAPACITY.max(FIXED_STATEMENT_CACHE_ALLOWANCE.saturating_add(per_table))
}

fn build_table_sql(meta: &TableMeta) -> TableSql {
    let table = capture::quote_ident(&meta.name);
    let columns = meta
        .columns
        .iter()
        .map(|column| capture::quote_ident(column))
        .collect::<Vec<_>>();
    let placeholders = (1..=columns.len())
        .map(|index| format!("?{index}"))
        .collect::<Vec<_>>()
        .join(", ");
    let pk = pk_predicate(meta, 1);
    let pk_after_value = pk_predicate(meta, 2);

    let mut update_lww = std::collections::BTreeMap::new();
    let mut update_report_only = std::collections::BTreeMap::new();
    let mut select_column = std::collections::BTreeMap::new();
    for column in &meta.columns {
        let quoted = capture::quote_ident(column);
        update_lww.insert(
            column.clone(),
            format!("UPDATE {table} SET {quoted} = ?1 WHERE {pk_after_value}"),
        );
        update_report_only.insert(
            column.clone(),
            format!(
                "UPDATE {table} SET {quoted} = ?1 WHERE {pk_after_value} AND {quoted} IS ?{}",
                meta.pk_columns.len() + 2
            ),
        );
        select_column.insert(
            column.clone(),
            format!("SELECT {quoted} FROM {table} WHERE {pk}"),
        );
    }

    TableSql {
        insert: format!(
            "INSERT INTO {table} ({}) VALUES ({placeholders})",
            columns.join(", ")
        ),
        delete: format!("DELETE FROM {table} WHERE {pk}"),
        select_all: format!("SELECT {} FROM {table} WHERE {pk}", columns.join(", ")),
        update_lww,
        update_report_only,
        select_column,
    }
}

pub(crate) fn read_row(
    conn: &Connection,
    sql: &TableSql,
    column_count: usize,
    pk: &[SqlValue],
) -> Result<Option<Vec<SqlValue>>> {
    let mut statement = conn.prepare_cached(&sql.select_all)?;
    let row: Option<Vec<Value>> = statement
        .query_row(
            rusqlite::params_from_iter(pk.iter().map(values::Param)),
            |row| {
                let mut values = Vec::with_capacity(column_count);
                for index in 0..column_count {
                    values.push(row.get::<_, Value>(index)?);
                }
                Ok(values)
            },
        )
        .optional()?;
    Ok(row.map(|row| row.into_iter().map(values::from_value).collect()))
}

fn read_column(
    conn: &Connection,
    sql: &TableSql,
    pk: &[SqlValue],
    column: &str,
) -> Result<Option<SqlValue>> {
    let statement = sql
        .select_column
        .get(column)
        .ok_or_else(|| Error::CorruptMetadata(format!("query for unknown column `{column}`")))?;
    let mut statement = conn.prepare_cached(statement)?;
    let value: Option<Value> = statement
        .query_row(
            rusqlite::params_from_iter(pk.iter().map(values::Param)),
            |row| row.get(0),
        )
        .optional()?;
    Ok(value.map(values::from_value))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Stamp {
    pub(crate) lamport: u64,
    pub(crate) origin: PeerId,
    pub(crate) counter: u64,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Winner {
    pub(crate) stamp: Stamp,
    pub(crate) kind: ChangeKind,
}

fn stamp_of(op: &Op) -> Stamp {
    Stamp {
        lamport: op.lamport,
        origin: op.id.origin,
        counter: op.id.counter,
    }
}

/// Latest insert/delete for a row, used for presence decisions.
pub(crate) fn presence_winner(
    conn: &Connection,
    meta: &TableMeta,
    pk: &[SqlValue],
    baseline: bool,
) -> Result<Option<Winner>> {
    let mut statement = conn.prepare_cached(
        "SELECT lamport, origin_id, counter, kind FROM _replicord_ops
         WHERE table_name = ?1 AND pk = ?2 AND kind IN (1, 3) AND status <> 1
         ORDER BY lamport DESC, origin_id DESC, counter DESC LIMIT 1",
    )?;
    let row = statement
        .query_row(
            rusqlite::params![meta.name, values::encode_row(pk)?],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            },
        )
        .optional()?;
    let logged = match row {
        Some((lamport, origin, counter, kind)) => Some(Winner {
            stamp: Stamp {
                lamport: u64::try_from(lamport)
                    .map_err(|_| Error::CorruptMetadata("negative lamport".into()))?,
                origin: schema::decode_peer_id(&origin)?,
                counter: u64::try_from(counter)
                    .map_err(|_| Error::CorruptMetadata("negative counter".into()))?,
            },
            kind: ChangeKind::from_code(kind)
                .ok_or_else(|| Error::CorruptMetadata(format!("unknown change kind {kind}")))?,
        }),
        None => None,
    };
    if !baseline {
        return Ok(logged);
    }
    let base = conn
        .prepare_cached(
            "SELECT lamport, origin_id, counter, kind FROM _replicord_baseline_presence
             WHERE table_name = ?1 AND pk = ?2",
        )?
        .query_row(
            rusqlite::params![meta.name, values::encode_row(pk)?],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            },
        )
        .optional()?
        .map(|(lamport, origin, counter, kind)| {
            Ok::<_, Error>(Winner {
                stamp: Stamp {
                    lamport: u64::try_from(lamport)
                        .map_err(|_| Error::CorruptMetadata("negative baseline lamport".into()))?,
                    origin: schema::decode_peer_id(&origin)?,
                    counter: u64::try_from(counter)
                        .map_err(|_| Error::CorruptMetadata("negative baseline counter".into()))?,
                },
                kind: ChangeKind::from_code(kind).ok_or_else(|| {
                    Error::CorruptMetadata(format!("unknown baseline change kind {kind}"))
                })?,
            })
        })
        .transpose()?;
    Ok(match (logged, base) {
        (Some(logged), Some(base)) if base.stamp > logged.stamp => Some(base),
        (Some(logged), _) => Some(logged),
        (None, base) => base,
    })
}

/// Latest operation that set one column: a row insert or a column update.
pub(crate) fn column_winner(
    conn: &Connection,
    meta: &TableMeta,
    pk: &[SqlValue],
    column: &str,
    baseline: bool,
) -> Result<Option<Stamp>> {
    let mut statement = conn.prepare_cached(
        "SELECT lamport, origin_id, counter FROM _replicord_ops
         WHERE table_name = ?1 AND pk = ?2 AND (kind = 1 OR (kind = 2 AND column_name = ?3))
           AND status <> 1
         ORDER BY lamport DESC, origin_id DESC, counter DESC LIMIT 1",
    )?;
    let row = statement
        .query_row(
            rusqlite::params![meta.name, values::encode_row(pk)?, column],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            },
        )
        .optional()?;
    let logged = match row {
        Some((lamport, origin, counter)) => Some(Stamp {
            lamport: u64::try_from(lamport)
                .map_err(|_| Error::CorruptMetadata("negative lamport".into()))?,
            origin: schema::decode_peer_id(&origin)?,
            counter: u64::try_from(counter)
                .map_err(|_| Error::CorruptMetadata("negative counter".into()))?,
        }),
        None => None,
    };
    if !baseline {
        return Ok(logged);
    }
    let base = conn
        .prepare_cached(
            "SELECT lamport, origin_id, counter FROM _replicord_baseline_column
             WHERE table_name = ?1 AND pk = ?2 AND column_name = ?3",
        )?
        .query_row(
            rusqlite::params![meta.name, values::encode_row(pk)?, column],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            },
        )
        .optional()?
        .map(|(lamport, origin, counter)| {
            Ok::<_, Error>(Stamp {
                lamport: u64::try_from(lamport)
                    .map_err(|_| Error::CorruptMetadata("negative baseline lamport".into()))?,
                origin: schema::decode_peer_id(&origin)?,
                counter: u64::try_from(counter)
                    .map_err(|_| Error::CorruptMetadata("negative baseline counter".into()))?,
            })
        })
        .transpose()?;
    Ok(match (logged, base) {
        (Some(logged), Some(base)) if base > logged => Some(base),
        (Some(logged), _) => Some(logged),
        (None, base) => base,
    })
}

pub(crate) fn insert_row(conn: &Connection, sql: &str, row: &[SqlValue]) -> Result<()> {
    let mut statement = conn.prepare_cached(sql)?;
    statement.execute(rusqlite::params_from_iter(row.iter().map(values::Param)))?;
    Ok(())
}

pub(crate) fn update_column(
    conn: &Connection,
    sql: &TableSql,
    pk: &[SqlValue],
    column: &str,
    value: &SqlValue,
) -> Result<()> {
    let statement = sql
        .update_lww
        .get(column)
        .ok_or_else(|| Error::CorruptMetadata(format!("update for unknown column `{column}`")))?;
    let mut params = Vec::with_capacity(pk.len() + 1);
    params.push(value);
    params.extend(pk.iter());
    let mut statement = conn.prepare_cached(statement)?;
    statement.execute(rusqlite::params_from_iter(
        params.iter().copied().map(values::Param),
    ))?;
    Ok(())
}

/// Replace a row's contents for a winning insert. Deletes and re-inserts in a
/// savepoint so a constraint failure restores the previous row.
fn replace_row(
    conn: &Connection,
    sql: &TableSql,
    pk: &[SqlValue],
    row: &[SqlValue],
) -> Result<Option<String>> {
    conn.execute_batch("SAVEPOINT replicord_replace")?;
    let result = (|| -> Result<()> {
        {
            let mut statement = conn.prepare_cached(&sql.delete)?;
            statement.execute(rusqlite::params_from_iter(pk.iter().map(values::Param)))?;
        }
        insert_row(conn, &sql.insert, row)
    })();
    match result {
        Ok(()) => {
            conn.execute_batch("RELEASE replicord_replace")?;
            Ok(None)
        }
        Err(Error::Sqlite(error)) if is_constraint_violation(&error) => {
            conn.execute_batch("ROLLBACK TO replicord_replace; RELEASE replicord_replace")?;
            Ok(Some(format!("constraint violation: {error}")))
        }
        Err(error) => {
            let _ = conn.execute_batch("ROLLBACK TO replicord_replace; RELEASE replicord_replace");
            Err(error)
        }
    }
}

fn validate_for_table(op: &Op, meta: &TableMeta) -> Result<()> {
    let invalid = |reason: String| Error::InvalidOperation {
        op: op.id.to_string(),
        table: op.table.clone(),
        reason,
    };
    if op.pk.len() != meta.pk_columns.len() {
        return Err(invalid(format!(
            "expected {} primary-key values, got {}",
            meta.pk_columns.len(),
            op.pk.len()
        )));
    }
    match &op.change {
        Change::Insert { row } | Change::Delete { row } => {
            if row.len() != meta.columns.len() {
                return Err(invalid(format!(
                    "expected {} column values, got {}",
                    meta.columns.len(),
                    row.len()
                )));
            }
        }
        Change::Update { column, .. } => {
            if meta.column_index(column).is_none() {
                return Err(invalid(format!("unknown column `{column}`")));
            }
            if meta.pk_columns.iter().any(|pk| pk == column) {
                return Err(invalid(
                    "primary-key changes must arrive as delete plus insert".into(),
                ));
            }
        }
    }
    Ok(())
}

fn is_constraint_violation(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(code, _) if code.code == ErrorCode::ConstraintViolation
    )
}

fn ensure_counter_fits(counter: u64) -> Result<()> {
    if counter > i64::MAX as u64 {
        return Err(Error::CorruptMetadata(
            "counter exceeds SQLite integer range".into(),
        ));
    }
    Ok(())
}

pub(crate) fn counter_to_i64(counter: u64) -> Result<i64> {
    ensure_counter_fits(counter)?;
    Ok(counter as i64)
}
