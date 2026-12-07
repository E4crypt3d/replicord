use std::collections::BTreeMap;

use replicord_core::{MAX_IDENTIFIER_LEN, MAX_PK_VALUES, MAX_ROW_VALUES};
use rusqlite::{Connection, OptionalExtension};
use sha2::{Digest, Sha256};

use crate::error::{Error, Result};
use crate::policy::TablePolicy;

/// Definition of a table that has been registered for replication.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableMeta {
    /// SQL table name.
    pub name: String,
    /// Replicated columns in table order. Generated columns are excluded
    /// because they cannot be assigned.
    pub columns: Vec<String>,
    /// Primary-key columns in key order.
    pub pk_columns: Vec<String>,
    /// Hash over the full `pragma_table_xinfo` shape, used to detect drift.
    pub fingerprint: [u8; 32],
    /// Merge policy for concurrent writes, part of the replicated contract.
    pub policy: TablePolicy,
}

impl TableMeta {
    /// Position of a replicated column, if it is part of the row.
    pub fn column_index(&self, column: &str) -> Option<usize> {
        self.columns.iter().position(|name| name == column)
    }
}

/// Names of replicated tables and their definitions, ordered by name.
pub type TableRegistry = BTreeMap<String, TableMeta>;

#[derive(Debug)]
struct XInfoRow {
    name: String,
    declared_type: String,
    not_null: bool,
    pk_ordinal: i64,
    hidden: i64,
}

pub fn inspect_table(conn: &Connection, table: &str) -> Result<TableMeta> {
    if table.starts_with("_replicord_") {
        return Err(Error::UnsupportedTable {
            table: table.to_owned(),
            reason: "internal replication tables cannot be replicated".into(),
        });
    }
    let (object_type, sql): (String, Option<String>) = conn
        .query_row(
            "SELECT type, sql FROM sqlite_master WHERE name = ?1 AND type IN ('table', 'view')",
            [table],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| Error::UnsupportedTable {
            table: table.to_owned(),
            reason: "table does not exist".into(),
        })?;
    if object_type != "table" {
        return Err(Error::UnsupportedTable {
            table: table.to_owned(),
            reason: "only ordinary tables can be replicated".into(),
        });
    }
    if let Some(sql) = sql {
        if sql
            .trim_start()
            .to_ascii_uppercase()
            .starts_with("CREATE VIRTUAL")
        {
            return Err(Error::UnsupportedTable {
                table: table.to_owned(),
                reason: "virtual tables have no usable triggers".into(),
            });
        }
    }

    let rows = read_xinfo(conn, table)?;
    if table.len() > MAX_IDENTIFIER_LEN {
        return Err(Error::UnsupportedTable {
            table: table.to_owned(),
            reason: format!("table name exceeds {MAX_IDENTIFIER_LEN} bytes"),
        });
    }
    if rows.is_empty() {
        return Err(Error::UnsupportedTable {
            table: table.to_owned(),
            reason: "table has no columns".into(),
        });
    }
    if rows.iter().any(|row| row.hidden == 1) {
        return Err(Error::UnsupportedTable {
            table: table.to_owned(),
            reason: "hidden (virtual table) columns cannot be replicated".into(),
        });
    }

    let mut columns = Vec::new();
    for row in &rows {
        // 2 = generated virtual, 3 = generated stored.
        if row.hidden == 0 {
            if row.name.len() > MAX_IDENTIFIER_LEN {
                return Err(Error::UnsupportedTable {
                    table: table.to_owned(),
                    reason: format!(
                        "column name `{}` exceeds {MAX_IDENTIFIER_LEN} bytes",
                        row.name
                    ),
                });
            }
            columns.push(row.name.clone());
        }
    }
    if columns.len() > MAX_ROW_VALUES {
        return Err(Error::UnsupportedTable {
            table: table.to_owned(),
            reason: format!(
                "{} replicated columns exceed the limit of {MAX_ROW_VALUES}",
                columns.len()
            ),
        });
    }

    let mut pk = rows
        .iter()
        .filter(|row| row.pk_ordinal > 0)
        .map(|row| (row.pk_ordinal, row))
        .collect::<Vec<_>>();
    pk.sort_by_key(|(ordinal, _)| *ordinal);
    if pk.is_empty() {
        return Err(Error::UnsupportedTable {
            table: table.to_owned(),
            reason: "a primary key is required".into(),
        });
    }
    if pk.len() > MAX_PK_VALUES {
        return Err(Error::UnsupportedTable {
            table: table.to_owned(),
            reason: format!(
                "{} primary-key columns exceed the limit of {MAX_PK_VALUES}",
                pk.len()
            ),
        });
    }
    for (_, row) in &pk {
        let rowid_alias = pk.len() == 1 && row.declared_type.eq_ignore_ascii_case("INTEGER");
        if !row.not_null && !rowid_alias {
            return Err(Error::UnsupportedTable {
                table: table.to_owned(),
                reason: format!(
                    "primary-key column `{}` is nullable, so row identity is ambiguous",
                    row.name
                ),
            });
        }
    }

    for (column, collation) in primary_key_collations(conn, table)? {
        if !collation.eq_ignore_ascii_case("BINARY") {
            return Err(Error::UnsupportedTable {
                table: table.to_owned(),
                reason: format!(
                    "primary-key column `{column}` uses collation `{collation}`; row identity requires BINARY"
                ),
            });
        }
    }

    Ok(TableMeta {
        name: table.to_owned(),
        columns,
        pk_columns: pk.into_iter().map(|(_, row)| row.name.clone()).collect(),
        fingerprint: fingerprint_rows(table, &rows),
        policy: TablePolicy::default(),
    })
}

/// Collations of the columns of a table's primary-key index.
///
/// A rowid `INTEGER PRIMARY KEY` has no separate index, so an empty result is
/// normal. Any non-BINARY collation makes two distinct byte strings compare
/// equal for row identity, which the log cannot represent safely.
fn primary_key_collations(conn: &Connection, table: &str) -> Result<Vec<(String, String)>> {
    use crate::capture::quote_ident;

    let mut statement = conn.prepare(&format!("PRAGMA index_list({})", quote_ident(table)))?;
    let indexes = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(1)?, row.get::<_, String>(3)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut result = Vec::new();
    for (index, origin) in indexes {
        if origin != "pk" {
            continue;
        }
        let mut statement =
            conn.prepare(&format!("PRAGMA index_xinfo({})", quote_ident(&index)))?;
        let columns = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, i64>(5)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (name, collation, key) in columns {
            if key == 1 {
                result.push((
                    name.unwrap_or_default(),
                    collation.unwrap_or_else(|| "BINARY".into()),
                ));
            }
        }
    }
    Ok(result)
}

fn read_xinfo(conn: &Connection, table: &str) -> Result<Vec<XInfoRow>> {
    let mut statement = conn.prepare(
        "SELECT name, type, \"notnull\", pk, hidden FROM pragma_table_xinfo(?1) ORDER BY cid",
    )?;
    let rows = statement
        .query_map([table], |row| {
            Ok(XInfoRow {
                name: row.get(0)?,
                declared_type: row.get(1)?,
                not_null: row.get::<_, i64>(2)? != 0,
                pk_ordinal: row.get(3)?,
                hidden: row.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn fingerprint_rows(table: &str, rows: &[XInfoRow]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"replicord-table-v1\0");
    hasher.update(table.as_bytes());
    for row in rows {
        hasher.update(b"\n");
        hasher.update(row.name.as_bytes());
        hasher.update(b"|");
        hasher.update(row.declared_type.as_bytes());
        hasher.update(b"|");
        hasher.update(if row.not_null { b"1" } else { b"0" });
        hasher.update(b"|");
        hasher.update(row.pk_ordinal.to_le_bytes());
        hasher.update(b"|");
        hasher.update(row.hidden.to_le_bytes());
    }
    hasher.finalize().into()
}

pub fn save_table(conn: &Connection, meta: &TableMeta) -> Result<()> {
    conn.execute(
        "INSERT INTO _replicord_tables(table_name, columns, pk_columns, fingerprint, policy)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(table_name) DO UPDATE SET
             columns = excluded.columns,
             pk_columns = excluded.pk_columns,
             fingerprint = excluded.fingerprint,
             policy = excluded.policy",
        rusqlite::params![
            meta.name,
            postcard::to_allocvec(&meta.columns)?,
            postcard::to_allocvec(&meta.pk_columns)?,
            meta.fingerprint.as_slice(),
            postcard::to_allocvec(&meta.policy)?,
        ],
    )?;
    Ok(())
}

pub fn load_tables(conn: &Connection) -> Result<TableRegistry> {
    let mut statement = conn.prepare(
        "SELECT table_name, columns, pk_columns, fingerprint, policy FROM _replicord_tables",
    )?;
    let rows = statement
        .query_map([], |row| {
            let name: String = row.get(0)?;
            let columns: Vec<u8> = row.get(1)?;
            let pk_columns: Vec<u8> = row.get(2)?;
            let fingerprint: Vec<u8> = row.get(3)?;
            let policy: Option<Vec<u8>> = row.get(4)?;
            Ok((name, columns, pk_columns, fingerprint, policy))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut registry = TableRegistry::new();
    for (name, columns, pk_columns, fingerprint, policy) in rows {
        let fingerprint: [u8; 32] = fingerprint
            .try_into()
            .map_err(|_| Error::CorruptMetadata(format!("table `{name}` fingerprint length")))?;
        let columns: Vec<String> = postcard::from_bytes(&columns)
            .map_err(|error| Error::CorruptMetadata(format!("table `{name}` columns: {error}")))?;
        let pk_columns: Vec<String> = postcard::from_bytes(&pk_columns).map_err(|error| {
            Error::CorruptMetadata(format!("table `{name}` primary key: {error}"))
        })?;
        let policy: TablePolicy = match policy {
            Some(bytes) if !bytes.is_empty() => postcard::from_bytes(&bytes).map_err(|error| {
                Error::CorruptMetadata(format!("table `{name}` policy: {error}"))
            })?,
            _ => TablePolicy::default(),
        };
        registry.insert(
            name.clone(),
            TableMeta {
                name,
                columns,
                pk_columns,
                fingerprint,
                policy,
            },
        );
    }
    Ok(registry)
}

/// Refuse to open a database whose replicated tables changed underneath the
/// stored registration. Silent divergence is not an option.
pub fn verify_registered_tables(conn: &Connection, registry: &TableRegistry) -> Result<()> {
    for (name, stored) in registry {
        let current = inspect_table(conn, name)?;
        if current.fingerprint != stored.fingerprint {
            return Err(Error::SchemaDrift {
                table: name.clone(),
            });
        }
    }
    Ok(())
}
