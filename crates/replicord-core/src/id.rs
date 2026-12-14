use std::fmt;

use serde::{Deserialize, Serialize};

/// Stable identity of a replica.
///
/// 32 bytes so that a replica's identity can be an Ed25519 public key once
/// authenticated transports are enabled. Replicas without a cryptographic
/// identity generate a random value at provisioning time.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PeerId([u8; 32]);

impl PeerId {
    /// Construct an identity from raw bytes.
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Borrow the raw bytes.
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Generate a fresh random identity.
    ///
    /// # Errors
    /// Fails when the operating system random source is unavailable.
    pub fn random() -> crate::Result<Self> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes)
            .map_err(|error| crate::Error::RandomSource(error.to_string()))?;
        Ok(Self(bytes))
    }

    /// Lowercase hexadecimal representation, 64 characters.
    pub fn to_hex(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::with_capacity(64);
        for byte in self.0 {
            let _ = write!(out, "{byte:02x}");
        }
        out
    }

    /// Parse a 64-character hexadecimal identity.
    pub fn from_hex(text: &str) -> Option<Self> {
        if text.len() != 64 {
            return None;
        }
        let mut bytes = [0u8; 32];
        for (slot, chunk) in bytes
            .iter_mut()
            .zip(text.as_bytes().as_chunks::<2>().0.iter())
        {
            let high = (chunk[0] as char).to_digit(16)?;
            let low = (chunk[1] as char).to_digit(16)?;
            *slot = (high * 16 + low) as u8;
        }
        Some(Self(bytes))
    }
}

impl fmt::Debug for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PeerId({})", self.to_hex())
    }
}

impl fmt::Display for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// Globally unique identity of an operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct OpId {
    /// Replica that created the operation.
    pub origin: PeerId,
    /// Strictly increasing per origin, starting at 1, with no gaps among
    /// operations that exist anywhere.
    pub counter: u64,
}

impl OpId {
    /// Construct an operation id.
    pub const fn new(origin: PeerId, counter: u64) -> Self {
        Self { origin, counter }
    }
}

impl fmt::Display for OpId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.origin, self.counter)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_id_hex_round_trip() {
        let peer = PeerId::from_bytes([0xab; 32]);
        assert_eq!(PeerId::from_hex(&peer.to_hex()), Some(peer));
        assert_eq!(PeerId::from_hex("zz"), None);
        assert_eq!(PeerId::from_hex(&peer.to_hex()[..62]), None);
    }

    #[test]
    fn random_peer_ids_differ() {
        let a = PeerId::random().expect("os random source");
        let b = PeerId::random().expect("os random source");
        assert_ne!(a, b);
    }
}
