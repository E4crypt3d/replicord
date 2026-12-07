//! Hostile input must produce errors, never panics or unbounded work.

use proptest::prelude::*;

use replicord_core::Message;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn arbitrary_bytes_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..4096)) {
        let _ = Message::decode(&bytes, 8192);
    }

    #[test]
    fn arbitrary_payloads_behind_a_valid_envelope_never_panic(
        payload in proptest::collection::vec(any::<u8>(), 0..4096)
    ) {
        let mut frame = Vec::with_capacity(payload.len() + 6);
        frame.extend_from_slice(b"RPLD");
        frame.extend_from_slice(&1u16.to_le_bytes());
        frame.extend_from_slice(&payload);
        let _ = Message::decode(&frame, 8192);
    }

    #[test]
    fn frame_limit_is_respected(len in 0usize..8192) {
        let frame = vec![0u8; len];
        let result = Message::decode(&frame, 128);
        prop_assert!(result.is_err() || len <= 128);
    }
}
