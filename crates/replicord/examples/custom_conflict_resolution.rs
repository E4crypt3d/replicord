//! Concurrent edits merge with a deterministic custom resolver.

use std::sync::Arc;

use replicord::{
    ConflictPolicy, PeerId, Replica, ReplicaConfig, Resolution, ResolveContext, SqlValue,
    TablePolicy,
};
use replicord_testing::sync_pair;

/// Keep whichever text is longer; ties fall back to the remote value.
fn prefer_longer(context: &ResolveContext<'_>) -> Resolution {
    match (context.local, context.remote) {
        (SqlValue::Text(local), SqlValue::Text(remote)) if remote.len() > local.len() => {
            Resolution::TakeRemote
        }
        _ => Resolution::KeepLocal,
    }
}

fn replica(peer: PeerId, policy: TablePolicy) -> Result<Replica, Box<dyn std::error::Error>> {
    let mut replica = Replica::open_in_memory(ReplicaConfig::new(peer))?;
    replica
        .connection()
        .execute_batch("CREATE TABLE articles(id INTEGER PRIMARY KEY, body TEXT NOT NULL)")?;
    replica.register_resolver("prefer_longer", Arc::new(prefer_longer));
    replica.register_table_with_policy("articles", policy)?;
    Ok(replica)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let policy =
        TablePolicy::lww().with_column("body", ConflictPolicy::Custom("prefer_longer".into()));
    let mut a = replica(PeerId::random()?, policy.clone())?;
    let mut b = replica(PeerId::random()?, policy)?;

    a.connection()
        .execute("INSERT INTO articles(id, body) VALUES (1, 'base')", [])?;
    sync_pair(&mut a, &mut b)?;

    a.connection().execute(
        "UPDATE articles SET body = 'the longer text from a' WHERE id = 1",
        [],
    )?;
    b.connection()
        .execute("UPDATE articles SET body = 'short' WHERE id = 1", [])?;
    sync_pair(&mut a, &mut b)?;
    sync_pair(&mut a, &mut b)?;

    for (name, replica) in [("a", &a), ("b", &b)] {
        let body: String = replica.connection().query_row(
            "SELECT body FROM articles WHERE id = 1",
            [],
            |row| row.get(0),
        )?;
        println!("{name}: {body}");
    }
    Ok(())
}
