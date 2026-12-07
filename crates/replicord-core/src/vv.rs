use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::id::PeerId;

/// Per-origin contiguous applied prefix: "I hold every operation of origin P
/// with counter <= get(P)".
///
/// The operation log enforces contiguity per origin, so a version vector is an
/// exact summary of what a replica holds. Operations waiting on missing
/// dependencies are kept outside the log and are therefore not advertised.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct VersionVector(BTreeMap<PeerId, u64>);

impl VersionVector {
    /// An empty vector.
    pub fn new() -> Self {
        Self::default()
    }

    /// Highest applied counter for `peer`, or zero.
    pub fn get(&self, peer: &PeerId) -> u64 {
        self.0.get(peer).copied().unwrap_or(0)
    }

    /// Set the counter for `peer`; zero removes the entry.
    pub fn set(&mut self, peer: PeerId, counter: u64) {
        if counter == 0 {
            self.0.remove(&peer);
        } else {
            self.0.insert(peer, counter);
        }
    }

    /// Record `counter` for `peer` if it is newer. Returns whether the vector
    /// changed.
    pub fn observe(&mut self, peer: PeerId, counter: u64) -> bool {
        if counter > self.get(&peer) {
            self.set(peer, counter);
            true
        } else {
            false
        }
    }

    /// Iterate origins in deterministic order.
    pub fn iter(&self) -> impl Iterator<Item = (&PeerId, &u64)> {
        self.0.iter()
    }

    /// True when no origin is recorded.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Number of recorded origins.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// True when this vector holds at least everything `other` holds.
    pub fn dominates(&self, other: &VersionVector) -> bool {
        other
            .0
            .iter()
            .all(|(peer, counter)| self.get(peer) >= *counter)
    }

    /// Origins where `other` holds operations this vector does not, with the
    /// first missing counter.
    pub fn deficits(&self, other: &VersionVector) -> Vec<(PeerId, u64)> {
        other
            .0
            .iter()
            .filter_map(|(peer, counter)| {
                let mine = self.get(peer);
                (mine < *counter).then_some((*peer, mine + 1))
            })
            .collect()
    }

    /// Merge: take the maximum counter per origin.
    pub fn merge(&mut self, other: &VersionVector) {
        for (peer, counter) in other.iter() {
            self.observe(*peer, *counter);
        }
    }

    /// Sum of all counters: the number of operations represented.
    pub fn total_ops(&self) -> u64 {
        self.0.values().sum()
    }
}

impl FromIterator<(PeerId, u64)> for VersionVector {
    fn from_iter<T: IntoIterator<Item = (PeerId, u64)>>(iter: T) -> Self {
        let mut vv = VersionVector::new();
        for (peer, counter) in iter {
            vv.observe(peer, counter);
        }
        vv
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(byte: u8) -> PeerId {
        PeerId::from_bytes([byte; 32])
    }

    #[test]
    fn dominates_and_deficits() {
        let mut a = VersionVector::new();
        a.observe(peer(1), 3);
        let mut b = VersionVector::new();
        b.observe(peer(1), 2);
        b.observe(peer(2), 5);

        assert!(!a.dominates(&b));
        assert!(!b.dominates(&a));
        assert_eq!(a.deficits(&b), vec![(peer(2), 1)]);
        assert_eq!(b.deficits(&a), vec![(peer(1), 3)]);

        let mut c = VersionVector::new();
        c.observe(peer(1), 3);
        c.observe(peer(2), 5);
        assert!(c.dominates(&a));
        assert!(c.dominates(&b));
        assert!(c.deficits(&a).is_empty());
    }

    #[test]
    fn merge_takes_maximum() {
        let mut a = VersionVector::new();
        a.observe(peer(1), 7);
        let mut b = VersionVector::new();
        b.observe(peer(1), 4);
        b.observe(peer(2), 2);
        a.merge(&b);
        assert_eq!(a.get(&peer(1)), 7);
        assert_eq!(a.get(&peer(2)), 2);
        assert_eq!(a.total_ops(), 9);
    }
}
