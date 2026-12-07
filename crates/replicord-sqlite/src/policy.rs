use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use replicord_core::{PeerId, SqlValue};
use serde::{Deserialize, Serialize};

/// How concurrent writes to one column are resolved.
///
/// The default is report-only: conflicting writes are persisted for inspection
/// and the local value is kept. Last-writer-wins is deterministic: the winner
/// is the greatest `(lamport, origin, counter)`, so every replica reaches the
/// same value regardless of delivery order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConflictPolicy {
    /// Keep local data, record the rejected operation with its reason.
    #[default]
    ReportOnly,
    /// Highest `(lamport, origin, counter)` wins.
    Lww,
    /// Delegate to a named resolver registered on the replica.
    Custom(String),
}

/// Per-table policy with optional per-column overrides.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TablePolicy {
    /// Policy for columns without an override.
    pub default: ConflictPolicy,
    /// Per-column overrides.
    pub columns: BTreeMap<String, ConflictPolicy>,
}

impl TablePolicy {
    /// Report every conflict; the default.
    pub fn report_only() -> Self {
        Self::default()
    }

    /// Last-writer-wins for every column.
    pub fn lww() -> Self {
        Self {
            default: ConflictPolicy::Lww,
            columns: BTreeMap::new(),
        }
    }

    /// Override the policy for one column.
    pub fn with_column(mut self, column: &str, policy: ConflictPolicy) -> Self {
        self.columns.insert(column.to_owned(), policy);
        self
    }

    /// Policy that applies to `column`.
    pub fn for_column(&self, column: &str) -> &ConflictPolicy {
        self.columns.get(column).unwrap_or(&self.default)
    }
}

/// Everything a custom resolver sees. Resolvers must be deterministic: the
/// same context must always produce the same resolution on every replica, or
/// convergence is lost.
pub struct ResolveContext<'a> {
    /// Table being merged.
    pub table: &'a str,
    /// Column being merged.
    pub column: &'a str,
    /// Primary-key values of the row.
    pub pk: &'a [SqlValue],
    /// Current local value.
    pub local: &'a SqlValue,
    /// Value carried by the remote operation.
    pub remote: &'a SqlValue,
    /// Remote operation's Lamport time.
    pub remote_lamport: u64,
    /// Remote operation's origin.
    pub remote_origin: PeerId,
    /// Remote operation's counter.
    pub remote_counter: u64,
}

/// A resolver's decision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolution {
    /// Supersede the remote operation and keep the local value.
    KeepLocal,
    /// Write the remote value.
    TakeRemote,
    /// Write an application-chosen value.
    Replace(SqlValue),
}

/// Deterministic merge decision for one column update.
pub trait Resolver: Send + Sync {
    /// Decide what the merged value should be.
    fn resolve(&self, context: &ResolveContext<'_>) -> Resolution;
}

impl<F> Resolver for F
where
    F: Fn(&ResolveContext<'_>) -> Resolution + Send + Sync,
{
    fn resolve(&self, context: &ResolveContext<'_>) -> Resolution {
        self(context)
    }
}

pub(crate) type ResolverRegistry = BTreeMap<String, Arc<dyn Resolver>>;

impl fmt::Debug for dyn Resolver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Resolver")
    }
}
