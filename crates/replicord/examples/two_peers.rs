//! Two replicas exchange changes over an in-memory transport.

use replicord::{PeerId, Replica, ReplicaConfig};
use replicord_testing::sync_pair;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut a = Replica::open_in_memory(ReplicaConfig::new(PeerId::random()?))?;
    let mut b = Replica::open_in_memory(ReplicaConfig::new(PeerId::random()?))?;

    for replica in [&mut a, &mut b] {
        replica
            .connection()
            .execute_batch("CREATE TABLE notes(id INTEGER PRIMARY KEY, body TEXT NOT NULL)")?;
        replica.register_table("notes")?;
    }

    a.connection()
        .execute("INSERT INTO notes(id, body) VALUES (1, 'hello')", [])?;
    b.connection()
        .execute("INSERT INTO notes(id, body) VALUES (2, 'world')", [])?;

    let report = sync_pair(&mut a, &mut b)?;
    println!(
        "sent {} ops, applied {} ops",
        report.ops_sent, report.apply.applied
    );

    for (name, replica) in [("a", &a), ("b", &b)] {
        let rows: Vec<(i64, String)> = replica
            .connection()
            .prepare("SELECT id, body FROM notes ORDER BY id")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?;
        println!("{name}: {rows:?}");
    }
    Ok(())
}
