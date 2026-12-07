//! Compile-time contract: public types stay thread-safe and comparable, and
//! error types compose with ordinary error handling.

use replicord::{
    AbortCode, Ack, ApplyReport, Change, ChangeKind, ConflictPolicy, ConflictRecord, Error,
    Handshake, Message, Op, OpId, PeerId, PrunePolicy, PruneReport, Replica, ReplicaConfig,
    Resolution, ResolveContext, SqlValue, SyncConfig, SyncReport, TablePolicy, VersionVector,
};

fn send<T: Send>() {}
fn sync<T: Sync>() {}
fn error<T: std::error::Error + Send + Sync + 'static>() {}
fn clone_debug<T: Clone + std::fmt::Debug>() {}

#[test]
fn public_types_are_send_and_sync() {
    send::<Replica>();
    send::<Error>();
    send::<Message>();
    sync::<Error>();
    sync::<Message>();
    sync::<VersionVector>();
    sync::<PeerId>();
    sync::<OpId>();
    sync::<Op>();
    sync::<Change>();
    sync::<SqlValue>();
    sync::<ReplicaConfig>();
    sync::<SyncConfig>();
    sync::<TablePolicy>();
    sync::<ConflictPolicy>();
    sync::<PrunePolicy>();
    sync::<Resolution>();
    sync::<AbortCode>();
    sync::<Handshake>();
    sync::<Ack>();
    sync::<ConflictRecord>();

    error::<Error>();
    error::<replicord::SqliteError>();

    clone_debug::<ApplyReport>();
    clone_debug::<SyncReport>();
    clone_debug::<PruneReport>();
    clone_debug::<TablePolicy>();
    clone_debug::<Op>();

    // The store trait is object-safe: sessions accept `&mut dyn ReplicaStore`.
    fn _object_safe(_: &mut dyn replicord::MessageStream) {}
}

#[test]
fn a_typed_error_composes_with_question_mark() {
    fn fail() -> Result<(), Error> {
        Err(Error::SelfConnection {
            peer: PeerId::from_bytes([1; 32]).to_string(),
        })
    }
    fn outer() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        fail()?;
        Ok(())
    }
    assert!(outer().is_err());
}

#[test]
fn resolutions_compare_and_context_is_borrowed() {
    assert_eq!(Resolution::KeepLocal, Resolution::KeepLocal);
    assert_ne!(Resolution::TakeRemote, Resolution::KeepLocal);
    let context = ResolveContext {
        table: "t",
        column: "c",
        pk: &[SqlValue::Integer(1)],
        local: &SqlValue::Text("a".into()),
        remote: &SqlValue::Text("b".into()),
        remote_lamport: 1,
        remote_origin: PeerId::from_bytes([1; 32]),
        remote_counter: 2,
    };
    assert_eq!(context.remote_counter, 2);
    let _ = ChangeKind::Insert;
}
