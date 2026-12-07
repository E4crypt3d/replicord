//! Two replicas synchronizing over a WebSocket, the shape a Cloudflare Worker
//! or any browser-facing proxy relays.
//!
//! Run with: `cargo run --all-features --example websocket_two_peers`

use std::time::Duration;

use replicord::websocket::{WebSocketConfig, WebSocketStream};
use replicord::{synchronize, PeerId, Replica, ReplicaConfig, Role, SyncConfig, TablePolicy};

fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut alice = Replica::open_in_memory(ReplicaConfig::new(PeerId::random()?))?;
    let mut bob = Replica::open_in_memory(ReplicaConfig::new(PeerId::random()?))?;
    for replica in [&mut alice, &mut bob] {
        replica.connection().execute_batch(
            "CREATE TABLE IF NOT EXISTS notes (id INTEGER PRIMARY KEY, body TEXT NOT NULL)",
        )?;
        replica.register_table_with_policy("notes", TablePolicy::report_only())?;
    }
    bob.connection().execute(
        "INSERT INTO notes (body) VALUES ('hello over websocket')",
        [],
    )?;

    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
    let address = listener.local_addr()?;
    let config = WebSocketConfig::default();

    std::thread::scope(
        |scope| -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            let server_config = config.clone();
            let server = scope.spawn(move || -> Result<(), String> {
                let (stream, _) = listener.accept().map_err(|error| error.to_string())?;
                stream
                    .set_read_timeout(Some(Duration::from_secs(10)))
                    .map_err(|error| error.to_string())?;
                let mut stream = WebSocketStream::server(stream, &server_config)
                    .map_err(|error| error.to_string())?;
                synchronize(
                    &mut bob,
                    &mut stream,
                    Role::Responder,
                    &SyncConfig::default(),
                )
                .map_err(|error| error.to_string())?;
                Ok(())
            });
            let stream = std::net::TcpStream::connect(address)?;
            stream.set_read_timeout(Some(Duration::from_secs(10)))?;
            let mut stream = WebSocketStream::client(stream, "localhost", &config)?;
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

    let body: String = alice
        .connection()
        .query_row("SELECT body FROM notes", [], |row| row.get(0))?;
    println!("alice received: {body}");
    Ok(())
}
