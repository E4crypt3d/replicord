use std::cmp::Ordering;
use std::hash::{Hash, Hasher};

use serde::{Deserialize, Serialize};

/// A SQLite value with its storage class preserved exactly.
///
/// Floating point values compare and hash by bit pattern so that values and
/// conflict decisions are deterministic across peers. `-0.0` and `0.0` are
/// therefore distinct, matching SQLite's own byte-level storage.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum SqlValue {
    /// SQL NULL.
    Null,
    /// A signed 64-bit integer.
    Integer(i64),
    /// An IEEE 754 double.
    Real(f64),
    /// UTF-8 text.
    Text(String),
    /// Arbitrary bytes.
    Blob(Vec<u8>),
}

impl SqlValue {
    /// True for SQL NULL.
    pub const fn is_null(&self) -> bool {
        matches!(self, SqlValue::Null)
    }

    /// Approximate in-memory size, used to bound batches and pending storage.
    pub fn encoded_len(&self) -> usize {
        match self {
            SqlValue::Null => 1,
            SqlValue::Integer(_) => 9,
            SqlValue::Real(_) => 9,
            SqlValue::Text(text) => 5 + text.len(),
            SqlValue::Blob(bytes) => 5 + bytes.len(),
        }
    }

    fn tag(&self) -> u8 {
        match self {
            SqlValue::Null => 0,
            SqlValue::Integer(_) => 1,
            SqlValue::Real(_) => 2,
            SqlValue::Text(_) => 3,
            SqlValue::Blob(_) => 4,
        }
    }
}

impl PartialEq for SqlValue {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for SqlValue {}

impl PartialOrd for SqlValue {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SqlValue {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (SqlValue::Null, SqlValue::Null) => Ordering::Equal,
            (SqlValue::Integer(a), SqlValue::Integer(b)) => a.cmp(b),
            (SqlValue::Real(a), SqlValue::Real(b)) => a.to_bits().cmp(&b.to_bits()),
            (SqlValue::Text(a), SqlValue::Text(b)) => a.cmp(b),
            (SqlValue::Blob(a), SqlValue::Blob(b)) => a.cmp(b),
            _ => self.tag().cmp(&other.tag()),
        }
    }
}

impl Hash for SqlValue {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.tag().hash(state);
        match self {
            SqlValue::Null => {}
            SqlValue::Integer(value) => value.hash(state),
            SqlValue::Real(value) => value.to_bits().hash(state),
            SqlValue::Text(value) => value.hash(state),
            SqlValue::Blob(value) => value.hash(state),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordering_is_total_and_stable() {
        let mut values = vec![
            SqlValue::Blob(vec![1]),
            SqlValue::Text("a".into()),
            SqlValue::Real(1.5),
            SqlValue::Integer(2),
            SqlValue::Null,
        ];
        values.sort();
        assert_eq!(
            values,
            vec![
                SqlValue::Null,
                SqlValue::Integer(2),
                SqlValue::Real(1.5),
                SqlValue::Text("a".into()),
                SqlValue::Blob(vec![1]),
            ]
        );
    }

    #[test]
    fn negative_zero_differs_from_zero() {
        assert_ne!(SqlValue::Real(-0.0), SqlValue::Real(0.0));
    }
}
