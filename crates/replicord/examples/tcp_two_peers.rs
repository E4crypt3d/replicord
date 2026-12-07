//! Two file-backed replicas synchronizing over a real TCP socket.
//!
//! Run with: `cargo run --example tcp_two_peers`

use std::time::Duration;

use replicord::net::{connect_tcp, StreamConfig, TcpListener};
use replicord::{synchronize, PeerId, Replica, ReplicaConfig, Role, SyncConfig, TablePolicy};

fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let directory = tempfile::tempdir()?;
    let mut alice = Replica::open(
        directory.path().join("alice.db"),
        ReplicaConfig::new(PeerId::random()?),
    )?;
    let mut bob = Replica::open(
        directory.path().join("bob.db"),
        ReplicaConfig::new(PeerId::random()?),
    )?;
    for replica in [&mut alice, &mut bob] {
        replica.connection().execute_batch(
            "CREATE TABLE IF NOT EXISTS notes (id INTEGER PRIMARY KEY, body TEXT NOT NULL)",
        )?;
        replica.register_table_with_policy("notes", TablePolicy::report_only())?;
    }
    alice
        .connection()
        .execute("INSERT INTO notes (body) VALUES ('hello over tcp')", [])?;

    let config = StreamConfig {
        read_timeout: Some(Duration::from_secs(10)),
        write_timeout: Some(Duration::from_secs(10)),
        ..StreamConfig::default()
    };
    let listener = TcpListener::bind(("127.0.0.1", 0), config.clone())?;
    let address = listener.local_addr()?;
    println!("listening on {address}");

    let bob_ref = &mut bob;
    std::thread::scope(
        |scope| -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            let server = scope.spawn(move || -> Result<(), String> {
                let mut stream = listener.accept().map_err(|error| error.to_string())?;
                synchronize(
                    bob_ref,
                    &mut stream,
                    Role::Responder,
                    &SyncConfig::default(),
                )
                .map_err(|error| error.to_string())?;
                Ok(())
            });
            let mut stream = connect_tcp(address, &config)?;
            synchronize(
                &mut alice,
                &mut stream,
                Role::Initiator,
                &SyncConfig::default(),
            )?;
            server
                .join()
                .map_err(|_| "server thread panicked")?
                .map_err(|error| format!("server: {error}"))?;
            Ok(())
        },
    )?;

    let body: String = bob
        .connection()
        .query_row("SELECT body FROM notes", [], |row| row.get(0))?;
    println!("bob received: {body}");
    Ok(())
}
