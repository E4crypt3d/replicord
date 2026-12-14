use replicord_core::SqlValue;
use rusqlite::types::{Value, ValueRef};

use crate::error::{Error, Result};

/// Recovered as text when the lossless first byte is a printable character.
pub type EncodedValue = Vec<u8>;

pub fn from_value_ref(value: ValueRef<'_>) -> Result<SqlValue> {
    Ok(match value {
        ValueRef::Null => SqlValue::Null,
        ValueRef::Integer(value) => SqlValue::Integer(value),
        ValueRef::Real(value) => SqlValue::Real(value),
        ValueRef::Text(bytes) => SqlValue::Text(
            std::str::from_utf8(bytes)
                .map_err(|_| Error::CorruptMetadata("TEXT value is not valid UTF-8".into()))?
                .to_owned(),
        ),
        ValueRef::Blob(bytes) => SqlValue::Blob(bytes.to_vec()),
    })
}

pub fn from_value(value: Value) -> SqlValue {
    match value {
        Value::Null => SqlValue::Null,
        Value::Integer(value) => SqlValue::Integer(value),
        Value::Real(value) => SqlValue::Real(value),
        Value::Text(value) => SqlValue::Text(value),
        Value::Blob(value) => SqlValue::Blob(value),
    }
}

pub fn encode_value(value: &SqlValue) -> Result<EncodedValue> {
    Ok(postcard::to_allocvec(value)?)
}

pub fn decode_value(bytes: &[u8]) -> Result<SqlValue> {
    Ok(postcard::from_bytes(bytes)?)
}

pub fn encode_row(row: &[SqlValue]) -> Result<EncodedValue> {
    Ok(postcard::to_allocvec(row)?)
}

pub fn decode_row(bytes: &[u8]) -> Result<Vec<SqlValue>> {
    Ok(postcard::from_bytes(bytes)?)
}

/// Borrowing adapter for query parameters.
///
/// `ToSql` cannot be implemented for `&SqlValue` outside `replicord-core`
/// because of the orphan rule; this wrapper borrows instead of cloning text
/// and blobs for every statement.
#[derive(Clone, Copy)]
pub(crate) struct Param<'a>(pub &'a SqlValue);

impl rusqlite::ToSql for Param<'_> {
    fn to_sql(&self) -> rusqlite::Result<rusqlite::types::ToSqlOutput<'_>> {
        use rusqlite::types::{ToSqlOutput, ValueRef};
        Ok(match self.0 {
            SqlValue::Null => ToSqlOutput::Borrowed(ValueRef::Null),
            SqlValue::Integer(value) => ToSqlOutput::Borrowed(ValueRef::Integer(*value)),
            SqlValue::Real(value) => ToSqlOutput::Borrowed(ValueRef::Real(*value)),
            SqlValue::Text(value) => ToSqlOutput::Borrowed(ValueRef::Text(value.as_bytes())),
            SqlValue::Blob(value) => ToSqlOutput::Borrowed(ValueRef::Blob(value)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_row_round_trips_and_matches_frozen_bytes() -> Result<()> {
        let rows: Vec<Vec<SqlValue>> = vec![
            Vec::new(),
            vec![SqlValue::Null],
            vec![
                SqlValue::Integer(i64::MIN),
                SqlValue::Integer(i64::MAX),
                SqlValue::Integer(0),
                SqlValue::Integer(-1),
            ],
            vec![
                SqlValue::Real(0.0),
                SqlValue::Real(-0.0),
                SqlValue::Real(1.5),
                SqlValue::Real(-2.25),
            ],
            vec![
                SqlValue::Text(String::new()),
                SqlValue::Text("hello".into()),
                SqlValue::Text("héllo 🌍".into()),
            ],
            vec![
                SqlValue::Blob(Vec::new()),
                SqlValue::Blob(vec![0x00, 0xff, 0xfe, 0x80]),
            ],
            vec![
                SqlValue::Null,
                SqlValue::Integer(42),
                SqlValue::Real(1.5),
                SqlValue::Text("hi".into()),
                SqlValue::Blob(vec![0x00, 0xff]),
            ],
        ];
        for row in &rows {
            let encoded = encode_row(row)?;
            assert_eq!(decode_row(&encoded)?, *row);
        }

        let row = vec![
            SqlValue::Null,
            SqlValue::Integer(-42),
            SqlValue::Real(1.5),
            SqlValue::Text("hi".into()),
            SqlValue::Blob(vec![0x00, 0xff]),
        ];
        let expected: Vec<u8> = vec![
            5, 0, 1, 83, 2, 0, 0, 0, 0, 0, 0, 248, 63, 3, 2, 104, 105, 4, 2, 0, 255,
        ];
        // The frozen bytes must decode to the row before they can pin the encoding.
        assert_eq!(decode_row(&expected)?, row);
        assert_eq!(encode_row(&row)?, expected);
        Ok(())
    }
}
