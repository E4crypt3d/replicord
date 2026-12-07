#![no_main]

use libfuzzer_sys::fuzz_target;
use replicord_core::Message;

const MAX_FRAME: usize = 16 * 1024 * 1024;

fuzz_target!(|data: &[u8]| {
    if let Ok(message) = Message::decode(data, MAX_FRAME) {
        let encoded = message.encode().expect("a decoded message re-encodes");
        let decoded = Message::decode(&encoded, MAX_FRAME).expect("encoded bytes decode");
        assert_eq!(decoded, message);
    }

    let mut framed = Vec::with_capacity(data.len() + 6);
    framed.extend_from_slice(b"RPLD");
    framed.extend_from_slice(&1u16.to_le_bytes());
    framed.extend_from_slice(data);
    if let Ok(message) = Message::decode(&framed, MAX_FRAME) {
        assert!(message.validate().is_ok());
    }
});
