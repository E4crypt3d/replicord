//! Frozen wire-format fixtures. A failure here means a change altered bytes that
//! a released peer may already send or expect. Update the fixture only with a
//! protocol-version decision and a compatibility note in `CHANGELOG.md`.

use replicord::{Ack, Change, Error, Message, Op, OpId, PeerId, SqlValue, VersionVector};
use replicord_core::OpsBatch;

const HELLO: &str = "52504c44010000011111111111111111111111111111111111111111111111111111111111111111333333333333333333333333333333333333333333333333333333333333333302111111111111111111111111111111111111111111111111111111111111111103222222222222222222222222222222222222222222222222222222222222222201";
const OPS: &str = "52504c44010002021111111111111111111111111111111111111111111111111111111111111111040211111111111111111111111111111111111111111111111111111111111111110322222222222222222222222222222222222222222222222222222222222222220107056e6f74657301010200020102030568656c6c6f1111111111111111111111111111111111111111111111111111111111111111050211111111111111111111111111111111111111111111111111111111111111110422222222222222222222222222222222222222222222222222222222222222220108056e6f7465730101020104626f6479030568656c6c6f0307676f6f64627965";
const ACK: &str = "52504c4401000302111111111111111111111111111111111111111111111111111111111111111105222222222222222222222222222222222222222222222222222222222222222202";
const DONE: &str = "52504c44010004";
const ABORT: &str = "52504c44010005022a70656572206964656e74696669656420697473656c662061732074686973207265706c69636120287029";

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn summary() -> VersionVector {
    let mut summary = VersionVector::new();
    summary.set(PeerId::from_bytes([0x11; 32]), 3);
    summary.set(PeerId::from_bytes([0x22; 32]), 1);
    summary
}

fn ops() -> Message {
    let peer = PeerId::from_bytes([0x11; 32]);
    Message::Ops(OpsBatch {
        ops: vec![
            Op {
                id: OpId {
                    origin: peer,
                    counter: 4,
                },
                deps: summary(),
                lamport: 7,
                table: "notes".into(),
                pk: vec![SqlValue::Integer(1)],
                change: Change::Insert {
                    row: vec![SqlValue::Integer(1), SqlValue::Text("hello".into())],
                },
            },
            Op {
                id: OpId {
                    origin: peer,
                    counter: 5,
                },
                deps: {
                    let mut deps = summary();
                    deps.set(peer, 4);
                    deps
                },
                lamport: 8,
                table: "notes".into(),
                pk: vec![SqlValue::Integer(1)],
                change: Change::Update {
                    column: "body".into(),
                    before: SqlValue::Text("hello".into()),
                    after: SqlValue::Text("goodbye".into()),
                },
            },
        ],
    })
}

fn assert_fixture(expected: Message, golden: &str) {
    let encoded = expected.encode().expect("encode");
    assert_eq!(hex(&encoded), golden, "encoded bytes changed");
    let decoded =
        Message::decode(&encoded, replicord_core::DEFAULT_MAX_FRAME_BYTES).expect("decode");
    assert_eq!(decoded, expected, "decoded value changed");
    assert_eq!(
        Message::decode(
            &golden_bytes(golden),
            replicord_core::DEFAULT_MAX_FRAME_BYTES
        )
        .expect("fixture"),
        expected
    );
}

fn golden_bytes(golden: &str) -> Vec<u8> {
    (0..golden.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&golden[index..index + 2], 16).expect("hex"))
        .collect()
}

#[test]
fn handshake_bytes_are_frozen() {
    assert_fixture(
        Message::hello(PeerId::from_bytes([0x11; 32]), [0x33; 32], summary()),
        HELLO,
    );
}

#[test]
fn operation_bytes_are_frozen() {
    assert_fixture(ops(), OPS);
}

#[test]
fn acknowledgement_and_done_bytes_are_frozen() {
    let mut applied = VersionVector::new();
    applied.set(PeerId::from_bytes([0x11; 32]), 5);
    applied.set(PeerId::from_bytes([0x22; 32]), 2);
    assert_fixture(Message::Ack(Ack { applied }), ACK);
    assert_fixture(Message::Done, DONE);
}

#[test]
fn abort_bytes_are_frozen() {
    let error = Error::SelfConnection { peer: "p".into() };
    assert_fixture(Message::abort(&error), ABORT);
}

#[test]
fn the_envelope_is_magic_then_little_endian_version() {
    let frame = golden_bytes(DONE);
    assert_eq!(&frame[..4], b"RPLD");
    assert_eq!(u16::from_le_bytes([frame[4], frame[5]]), 1);
}
