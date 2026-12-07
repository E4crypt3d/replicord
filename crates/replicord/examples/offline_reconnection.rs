//! Replicas write while disconnected, then catch up.

use replicord::{PeerId, Replica, ReplicaConfig};
use replicord_testing::sync_pair;

fn open(path: &std::path::Path, peer: PeerId) -> Result<Replica, Box<dyn std::error::Error>> {
    let mut replica = Replica::open(path, ReplicaConfig::new(peer))?;
    replica.connection().execute_batch(
        "CREATE TABLE IF NOT EXISTS notes(id INTEGER PRIMARY KEY, body TEXT NOT NULL)",
    )?;
    replica.register_table("notes")?;
    Ok(replica)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let id_a = PeerId::random()?;
    let id_b = PeerId::random()?;
    let path_a = directory.path().join("a.db");
    let path_b = directory.path().join("b.db");

    {
        let mut a = open(&path_a, id_a)?;
        let mut b = open(&path_b, id_b)?;
        a.connection()
            .execute("INSERT INTO notes(id, body) VALUES (1, 'online')", [])?;
        sync_pair(&mut a, &mut b)?;
    }

    // Both replicas write while disconnected.
    {
        let a = open(&path_a, id_a)?;
        a.connection()
            .execute("INSERT INTO notes(id, body) VALUES (2, 'a offline')", [])?;
    }
    {
        let b = open(&path_b, id_b)?;
        b.connection()
            .execute("INSERT INTO notes(id, body) VALUES (3, 'b offline')", [])?;
    }

    let mut a = open(&path_a, id_a)?;
    let mut b = open(&path_b, id_b)?;
    let report = sync_pair(&mut a, &mut b)?;
    println!(
        "caught up: sent {}, applied {}, stalled: {}",
        report.ops_sent, report.apply.applied, report.stalled
    );

    let rows: Vec<(i64, String)> = a
        .connection()
        .prepare("SELECT id, body FROM notes ORDER BY id")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?;
    println!("a: {rows:?}");
    Ok(())
}
