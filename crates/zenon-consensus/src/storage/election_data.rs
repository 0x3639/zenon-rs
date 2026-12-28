//! Cached election outcome (`consensus/storage/election_data.go`).

use zenon_common::types::{Address, PillarDelegation};

use crate::error::ConsensusError;

use super::point::{i512_to_minimal_be_bytes, minimal_be_bytes_to_i512};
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
    #[must_use]
    pub fn new(producers: Vec<Address>, delegations: Vec<PillarDelegation>) -> Self {
        Self {
            producers,
            delegations,
        }
    }

    /// Encodes the election data as an `ElectionDataProto` protobuf message
    /// (`ElectionData.Marshal`).
    #[must_use]
    pub fn marshal(&self) -> Vec<u8> {
        let delegations = self
            .delegations
            .iter()
            .map(|el| PillarDelegationProto {
                producing_address: el.producing.bytes().to_vec(),
                name: el.name.clone(),
                weight: i512_to_minimal_be_bytes(el.weight),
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
            let weight = minimal_be_bytes_to_i512(&p.weight)?;
            delegations.push(PillarDelegation {
                name: p.name,
                producing,
                weight,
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
#[must_use]
pub fn gen_election_data(
    producers: Vec<Address>,
    delegations: Vec<PillarDelegation>,
) -> ElectionData {
    ElectionData::new(producers, delegations)
}

#[cfg(test)]
mod tests {
    use zenon_common::math::I512;

    use super::*;

    #[test]
    fn election_data_unmarshal_refuses_other_wire_types() {
        // A delegation with a valid address and name, and its weight as a varint.
        let mut inner = vec![0x0a, 20];
        inner.extend_from_slice(&[0xab; 20]);
        inner.extend_from_slice(&[0x12, 0x02, b'p', b'1']);
        let valid = [&[0x12, inner.len() as u8][..], &inner].concat();
        inner.extend_from_slice(&[0x18, 0x05]);
        let bad_weight = [&[0x12, inner.len() as u8][..], &inner].concat();

        let decoded = ElectionData::unmarshal(&valid).unwrap();
        assert_eq!(
            decoded.delegations,
            [PillarDelegation::new("p1", Address([0xab; 20]), I512::ZERO)]
        );

        for (bytes, want) in [
            (vec![0x08, 0x00], "producer wrong wire type 0"),
            (vec![0x10, 0x00], "delegation wrong wire type 0"),
            (bad_weight, "weight wrong wire type 0"),
        ] {
            assert_eq!(
                ElectionData::unmarshal(&bytes).unwrap_err().to_string(),
                format!("election: corrupt election data encoding: {want}")
            );
        }
    }

    #[test]
    fn election_data_rejects_oversized_weight_and_roundtrips_large_weight() {
        let addr = Address([0x42; 20]);
        let large = I512::from_dec_str("100000000000000000000").unwrap();
        let ed = gen_election_data(
            vec![addr],
            vec![PillarDelegation::new("p-big", addr, large)],
        );
        let bytes = ed.marshal();
        let decoded = ElectionData::unmarshal(&bytes).unwrap();
        assert_eq!(decoded, ed);

        let bad = ElectionDataProto {
            producers: Vec::new(),
            delegations: vec![PillarDelegationProto {
                producing_address: addr.bytes().to_vec(),
                name: "bad".into(),
                weight: vec![0xff; 65],
            }],
        };
        assert_eq!(
            ElectionData::unmarshal(&bad.encode_to_vec())
                .unwrap_err()
                .to_string(),
            "election: corrupt election data encoding: invalid weight: invalid uint256 byte length"
        );
    }
}
