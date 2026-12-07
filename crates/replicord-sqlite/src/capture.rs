use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use replicord_core::{ChangeKind, MAX_ROW_BYTES, MAX_VALUE_BYTES};
use rusqlite::functions::FunctionFlags;
use rusqlite::Connection;

use crate::error::{Error, Result};
use crate::meta::TableMeta;
use crate::values;

/// Quote an SQL identifier, doubling embedded double quotes.
pub fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn quote_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// SQL string literal, exposed for maintenance queries built from registered
/// (locally trusted) table names.
pub(crate) fn quote_literal_for_sql(value: &str) -> String {
    quote_literal(value)
}

fn user_error(error: Error) -> rusqlite::Error {
    rusqlite::Error::UserFunctionError(Box::new(error))
}

/// Register the connection-scoped functions the capture triggers depend on.
///
/// `capture` is the echo-suppression flag. It is flipped to `false` for the
/// duration of a remote apply, which makes the triggers in the main schema skip
/// rows that this connection itself writes.
pub fn register_functions(conn: &Connection, capture: Arc<AtomicBool>) -> Result<()> {
    conn.create_scalar_function(
        "replicord_capture_enabled",
        0,
        FunctionFlags::SQLITE_UTF8,
        move |_ctx| {
            Ok(if capture.load(Ordering::SeqCst) {
                1i64
            } else {
                0i64
            })
        },
    )?;

    conn.create_scalar_function(
        "replicord_encode_value",
        1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            let value = values::from_value_ref(ctx.get_raw(0)).map_err(user_error)?;
            let encoded = values::encode_value(&value).map_err(user_error)?;
            if encoded.len() > MAX_VALUE_BYTES {
                return Err(user_error(Error::ResourceLimit(format!(
                    "value of {} bytes exceeds the {MAX_VALUE_BYTES}-byte replication limit",
                    encoded.len()
                ))));
            }
            Ok(encoded)
        },
    )?;

    conn.create_scalar_function(
        "replicord_encode_row",
        -1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            let mut row = Vec::with_capacity(ctx.len());
            for index in 0..ctx.len() {
                row.push(values::from_value_ref(ctx.get_raw(index)).map_err(user_error)?);
            }
            let encoded = values::encode_row(&row).map_err(user_error)?;
            if encoded.len() > MAX_ROW_BYTES {
                return Err(user_error(Error::ResourceLimit(format!(
                    "row of {} bytes exceeds the {MAX_ROW_BYTES}-byte replication limit",
                    encoded.len()
                ))));
            }
            Ok(encoded)
        },
    )?;

    Ok(())
}

fn peer_expr() -> &'static str {
    "(SELECT peer_id FROM _replicord_state WHERE id = 0)"
}

fn next_counter_expr() -> String {
    format!(
        "(SELECT applied FROM _replicord_clock WHERE origin_id = {}) + 1",
        peer_expr()
    )
}

/// Lamport time advanced once per captured operation.
///
/// Stored in `_replicord_state`. Apply advances it to at least the highest
/// applied Lamport value, so a local write made after observing a remote
/// operation always receives a greater timestamp than that operation.
fn next_lamport_expr() -> &'static str {
    // One below i64::MAX so the addition cannot produce a REAL value in a
    // STRICT INTEGER column. At the ceiling the clock stays there; LWW ties
    // remain deterministic through origin and counter.
    "(SELECT MIN(lamport, 9223372036854775806) FROM _replicord_state WHERE id = 0) + 1"
}

fn row_expr(meta: &TableMeta, alias: &str) -> String {
    let args = meta
        .columns
        .iter()
        .map(|column| format!("{alias}.{}", quote_ident(column)))
        .collect::<Vec<_>>()
        .join(", ");
    format!("replicord_encode_row({args})")
}

fn pk_expr(meta: &TableMeta, alias: &str) -> String {
    let args = meta
        .pk_columns
        .iter()
        .map(|column| format!("{alias}.{}", quote_ident(column)))
        .collect::<Vec<_>>()
        .join(", ");
    format!("replicord_encode_row({args})")
}

/// One operation appended by a trigger, in the same transaction as the
/// business write.
fn emit_op(
    meta: &TableMeta,
    pk: &str,
    kind: ChangeKind,
    column: Option<&str>,
    before: &str,
    after: &str,
) -> String {
    let column = column
        .map(quote_literal)
        .unwrap_or_else(|| "NULL".to_owned());
    format!(
        "INSERT INTO _replicord_ops(\
             origin_id, counter, lamport, table_name, pk, kind, column_name, before_val, after_val, status\
         ) VALUES (\
             {peer}, {counter}, {lamport}, {table}, {pk}, {kind}, {column}, {before}, {after}, 0\
         );\
         INSERT INTO _replicord_op_deps(origin_id, counter, dep_origin, dep_counter) \
             SELECT {peer}, {counter}, origin_id, applied FROM _replicord_clock WHERE applied > 0;\
         UPDATE _replicord_clock SET applied = applied + 1 WHERE origin_id = {peer};\
         UPDATE _replicord_state SET lamport = MIN(lamport, 9223372036854775806) + 1 WHERE id = 0;",
        peer = peer_expr(),
        counter = next_counter_expr(),
        lamport = next_lamport_expr(),
        table = quote_literal(&meta.name),
        kind = kind.to_code(),
    )
}

fn create_trigger(conn: &Connection, name: &str, ddl: &str) -> Result<()> {
    conn.execute_batch(&format!("CREATE TRIGGER {} {ddl};", quote_ident(name)))?;
    Ok(())
}

pub(crate) fn drop_capture_triggers(conn: &Connection, table: &str) -> Result<()> {
    let mut statement = conn.prepare(
        "SELECT name FROM sqlite_master \
         WHERE type = 'trigger' AND tbl_name = ?1 AND name LIKE '\\_replicord\\_cap\\_%' ESCAPE '\\'",
    )?;
    let names = statement
        .query_map([table], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(statement);
    for name in names {
        conn.execute_batch(&format!("DROP TRIGGER IF EXISTS {};", quote_ident(&name)))?;
    }
    Ok(())
}

/// Install (or reinstall) capture triggers for a registered table.
pub fn install_triggers(conn: &Connection, meta: &TableMeta) -> Result<()> {
    drop_capture_triggers(conn, &meta.name)?;

    let table = quote_ident(&meta.name);
    let insert_body = emit_op(
        meta,
        &pk_expr(meta, "NEW"),
        ChangeKind::Insert,
        None,
        "NULL",
        &row_expr(meta, "NEW"),
    );
    create_trigger(
        conn,
        &format!("_replicord_cap_{}_ins", meta.name),
        &format!(
            "AFTER INSERT ON {table} WHEN replicord_capture_enabled() BEGIN {insert_body} END"
        ),
    )?;

    let delete_body = emit_op(
        meta,
        &pk_expr(meta, "OLD"),
        ChangeKind::Delete,
        None,
        &row_expr(meta, "OLD"),
        "NULL",
    );
    create_trigger(
        conn,
        &format!("_replicord_cap_{}_del", meta.name),
        &format!(
            "AFTER DELETE ON {table} WHEN replicord_capture_enabled() BEGIN {delete_body} END"
        ),
    )?;

    let pk_same = meta
        .pk_columns
        .iter()
        .map(|column| format!("OLD.{} IS NEW.{}", quote_ident(column), quote_ident(column)))
        .collect::<Vec<_>>()
        .join(" AND ");
    let pk_same = if pk_same.is_empty() {
        "1".to_owned()
    } else {
        pk_same
    };
    let pk_diff = meta
        .pk_columns
        .iter()
        .map(|column| {
            format!(
                "OLD.{} IS NOT NEW.{}",
                quote_ident(column),
                quote_ident(column)
            )
        })
        .collect::<Vec<_>>()
        .join(" OR ");

    for (index, column) in meta.columns.iter().enumerate() {
        if meta.pk_columns.contains(column) {
            continue;
        }
        let body = emit_op(
            meta,
            &pk_expr(meta, "NEW"),
            ChangeKind::Update,
            Some(column),
            &format!("replicord_encode_value(OLD.{})", quote_ident(column)),
            &format!("replicord_encode_value(NEW.{})", quote_ident(column)),
        );
        create_trigger(
            conn,
            &format!("_replicord_cap_{}_upd_{index}", meta.name),
            &format!(
                "AFTER UPDATE OF {column} ON {table} WHEN replicord_capture_enabled() \
                 AND {pk_same} AND OLD.{column} IS NOT NEW.{column} BEGIN {body} END",
                column = quote_ident(column),
            ),
        )?;
    }

    let update_pk_columns = meta
        .pk_columns
        .iter()
        .map(|column| quote_ident(column))
        .collect::<Vec<_>>()
        .join(", ");
    let delete_old = emit_op(
        meta,
        &pk_expr(meta, "OLD"),
        ChangeKind::Delete,
        None,
        &row_expr(meta, "OLD"),
        "NULL",
    );
    let insert_new = emit_op(
        meta,
        &pk_expr(meta, "NEW"),
        ChangeKind::Insert,
        None,
        "NULL",
        &row_expr(meta, "NEW"),
    );
    create_trigger(
        conn,
        &format!("_replicord_cap_{}_upk", meta.name),
        &format!(
            "AFTER UPDATE OF {update_pk_columns} ON {table} WHEN replicord_capture_enabled() \
             AND ({pk_diff}) BEGIN {delete_old} {insert_new} END"
        ),
    )?;

    Ok(())
}
