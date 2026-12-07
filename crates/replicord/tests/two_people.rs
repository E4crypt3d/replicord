//! Two people, two databases, one shared address book: offline edits,
//! restarts, a delete, and a later third device.

use std::path::PathBuf;

use replicord::{PeerId, Replica, ReplicaConfig, TablePolicy};
use replicord_testing::sync_pair;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS contacts (
    id    TEXT PRIMARY KEY NOT NULL,
    name  TEXT NOT NULL,
    phone TEXT,
    notes TEXT
);
CREATE TABLE IF NOT EXISTS tasks (
    id    INTEGER PRIMARY KEY,
    title TEXT NOT NULL
);
"#;

fn open(directory: &std::path::Path, name: &str, byte: u8) -> Replica {
    let path: PathBuf = directory.join(format!("{name}.db"));
    let mut replica =
        Replica::open(&path, ReplicaConfig::new(PeerId::from_bytes([byte; 32]))).expect("open");
    replica.connection().execute_batch(SCHEMA).expect("schema");
    replica
        .register_table_with_policy("contacts", TablePolicy::lww())
        .expect("register contacts");
    replica
        .register_table_with_policy("tasks", TablePolicy::report_only())
        .expect("register tasks");
    replica
}

fn contact(replica: &Replica, id: &str) -> Option<(String, String, Option<String>)> {
    replica
        .connection()
        .query_row(
            "SELECT name, phone, notes FROM contacts WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .ok()
}

fn ids(replica: &Replica) -> Vec<String> {
    let mut statement = replica
        .connection()
        .prepare("SELECT id FROM contacts ORDER BY id")
        .expect("prepare");
    statement
        .query_map([], |row| row.get(0))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("collect")
}

fn insert_contact(replica: &Replica, id: &str, name: &str, phone: Option<&str>) {
    replica
        .connection()
        .execute(
            "INSERT INTO contacts (id, name, phone, notes) VALUES (?1, ?2, ?3, NULL)",
            (id, name, phone),
        )
        .expect("insert contact");
}

#[test]
fn two_people_edit_offline_and_converge_after_a_restart() {
    let directory = tempfile::tempdir().expect("tempdir");
    let mut alice = open(directory.path(), "alice", 1);
    let mut bob = open(directory.path(), "bob", 2);

    insert_contact(&alice, "ada", "Ada Lovelace", Some("100"));
    insert_contact(&alice, "grace", "Grace Hopper", Some("200"));
    insert_contact(&alice, "alan", "Alan Turing", Some("300"));
    alice
        .connection()
        .execute(
            "INSERT INTO tasks (id, title) VALUES (1, 'read the notes')",
            [],
        )
        .expect("task");

    sync_pair(&mut alice, &mut bob).expect("initial sync");
    assert_eq!(ids(&alice), ids(&bob));
    assert_eq!(ids(&bob), ["ada", "alan", "grace"]);

    // Both edit the same phone while disconnected, in different directions.
    alice
        .connection()
        .execute(
            "UPDATE contacts SET phone = '111', notes = 'met in london' WHERE id = 'ada'",
            [],
        )
        .expect("alice edit");
    bob.connection()
        .execute("UPDATE contacts SET phone = '222' WHERE id = 'ada'", [])
        .expect("bob edit");
    // Bob removes a contact; Alice adds one and a task.
    bob.connection()
        .execute("DELETE FROM contacts WHERE id = 'alan'", [])
        .expect("delete");
    insert_contact(&alice, "katherine", "Katherine Johnson", None);
    alice
        .connection()
        .execute(
            "INSERT INTO tasks (id, title) VALUES (2, 'call katherine')",
            [],
        )
        .expect("task");

    // Both applications restart before they reconnect.
    drop(alice);
    drop(bob);
    let mut alice = open(directory.path(), "alice", 1);
    let mut bob = open(directory.path(), "bob", 2);

    sync_pair(&mut alice, &mut bob).expect("reconnect");
    assert_eq!(ids(&alice), ids(&bob));
    assert!(ids(&alice).contains(&"katherine".to_string()));
    assert!(!ids(&alice).contains(&"alan".to_string()));

    let ada = contact(&alice, "ada").expect("ada");
    assert_eq!(ada.0, "Ada Lovelace");
    assert!(
        ada.1 == "111" || ada.1 == "222",
        "unexpected winning phone: {}",
        ada.1
    );
    assert_eq!(contact(&bob, "ada"), Some(ada.clone()));
    assert_eq!(ada.2.as_deref(), Some("met in london"));

    let tasks: i64 = bob
        .connection()
        .query_row("SELECT count(*) FROM tasks", [], |row| row.get(0))
        .expect("tasks");
    assert_eq!(tasks, 2);

    // A third device joins later and receives the settled state.
    let mut carol = open(directory.path(), "carol", 3);
    sync_pair(&mut alice, &mut carol).expect("third device");
    assert_eq!(ids(&carol), ids(&alice));
    assert_eq!(contact(&carol, "ada"), Some(ada));
    let carol_tasks: i64 = carol
        .connection()
        .query_row("SELECT count(*) FROM tasks", [], |row| row.get(0))
        .expect("tasks");
    assert_eq!(carol_tasks, 2);
}

#[test]
fn a_delete_and_a_concurrent_update_do_not_resurrect_the_row() {
    let directory = tempfile::tempdir().expect("tempdir");
    let mut alice = open(directory.path(), "alice", 4);
    let mut bob = open(directory.path(), "bob", 5);
    insert_contact(&alice, "edsger", "Edsger Dijkstra", Some("1"));
    sync_pair(&mut alice, &mut bob).expect("initial");

    bob.connection()
        .execute("DELETE FROM contacts WHERE id = 'edsger'", [])
        .expect("delete");
    // Alice updates a column of the row Bob deleted.
    alice
        .connection()
        .execute(
            "UPDATE contacts SET notes = 'shortest path' WHERE id = 'edsger'",
            [],
        )
        .expect("update");

    // Sync twice so both directions settle regardless of which operation is
    // applied first.
    sync_pair(&mut alice, &mut bob).expect("first");
    sync_pair(&mut bob, &mut alice).expect("second");

    assert_eq!(contact(&alice, "edsger"), None);
    assert_eq!(contact(&bob, "edsger"), None);
    assert_eq!(ids(&alice), ids(&bob));
}
