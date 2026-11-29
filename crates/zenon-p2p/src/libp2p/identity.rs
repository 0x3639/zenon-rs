//! Secp256k1 ECDSA <-> libp2p identity and `NodeId` conversions (`p2p/libp2p/identity.go`).

use k256::ecdsa::{SigningKey, VerifyingKey};
use libp2p::identity::{Keypair, PublicKey};
use libp2p::PeerId;

use crate::discover::{pubkey_id, NodeId};
use crate::peer_error::P2pError;

const MULTIHASH_IDENTITY_CODE: u64 = 0;

/// Converts a secp256k1 ECDSA [`SigningKey`] into a libp2p [`Keypair`]
/// (`ECDSAToLibp2pPrivKey`).
pub fn ecdsa_to_libp2p_keypair(ecdsa_key: &SigningKey) -> Result<Keypair, P2pError> {
    let mut raw: [u8; 32] = ecdsa_key.to_bytes().into();
    let sk = libp2p::identity::secp256k1::SecretKey::try_from_bytes(&mut raw)
        .map_err(|e| P2pError::other(format!("unmarshal secp256k1 key: {e}")))?;
    let secp_kp = libp2p::identity::secp256k1::Keypair::from(sk);
    Ok(Keypair::from(secp_kp))
}

/// Derives a libp2p [`PeerId`] from a secp256k1 ECDSA [`SigningKey`] (`PeerIDFromECDSA`).
pub fn peer_id_from_ecdsa(ecdsa_key: &SigningKey) -> Result<PeerId, P2pError> {
    let kp = ecdsa_to_libp2p_keypair(ecdsa_key)?;
    Ok(PeerId::from_public_key(&kp.public()))
}

/// Converts a secp256k1 [`VerifyingKey`] into a 64-byte [`NodeId`] (`PubkeyToNodeID`).
pub fn pubkey_to_node_id(pub_key: &VerifyingKey) -> NodeId {
    pubkey_id(pub_key)
}

/// Derives a libp2p [`PeerId`] from a 64-byte [`NodeId`] (validating the secp256k1 point).
pub fn peer_id_from_node_id(node_id: NodeId) -> Result<PeerId, P2pError> {
    let vk = node_id
        .pubkey()
        .map_err(|e| P2pError::other(format!("invalid node ID: {e}")))?;
    let compressed = vk.to_encoded_point(true);
    let lp2p_secp = libp2p::identity::secp256k1::PublicKey::try_from_bytes(compressed.as_bytes())
        .map_err(|e| P2pError::other(format!("convert pubkey: {e}")))?;
    Ok(PeerId::from_public_key(&PublicKey::from(lp2p_secp)))
}

/// Extracts the expected 64-byte [`NodeId`] from a libp2p [`PeerId`] (`nodeIDFromPeerID`).
///
/// Secp256k1 public keys encode to 37 protobuf bytes (`<= 42`), so libp2p embeds them inline
/// inside an identity multihash (`code == 0`). Non-secp2p or hashed peer IDs are rejected.
pub fn node_id_from_peer_id(pid: &PeerId) -> Result<NodeId, P2pError> {
    let mh = pid.as_ref();
    if mh.code() != MULTIHASH_IDENTITY_CODE {
        return Err(P2pError::other(format!(
            "extract pubkey from peer ID: unsupported multihash code {}",
            mh.code()
        )));
    }
    let pub_key = PublicKey::try_decode_protobuf(mh.digest())
        .map_err(|e| P2pError::other(format!("extract pubkey from peer ID: {e}")))?;
    let secp = pub_key
        .try_into_secp256k1()
        .map_err(|e| P2pError::other(format!("peer key is not secp256k1: {e}")))?;
    let uncompressed = secp.to_bytes_uncompressed();
    let mut id = [0u8; 64];
    id.copy_from_slice(&uncompressed[1..65]);
    Ok(NodeId(id))
}

#[cfg(test)]
mod tests {
    use rand::rngs::OsRng;

    use super::*;

    /// Ports of Go `identity_test.go`.
    #[test]
    fn identity_conversions_and_roundtrips() {
        let key1 = SigningKey::random(&mut OsRng);
        let key2 = SigningKey::random(&mut OsRng);

        let lp2p_kp = ecdsa_to_libp2p_keypair(&key1).unwrap();
        let secp_kp = lp2p_kp.clone().try_into_secp256k1().unwrap();
        assert_eq!(secp_kp.secret().to_bytes(), &key1.to_bytes()[..]);

        let pid1 = peer_id_from_ecdsa(&key1).unwrap();
        let pid1_again = peer_id_from_ecdsa(&key1).unwrap();
        let pid2 = peer_id_from_ecdsa(&key2).unwrap();
        assert_eq!(pid1, pid1_again);
        assert_ne!(pid1, pid2);

        let node1 = pubkey_to_node_id(key1.verifying_key());
        let expected_uncompressed = key1.verifying_key().to_encoded_point(false);
        assert_eq!(node1.0.as_slice(), &expected_uncompressed.as_bytes()[1..]);

        let recovered1 = node_id_from_peer_id(&pid1).unwrap();
        let recovered2 = node_id_from_peer_id(&pid2).unwrap();
        assert_eq!(recovered1, node1);
        assert_ne!(recovered1, recovered2);

        assert_eq!(peer_id_from_node_id(node1).unwrap(), pid1);

        // Non-secp256k1 Ed25519 peer ID must be rejected.
        let ed_pid = Keypair::generate_ed25519().public().to_peer_id();
        assert!(node_id_from_peer_id(&ed_pid).is_err());
    }
}
