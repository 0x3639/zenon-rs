//! Secp256k1 ECDSA <-> libp2p identity and `NodeId` conversions (`p2p/libp2p/identity.go`).

use k256::ecdsa::{SigningKey, VerifyingKey};

use crate::discover::{pubkey_id, NodeId};
use crate::modern::noise::{ModernIdentity, ModernPeerId, ModernPublicKey};
use crate::peer_error::P2pError;

/// Converts a secp256k1 ECDSA [`SigningKey`] into a P2P-A [`ModernIdentity`]
/// (`ECDSAToLibp2pPrivKey`).
#[must_use]
pub fn ecdsa_to_modern_identity(ecdsa_key: &SigningKey) -> ModernIdentity {
    ModernIdentity::Secp256k1(ecdsa_key.clone())
}

/// Derives the libp2p PeerId of a secp256k1 ECDSA [`SigningKey`] (`PeerIDFromECDSA`).
#[must_use]
pub fn peer_id_from_ecdsa(ecdsa_key: &SigningKey) -> ModernPeerId {
    peer_id_from_verifying_key(ecdsa_key.verifying_key())
}

/// Derives the libp2p PeerId of a secp256k1 [`VerifyingKey`] (compressed-key identity multihash).
#[must_use]
pub fn peer_id_from_verifying_key(vk: &VerifyingKey) -> ModernPeerId {
    let encoded = vk.to_encoded_point(true);
    let mut compressed = [0u8; 33];
    compressed.copy_from_slice(encoded.as_bytes());
    ModernPublicKey::Secp256k1(compressed).to_peer_id()
}

/// Converts a secp256k1 [`VerifyingKey`] into a 64-byte [`NodeId`] (`PubkeyToNodeID`).
#[must_use]
pub fn pubkey_to_node_id(pub_key: &VerifyingKey) -> NodeId {
    pubkey_id(pub_key)
}

/// Derives the libp2p PeerId of a 64-byte [`NodeId`] (validating the secp256k1 point).
pub fn peer_id_from_node_id(node_id: NodeId) -> Result<ModernPeerId, P2pError> {
    let vk = node_id
        .pubkey()
        .map_err(|e| P2pError::other(format!("invalid node ID: {e}")))?;
    Ok(peer_id_from_verifying_key(&vk))
}

/// Extracts the expected 64-byte [`NodeId`] from a PeerId (`nodeIDFromPeerID`).
///
/// Secp256k1 public keys encode to 37 protobuf bytes (`<= 42`), so libp2p embeds them inline
/// inside an identity multihash (`code == 0`). Non-secp256k1 or hashed peer IDs are rejected.
pub fn node_id_from_peer_id(pid: &ModernPeerId) -> Result<NodeId, P2pError> {
    pid.to_secp256k1_node_id()
        .map_err(|e| P2pError::other(format!("extract pubkey from peer ID: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::generate_key;

    /// Ports of Go `identity_test.go`.
    #[test]
    fn identity_conversions_and_roundtrips() {
        let key1 = generate_key();
        let key2 = generate_key();

        let ident = ecdsa_to_modern_identity(&key1);
        match &ident {
            ModernIdentity::Secp256k1(sk) => assert_eq!(sk.to_bytes(), key1.to_bytes()),
            ModernIdentity::Ed25519(_) => panic!("secp256k1 key mapped to Ed25519 identity"),
        }
        assert_eq!(ident.peer_id(), peer_id_from_ecdsa(&key1));

        let pid1 = peer_id_from_ecdsa(&key1);
        let pid1_again = peer_id_from_ecdsa(&key1);
        let pid2 = peer_id_from_ecdsa(&key2);
        assert_eq!(pid1, pid1_again);
        assert_ne!(pid1, pid2);
        // Canonical secp256k1 PeerId text form (`16Uiu2...`) and identity multihash layout.
        assert!(pid1.to_string().starts_with("16Uiu2"), "{pid1}");
        assert_eq!(&pid1.as_bytes()[..2], &[0x00, 37]);

        let node1 = pubkey_to_node_id(key1.verifying_key());
        let expected_uncompressed = key1.verifying_key().to_encoded_point(false);
        assert_eq!(node1.0.as_slice(), &expected_uncompressed.as_bytes()[1..]);

        let recovered1 = node_id_from_peer_id(&pid1).unwrap();
        let recovered2 = node_id_from_peer_id(&pid2).unwrap();
        assert_eq!(recovered1, node1);
        assert_ne!(recovered1, recovered2);

        assert_eq!(peer_id_from_node_id(node1).unwrap(), pid1);

        // Non-secp256k1 Ed25519 peer ID must be rejected.
        let ed_pid = ModernIdentity::generate_ed25519().unwrap().peer_id();
        assert!(node_id_from_peer_id(&ed_pid).is_err());
        // Invalid node IDs (not on the curve) are rejected.
        assert!(peer_id_from_node_id(NodeId([0x01; 64])).is_err());
    }
}
