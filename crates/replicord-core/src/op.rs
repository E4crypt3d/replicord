use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::id::{OpId, PeerId};
use crate::value::SqlValue;
use crate::vv::VersionVector;

/// Largest accepted SQL identifier (table or column) in an operation.
pub const MAX_IDENTIFIER_LEN: usize = 128;
/// Largest accepted number of replicated columns in a row.
pub const MAX_ROW_VALUES: usize = 256;
/// Largest accepted number of primary-key columns.
pub const MAX_PK_VALUES: usize = 16;
/// Largest accepted encoded single value.
pub const MAX_VALUE_BYTES: usize = 8 * 1024 * 1024;
/// Largest accepted encoded row (all columns together).
pub const MAX_ROW_BYTES: usize = 8 * 1024 * 1024;
/// Largest accepted number of dependency entries in one operation.
pub const MAX_DEPS: usize = 4096;
/// SQLite stores counters and timestamps as signed 64-bit integers.
pub const MAX_COUNTER: u64 = i64::MAX as u64;

/// One replicated row change.
///
/// An insert or delete carries the full row in registered column order. A
/// column update carries the single changed column with its previous and new
/// value, so concurrent updates to distinct columns stay independent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Change {
    /// A new row.
    Insert {
        /// All replicated columns in registered order.
        row: Vec<SqlValue>,
    },
    /// One changed column, with the value it replaced.
    Update {
        /// Column name.
        column: String,
        /// Value observed by the author.
        before: SqlValue,
        /// Value written by the author.
        after: SqlValue,
    },
    /// A removed row.
    Delete {
        /// All replicated columns in registered order at deletion time.
        row: Vec<SqlValue>,
    },
}

impl Change {
    /// Storage-class-independent kind of this change.
    pub fn kind(&self) -> ChangeKind {
        match self {
            Change::Insert { .. } => ChangeKind::Insert,
            Change::Update { .. } => ChangeKind::Update,
            Change::Delete { .. } => ChangeKind::Delete,
        }
    }

    /// Approximate encoded size, used for batch budgets.
    pub fn approximate_size(&self) -> usize {
        match self {
            Change::Insert { row } | Change::Delete { row } => {
                row.iter().map(SqlValue::encoded_len).sum()
            }
            Change::Update {
                column,
                before,
                after,
            } => column.len() + before.encoded_len() + after.encoded_len(),
        }
    }
}

/// The three kinds of row change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    /// Row creation.
    Insert,
    /// Single-column change.
    Update,
    /// Row removal.
    Delete,
}

impl ChangeKind {
    /// Stable code used in the metadata table.
    pub const fn to_code(self) -> i64 {
        match self {
            ChangeKind::Insert => 1,
            ChangeKind::Update => 2,
            ChangeKind::Delete => 3,
        }
    }

    /// Decode a stored change kind.
    pub const fn from_code(code: i64) -> Option<Self> {
        match code {
            1 => Some(ChangeKind::Insert),
            2 => Some(ChangeKind::Update),
            3 => Some(ChangeKind::Delete),
            _ => None,
        }
    }
}

/// A single, immutable, uniquely identified operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Op {
    /// Identity assigned by the author.
    pub id: OpId,
    /// Everything the origin had applied when it created this operation.
    pub deps: VersionVector,
    /// Lamport clock, reserved as a deterministic LWW tie-breaker. Never used
    /// to establish causality.
    pub lamport: u64,
    /// Registered table name.
    pub table: String,
    /// Primary-key values in registered order.
    pub pk: Vec<SqlValue>,
    /// The row change.
    pub change: Change,
}

impl Op {
    /// Validate structural invariants of an operation that arrived from a peer.
    ///
    /// Schema-dependent checks (registered table, column count, column names)
    /// are performed by the store against its own registry.
    pub fn validate(&self) -> Result<()> {
        if self.id.counter == 0 || self.id.counter > MAX_COUNTER {
            return Err(Error::InvalidOperation(format!(
                "counter must be in 1..={MAX_COUNTER}"
            )));
        }
        if self.lamport == 0 || self.lamport > MAX_COUNTER {
            return Err(Error::InvalidOperation(format!(
                "lamport must be in 1..={MAX_COUNTER}"
            )));
        }
        check_identifier(&self.table, "table")?;
        if self.pk.is_empty() || self.pk.len() > MAX_PK_VALUES {
            return Err(Error::InvalidOperation(format!(
                "primary key must have 1..={MAX_PK_VALUES} values, got {}",
                self.pk.len()
            )));
        }
        if self.deps.len() > MAX_DEPS {
            return Err(Error::InvalidOperation(format!(
                "dependency vector has {} entries, limit is {MAX_DEPS}",
                self.deps.len()
            )));
        }
        if self.deps.iter().any(|(_, counter)| *counter > MAX_COUNTER) {
            return Err(Error::InvalidOperation(format!(
                "dependency counter exceeds {MAX_COUNTER}"
            )));
        }
        let own_dep = self.deps.get(&self.id.origin);
        let expected_own_dep = self.id.counter - 1;
        if own_dep != expected_own_dep {
            return Err(Error::InvalidOperation(format!(
                "operation {} must depend on its own predecessor {expected_own_dep}, got {own_dep}",
                self.id
            )));
        }
        match &self.change {
            Change::Insert { row } | Change::Delete { row } => {
                if row.is_empty() || row.len() > MAX_ROW_VALUES {
                    return Err(Error::InvalidOperation(format!(
                        "row must have 1..={MAX_ROW_VALUES} values, got {}",
                        row.len()
                    )));
                }
                let mut total = 0usize;
                for value in row {
                    check_value(value)?;
                    total = total.saturating_add(value.encoded_len());
                }
                if total > MAX_ROW_BYTES {
                    return Err(Error::InvalidOperation(format!(
                        "row exceeds {MAX_ROW_BYTES} bytes"
                    )));
                }
            }
            Change::Update {
                column,
                before,
                after,
            } => {
                check_identifier(column, "column")?;
                check_value(before)?;
                check_value(after)?;
            }
        }
        Ok(())
    }

    /// Approximate encoded size, used for batch budgets.
    pub fn approximate_size(&self) -> usize {
        self.table.len()
            + self.pk.iter().map(SqlValue::encoded_len).sum::<usize>()
            + self.change.approximate_size()
            + self.deps.len() * 40
    }

    /// The next counter this origin can produce after `self`.
    pub fn next_counter(&self) -> Option<u64> {
        self.id.counter.checked_add(1)
    }
}

fn check_identifier(value: &str, what: &str) -> Result<()> {
    if value.is_empty() || value.len() > MAX_IDENTIFIER_LEN {
        return Err(Error::InvalidOperation(format!(
            "{what} name must be 1..={MAX_IDENTIFIER_LEN} bytes"
        )));
    }
    if value.contains('\0') {
        return Err(Error::InvalidOperation(format!(
            "{what} name contains a NUL byte"
        )));
    }
    Ok(())
}

fn check_value(value: &SqlValue) -> Result<()> {
    if value.encoded_len() > MAX_VALUE_BYTES {
        return Err(Error::InvalidOperation(format!(
            "value exceeds {MAX_VALUE_BYTES} bytes"
        )));
    }
    Ok(())
}

/// A replica's own identity and the pointer to its next local counter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalOrigin {
    /// This replica's identity.
    pub peer_id: PeerId,
    /// Counter the next local operation will use.
    pub next_counter: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vv::VersionVector;

    fn peer(byte: u8) -> PeerId {
        PeerId::from_bytes([byte; 32])
    }

    fn insert(counter: u64) -> Op {
        let mut deps = VersionVector::new();
        deps.set(peer(1), counter - 1);
        Op {
            id: OpId::new(peer(1), counter),
            deps,
            lamport: counter,
            table: "items".into(),
            pk: vec![SqlValue::Integer(counter as i64)],
            change: Change::Insert {
                row: vec![SqlValue::Integer(counter as i64)],
            },
        }
    }

    #[test]
    fn valid_operation_passes() {
        insert(1).validate().expect("valid");
        insert(2).validate().expect("valid");
    }

    #[test]
    fn missing_own_predecessor_is_rejected() {
        let mut op = insert(2);
        op.deps = VersionVector::new();
        assert!(matches!(
            op.validate(),
            Err(Error::InvalidOperation(message)) if message.contains("predecessor")
        ));
    }

    #[test]
    fn empty_primary_key_is_rejected() {
        let mut op = insert(1);
        op.pk.clear();
        assert!(op.validate().is_err());
    }

    #[test]
    fn unknown_change_code_is_rejected() {
        assert_eq!(ChangeKind::from_code(0), None);
        assert_eq!(ChangeKind::from_code(1), Some(ChangeKind::Insert));
        assert_eq!(ChangeKind::from_code(2), Some(ChangeKind::Update));
        assert_eq!(ChangeKind::from_code(3), Some(ChangeKind::Delete));
        assert_eq!(ChangeKind::from_code(4), None);
    }
}
