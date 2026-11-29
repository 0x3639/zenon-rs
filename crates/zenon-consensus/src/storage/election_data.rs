//! Cached election outcome (`consensus/storage/election_data.go`).

use prost::Message;
use zenon_common::types::{Address, PillarDelegation};

use crate::error::ConsensusError;

use super::point::{bigint_to_minimal_be_bytes, minimal_be_bytes_to_bigint};
use super::proto::{ElectionDataProto, PillarDelegationProto};

/// Outcome of one election, cached in the consensus database under the hash of the proof
/// momentum that seeded it (`storage.ElectionData`).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ElectionData {
    pub producers: Vec<Address>,
    pub delegations: Vec<PillarDelegation>,
}

impl ElectionData {
    /// Creates a new `ElectionData` (`storage.GenElectionData`).
    pub fn new(producers: Vec<Address>, delegations: Vec<PillarDelegation>) -> Self {
        Self {
            producers,
            delegations,
        }
    }

    /// Encodes the election data as an `ElectionDataProto` protobuf message
    /// (`ElectionData.Marshal`).
    pub fn marshal(&self) -> Vec<u8> {
        let delegations = self
            .delegations
            .iter()
            .map(|el| PillarDelegationProto {
                producing_address: el.producing.bytes().to_vec(),
                name: el.name.clone(),
                weight: bigint_to_minimal_be_bytes(&el.weight),
            })
            .collect();

        let producers = self
            .producers
            .iter()
            .map(|el| el.bytes().to_vec())
            .collect();

        let pb = ElectionDataProto {
            producers,
            delegations,
        };
        pb.encode_to_vec()
    }

    /// Decodes an `ElectionDataProto` protobuf message into `self` (`ElectionData.Unmarshal`).
    pub fn unmarshal_into(&mut self, buf: &[u8]) -> Result<(), ConsensusError> {
        let pb = ElectionDataProto::decode_go(buf)?;

        let mut delegations = Vec::with_capacity(pb.delegations.len());
        for p in pb.delegations {
            let producing = Address::from_bytes(&p.producing_address)?;
            delegations.push(PillarDelegation {
                name: p.name,
                producing,
                weight: minimal_be_bytes_to_bigint(&p.weight),
            });
        }

        let mut producers = Vec::with_capacity(pb.producers.len());
        for p in pb.producers {
            let addr = Address::from_bytes(&p)?;
            producers.push(addr);
        }

        self.delegations = delegations;
        self.producers = producers;
        Ok(())
    }

    /// Decodes an `ElectionDataProto` protobuf message into a fresh [`ElectionData`].
    pub fn unmarshal(buf: &[u8]) -> Result<Self, ConsensusError> {
        let mut data = Self::default();
        data.unmarshal_into(buf)?;
        Ok(data)
    }
}

/// Convenience constructor mirroring Go `storage.GenElectionData`.
pub fn gen_election_data(
    producers: Vec<Address>,
    delegations: Vec<PillarDelegation>,
) -> ElectionData {
    ElectionData::new(producers, delegations)
}

#[cfg(test)]
mod tests {
    use num_bigint::BigInt;

    use super::*;

    #[test]
    fn election_data_unmarshal_skips_mismatched_wire_types_like_go() {
        // 0800: tag 1 (producers, expected LengthDelimited) encoded as Varint 0 -> skipped.
        let ed1 = ElectionData::unmarshal(&hex::decode("0800").unwrap()).expect("0800 must decode");
        assert!(ed1.producers.is_empty());
        assert!(ed1.delegations.is_empty());

        // Top-level tag 2 (delegations, expected LengthDelimited) encoded as Varint 0 -> skipped.
        let ed2 = ElectionData::unmarshal(&hex::decode("1000").unwrap()).expect("1000 must decode");
        assert!(ed2.producers.is_empty());
        assert!(ed2.delegations.is_empty());

        // Inner PillarDelegationProto with valid 20B producingAddress (tag 1), valid name (tag 2),
        // and mismatched wire type Varint on tag 3 (weight, expected LengthDelimited) -> skipped, weight=0.
        let addr = Address([0xab; 20]);
        let mut inner = Vec::new();
        inner.push(0x0a); // tag 1, len-delimited
        inner.push(20);
        inner.extend_from_slice(addr.bytes());
        inner.extend_from_slice(&[0x12, 0x02, b'p', b'1']); // tag 2, "p1"
        inner.extend_from_slice(&[0x18, 0x05]); // tag 3, varint 5 (mismatched wire type -> skipped)

        let mut outer = vec![0x12, inner.len() as u8]; // tag 2 (delegations), len-delimited
        outer.extend_from_slice(&inner);

        let ed3 = ElectionData::unmarshal(&outer)
            .expect("inner mismatched wire type in PillarDelegationProto must decode");
        assert_eq!(ed3.delegations.len(), 1);
        assert_eq!(ed3.delegations[0].name, "p1");
        assert_eq!(ed3.delegations[0].producing, addr);
        assert_eq!(ed3.delegations[0].weight, BigInt::ZERO);
    }
}
