//! Differential parity integration tests against the deterministic Go-oracle golden vectors
//! in `testdata/vectors/wallet.json` (generated from `go-zenon/dev` commit
//! `175f30560fa7347880f0c98cabb1ad27ba849f06`).

use std::fs;
use std::path::PathBuf;

use serde::Deserialize;
use zenon_common::encoding::hex::{decode_hex as decode_hex_raw, encode_hex};
use zenon_common::fs_lock::ScratchDir;

use zenon_wallet::{
    derive_argon2id_key, derive_for_path, derive_with_index, entropy_from_mnemonic, is_valid_path,
    read_key_file, verify_signature, Config, KeyStore, Manager, ARGON2_KEY_LEN, ARGON2_MEMORY_KIB,
    ARGON2_THREADS, ARGON2_TIME, FIRST_HARDENED_INDEX, GCM_ADDITION_DATA,
    ZENON_ACCOUNT_PATH_FORMAT,
};

#[derive(Deserialize)]
struct WalletVectors {
    derivation_format: String,
    first_hardened_index: u32,
    mnemonic_wallets: Vec<MnemonicWalletVector>,
    custom_path_cases: Vec<CustomPathVector>,
    invalid_path_cases: Vec<InvalidPathCase>,
    empty_seed_error: String,
    mock_genesis_keypairs: Vec<MockKeyPairVector>,
    keyfiles: Vec<KeyFileVector>,
    keyfile_negative_cases: Vec<KeyFileNegativeVector>,
    short_salt_argon2_cases: Vec<ShortSaltArgon2Vector>,
}

#[derive(Deserialize)]
struct MnemonicWalletVector {
    name: String,
    entropy_hex: String,
    mnemonic: String,
    seed_hex: String,
    base_address: String,
    derived_accounts: Vec<DerivedAccountVector>,
}

#[derive(Deserialize)]
struct DerivedAccountVector {
    index: u32,
    path: String,
    private_key_hex: String,
    private_seed_hex: String,
    public_key_hex: String,
    address: String,
    address_bytes_hex: String,
    signatures: Vec<SignatureVector>,
}

#[derive(Deserialize)]
struct SignatureVector {
    name: String,
    message_hex: String,
    signature_hex: String,
    verify_valid: bool,
    tampered_sig_valid: bool,
    tampered_msg_valid: bool,
    bad_pubkey_len_error: Option<String>,
}

#[derive(Deserialize)]
struct CustomPathVector {
    name: String,
    seed_hex: String,
    path: String,
    public_key_hex: String,
    private_key_hex: String,
    address: String,
}

#[derive(Deserialize)]
struct InvalidPathCase {
    name: String,
    path: String,
    error: String,
}

#[derive(Deserialize)]
struct MockKeyPairVector {
    name: String,
    seed_hex: String,
    index: u32,
    public_key_hex: String,
    private_key_hex: String,
    address: String,
}

#[derive(Deserialize)]
struct Argon2Spec {
    algorithm: String,
    time: u32,
    memory_kib: u32,
    threads: u8,
    key_len: u32,
}

#[derive(Deserialize)]
struct KeyFileVector {
    name: String,
    password: String,
    salt_hex: String,
    derived_key_hex: String,
    nonce_hex: String,
    aad: String,
    argon2: Argon2Spec,
    timestamp: i64,
    plaintext_entropy_hex: String,
    ciphertext_hex: String,
    keyfile_json: String,
    expected_base_address: String,
    expected_mnemonic: String,
    expected_seed_hex: String,
}

#[derive(Deserialize)]
struct KeyFileNegativeVector {
    name: String,
    stage: String,
    #[serde(default)]
    password: String,
    keyfile_json: String,
    expect_ok: bool,
    #[serde(default)]
    error: String,
}

#[derive(Deserialize)]
struct ShortSaltArgon2Vector {
    name: String,
    password: String,
    salt_hex: String,
    salt_len: usize,
    argon2: Argon2Spec,
    derived_key_hex: String,
}

fn load_vectors() -> WalletVectors {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let path = manifest_dir.join("../../testdata/vectors/wallet.json");
    let raw = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("failed to parse {}: {e}", path.display()))
}

fn decode_hex(s: &str) -> Vec<u8> {
    decode_hex_raw(s).unwrap_or_else(|e| panic!("invalid hex {s:?}: {e}"))
}

#[test]
fn oracle_constants_and_mnemonic_wallets_parity() {
    let vectors = load_vectors();

    assert_eq!(vectors.derivation_format, ZENON_ACCOUNT_PATH_FORMAT);
    assert_eq!(vectors.first_hardened_index, FIRST_HARDENED_INDEX);
    assert_eq!(vectors.mnemonic_wallets.len(), 3);

    let mut total_accounts = 0usize;
    let mut total_signatures = 0usize;

    for mw in &vectors.mnemonic_wallets {
        let entropy = decode_hex(&mw.entropy_hex);
        let ks = KeyStore::from_entropy(entropy.clone())
            .unwrap_or_else(|e| panic!("wallet {}: from_entropy failed: {e}", mw.name));

        assert_eq!(ks.mnemonic, mw.mnemonic, "wallet {}: mnemonic", mw.name);
        assert_eq!(
            encode_hex(&ks.seed),
            mw.seed_hex,
            "wallet {}: seed",
            mw.name
        );
        assert_eq!(
            ks.base_address.to_string(),
            mw.base_address,
            "wallet {}: base_address",
            mw.name
        );

        // Mnemonic roundtrip -> identical entropy, seed, and base address.
        assert_eq!(
            entropy_from_mnemonic(&mw.mnemonic).expect("entropy_from_mnemonic"),
            entropy,
            "wallet {}: entropy roundtrip",
            mw.name
        );
        let ks_from_mnem = KeyStore::from_mnemonic(&mw.mnemonic)
            .unwrap_or_else(|e| panic!("wallet {}: from_mnemonic failed: {e}", mw.name));
        assert_eq!(ks_from_mnem.entropy, ks.entropy);
        assert_eq!(ks_from_mnem.seed, ks.seed);
        assert_eq!(ks_from_mnem.base_address, ks.base_address);

        for acct in &mw.derived_accounts {
            total_accounts += 1;

            let (path, kp) = ks
                .derive_for_index_path(acct.index)
                .unwrap_or_else(|e| panic!("wallet {} idx {}: {e}", mw.name, acct.index));
            assert_eq!(
                path, acct.path,
                "wallet {} idx {}: path",
                mw.name, acct.index
            );
            assert_eq!(
                encode_hex(kp.private_bytes()),
                acct.private_key_hex,
                "wallet {} idx {}: private_key",
                mw.name,
                acct.index
            );
            assert_eq!(
                encode_hex(kp.seed()),
                acct.private_seed_hex,
                "wallet {} idx {}: private_seed",
                mw.name,
                acct.index
            );
            assert_eq!(
                encode_hex(kp.public_bytes()),
                acct.public_key_hex,
                "wallet {} idx {}: public_key",
                mw.name,
                acct.index
            );
            assert_eq!(
                kp.address.to_string(),
                acct.address,
                "wallet {} idx {}: address",
                mw.name,
                acct.index
            );
            assert_eq!(
                encode_hex(kp.address.bytes()),
                acct.address_bytes_hex,
                "wallet {} idx {}: address_bytes",
                mw.name,
                acct.index
            );

            // Cross-check derive_for_index, derive_with_index, and find_address.
            assert_eq!(
                ks.derive_for_index(acct.index).expect("derive_for_index"),
                kp
            );
            assert_eq!(
                derive_with_index(acct.index, &ks.seed).expect("derive_with_index"),
                kp
            );
            let (found_kp, found_idx) = ks.find_address(kp.address).unwrap_or_else(|e| {
                panic!("wallet {} idx {}: find_address: {e}", mw.name, acct.index)
            });
            assert_eq!(found_idx, acct.index);
            assert_eq!(found_kp, kp);

            for sv in &acct.signatures {
                total_signatures += 1;
                let msg = decode_hex(&sv.message_hex);
                let sig = kp.sign(&msg);
                assert_eq!(
                    encode_hex(&sig),
                    sv.signature_hex,
                    "wallet {} idx {} sig {}: signature bytes",
                    mw.name,
                    acct.index,
                    sv.name
                );

                // Signer callback parity.
                let (signer_sig, signer_addr, signer_pub) = kp.signer(&msg).expect("signer");
                assert_eq!(signer_sig.as_slice(), &sig[..]);
                assert_eq!(signer_addr, kp.address);
                assert_eq!(signer_pub.as_slice(), kp.public_bytes());

                // Valid verification.
                let ok = verify_signature(&kp.public, &msg, &sig).expect("verify_signature");
                assert_eq!(ok, sv.verify_valid);
                assert_eq!(kp.verify(&msg, &sig), sv.verify_valid);

                // Tampered signature.
                let mut tampered_sig = sig;
                tampered_sig[0] ^= 0x01;
                let t_sig_ok =
                    verify_signature(&kp.public, &msg, &tampered_sig).expect("tampered sig verify");
                assert_eq!(t_sig_ok, sv.tampered_sig_valid);

                // Tampered message.
                let mut tampered_msg = msg.clone();
                tampered_msg.push(0x00);
                let t_msg_ok =
                    verify_signature(&kp.public, &tampered_msg, &sig).expect("tampered msg verify");
                assert_eq!(t_msg_ok, sv.tampered_msg_valid);

                // Bad public key length (31 bytes).
                let bad_pub_err = verify_signature(&kp.public[..31], &msg, &sig)
                    .expect_err("31-byte pubkey must fail");
                assert_eq!(
                    Some(bad_pub_err.to_string()),
                    sv.bad_pubkey_len_error,
                    "wallet {} idx {} sig {}: bad_pubkey_len_error",
                    mw.name,
                    acct.index,
                    sv.name
                );
            }
        }
    }

    assert_eq!(total_accounts, 18);
    assert_eq!(total_signatures, 36);
}

#[test]
fn oracle_custom_and_invalid_paths_and_empty_seed_parity() {
    let vectors = load_vectors();

    assert_eq!(vectors.custom_path_cases.len(), 3);
    for cp in &vectors.custom_path_cases {
        let seed = decode_hex(&cp.seed_hex);
        let kp = derive_for_path(&cp.path, &seed)
            .unwrap_or_else(|e| panic!("custom path {}: {e}", cp.name));
        assert_eq!(
            encode_hex(kp.public_bytes()),
            cp.public_key_hex,
            "custom path {}: public_key",
            cp.name
        );
        assert_eq!(
            encode_hex(kp.private_bytes()),
            cp.private_key_hex,
            "custom path {}: private_key",
            cp.name
        );
        assert_eq!(
            kp.address.to_string(),
            cp.address,
            "custom path {}: address",
            cp.name
        );
    }

    let seed = decode_hex(&vectors.mnemonic_wallets[1].seed_hex);
    assert_eq!(vectors.invalid_path_cases.len(), 5);
    for ip in &vectors.invalid_path_cases {
        assert!(
            !is_valid_path(&ip.path),
            "invalid path {}: is_valid_path",
            ip.name
        );
        let err = derive_for_path(&ip.path, &seed)
            .expect_err(&format!("invalid path {} must fail", ip.name));
        assert_eq!(err.to_string(), ip.error, "invalid path {}: error", ip.name);
    }

    let empty_err = derive_with_index(0, &[]).expect_err("empty seed must fail");
    assert_eq!(empty_err.to_string(), vectors.empty_seed_error);
}

#[test]
fn oracle_mock_genesis_keypairs_parity() {
    let vectors = load_vectors();

    assert_eq!(vectors.mock_genesis_keypairs.len(), 11);
    for ms in &vectors.mock_genesis_keypairs {
        let seed = decode_hex(&ms.seed_hex);
        let kp = derive_with_index(ms.index, &seed)
            .unwrap_or_else(|e| panic!("mock genesis {}: {e}", ms.name));
        assert_eq!(
            encode_hex(kp.public_bytes()),
            ms.public_key_hex,
            "mock {}: public_key",
            ms.name
        );
        assert_eq!(
            encode_hex(kp.private_bytes()),
            ms.private_key_hex,
            "mock {}: private_key",
            ms.name
        );
        assert_eq!(
            kp.address.to_string(),
            ms.address,
            "mock {}: address",
            ms.name
        );
    }
}

#[test]
fn oracle_deterministic_keyfile_roundtrip_parity() {
    let vectors = load_vectors();
    let dir = ScratchDir::new("zenon_wallet_oracle").expect("tempdir");

    assert_eq!(vectors.keyfiles.len(), 2);
    for (i, spec) in vectors.keyfiles.iter().enumerate() {
        // Verify Argon2id & AAD spec constants.
        assert_eq!(spec.argon2.algorithm, "argon2id");
        assert_eq!(spec.argon2.time, ARGON2_TIME);
        assert_eq!(spec.argon2.memory_kib, ARGON2_MEMORY_KIB);
        assert_eq!(u32::from(spec.argon2.threads), ARGON2_THREADS);
        assert_eq!(spec.argon2.key_len as usize, ARGON2_KEY_LEN);
        assert_eq!(spec.aad.as_bytes(), GCM_ADDITION_DATA);

        // Verify exact Argon2id derived key bytes.
        let salt = decode_hex(&spec.salt_hex);
        let nonce = decode_hex(&spec.nonce_hex);
        let derived = derive_argon2id_key(spec.password.as_bytes(), &salt)
            .unwrap_or_else(|e| panic!("keyfile {}: argon2 failed: {e}", spec.name));
        assert_eq!(
            encode_hex(&derived),
            spec.derived_key_hex,
            "keyfile {}: derived_key_hex",
            spec.name
        );

        // Write Go-generated JSON to disk, read with read_key_file, and decrypt.
        let path = dir.path().join(format!("kf-{i}.json"));
        fs::write(&path, &spec.keyfile_json).expect("write golden keyfile");
        let kf = read_key_file(&path)
            .unwrap_or_else(|e| panic!("keyfile {}: read_key_file failed: {e}", spec.name));
        assert_eq!(kf.path, path.to_string_lossy());
        assert_eq!(kf.base_address.to_string(), spec.expected_base_address);
        assert_eq!(encode_hex(&kf.crypto.cipher_data), spec.ciphertext_hex);
        assert_eq!(encode_hex(&kf.crypto.aes_nonce), spec.nonce_hex);
        assert_eq!(encode_hex(&kf.crypto.argon2_params.salt), spec.salt_hex);
        assert_eq!(kf.timestamp, spec.timestamp);

        let ks = kf
            .decrypt(&spec.password)
            .unwrap_or_else(|e| panic!("keyfile {}: decrypt failed: {e}", spec.name));
        assert_eq!(encode_hex(&ks.entropy), spec.plaintext_entropy_hex);
        assert_eq!(ks.mnemonic, spec.expected_mnemonic);
        assert_eq!(encode_hex(&ks.seed), spec.expected_seed_hex);
        assert_eq!(ks.base_address.to_string(), spec.expected_base_address);

        // Re-encrypt deterministically with identical salt/nonce/timestamp and compare JSON byte-for-byte!
        let det_kf = ks
            .encrypt_with_params(&spec.password, &salt, &nonce, spec.timestamp)
            .unwrap_or_else(|e| panic!("keyfile {}: encrypt_with_params failed: {e}", spec.name));
        assert_eq!(encode_hex(&det_kf.crypto.cipher_data), spec.ciphertext_hex);
        assert_eq!(
            det_kf.to_json_pretty().expect("to_json_pretty"),
            spec.keyfile_json,
            "keyfile {}: serialized JSON mismatch",
            spec.name
        );

        // Live random encrypt -> atomic write -> read_key_file -> decrypt roundtrip.
        let mut live_kf = ks.encrypt(&spec.password).expect("live encrypt");
        let live_path = dir.path().join(format!("kf-live-{i}.json"));
        live_kf.path = live_path.to_string_lossy().into_owned();
        live_kf.write().expect("live write");
        let read_live = read_key_file(&live_path).expect("read live");
        let dec_live = read_live.decrypt(&spec.password).expect("decrypt live");
        assert_eq!(dec_live.entropy, ks.entropy);
        assert_eq!(dec_live.mnemonic, ks.mnemonic);
        assert_eq!(dec_live.seed, ks.seed);
        assert_eq!(dec_live.base_address, ks.base_address);

        // Manager end-to-end load & unlock against Go-generated JSON file.
        let mgr_dir = ScratchDir::new("zenon_wallet_oracle").expect("mgr dir");
        let mgr_kf_path = mgr_dir.path().join("golden");
        fs::write(&mgr_kf_path, &spec.keyfile_json).expect("write golden in mgr dir");
        let mut mgr = Manager::new(Config::new(mgr_dir.path().to_string_lossy()));
        mgr.start().expect("mgr start");
        mgr.unlock("golden", &spec.password).expect("mgr unlock");
        assert!(mgr.is_unlocked("golden").expect("is_unlocked"));
        let unlocked = mgr.get_key_store("golden").expect("get_key_store");
        assert_eq!(unlocked.base_address, ks.base_address);
        mgr.lock("golden");
        assert!(!mgr.is_unlocked("golden").expect("locked"));
        mgr.stop();
    }
}

#[test]
fn oracle_keyfile_negative_and_edge_cases_parity() {
    let vectors = load_vectors();
    let dir = ScratchDir::new("zenon_wallet_oracle").expect("tempdir");

    assert_eq!(vectors.keyfile_negative_cases.len(), 8);
    for (i, nc) in vectors.keyfile_negative_cases.iter().enumerate() {
        let path = dir.path().join(format!("neg-{i}.json"));
        fs::write(&path, &nc.keyfile_json).expect("write negative keyfile");

        match nc.stage.as_str() {
            "read" => {
                assert!(
                    !nc.expect_ok,
                    "negative case {}: expected read error",
                    nc.name
                );
                let err = read_key_file(&path)
                    .expect_err(&format!("case {}: read_key_file must fail", nc.name));
                assert_eq!(
                    err.to_string(),
                    nc.error,
                    "case {}: read error message",
                    nc.name
                );
            }
            "decrypt" => {
                let kf = read_key_file(&path).unwrap_or_else(|e| {
                    panic!(
                        "case {}: read_key_file should pass before decrypt: {e}",
                        nc.name
                    )
                });
                let res = kf.decrypt(&nc.password);
                if nc.expect_ok {
                    let ks = res.unwrap_or_else(|e| {
                        panic!("case {}: decrypt expected OK, got {e}", nc.name)
                    });
                    assert_eq!(
                        ks.base_address.to_string(),
                        vectors.mnemonic_wallets[0].base_address,
                        "case {}: derived base_address",
                        nc.name
                    );
                } else {
                    let err = res.expect_err(&format!("case {}: decrypt must fail", nc.name));
                    assert_eq!(
                        err.to_string(),
                        nc.error,
                        "case {}: decrypt error message",
                        nc.name
                    );
                }
            }
            other => panic!("unexpected stage {other:?} in case {}", nc.name),
        }
    }
}

#[test]
fn oracle_short_salt_argon2_parity() {
    let vectors = load_vectors();
    let dir = ScratchDir::new("zenon_wallet_oracle").expect("tempdir");

    assert_eq!(vectors.short_salt_argon2_cases.len(), 5);
    let base_entropy = decode_hex(&vectors.mnemonic_wallets[0].entropy_hex);
    let ks = KeyStore::from_entropy(base_entropy).expect("wallet 0 keystore");
    let nonce = [
        0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c,
    ];

    for (i, tc) in vectors.short_salt_argon2_cases.iter().enumerate() {
        assert_eq!(tc.argon2.algorithm, "argon2id", "case {}", tc.name);
        assert_eq!(tc.argon2.time, ARGON2_TIME, "case {}", tc.name);
        assert_eq!(tc.argon2.memory_kib, ARGON2_MEMORY_KIB, "case {}", tc.name);
        assert_eq!(
            u32::from(tc.argon2.threads),
            ARGON2_THREADS,
            "case {}",
            tc.name
        );
        assert_eq!(
            tc.argon2.key_len as usize, ARGON2_KEY_LEN,
            "case {}",
            tc.name
        );

        let salt = decode_hex(&tc.salt_hex);
        assert_eq!(salt.len(), tc.salt_len, "case {}: salt_len", tc.name);

        let derived = derive_argon2id_key(tc.password.as_bytes(), &salt)
            .unwrap_or_else(|e| panic!("case {}: derive_argon2id_key failed: {e}", tc.name));
        assert_eq!(
            encode_hex(&derived),
            tc.derived_key_hex,
            "case {}: derived_key_hex mismatch",
            tc.name
        );

        // End-to-end KeyFile encrypt -> write -> read_key_file -> decrypt roundtrip with short salt.
        let mut kf = ks
            .encrypt_with_params(&tc.password, &salt, &nonce, 1_700_000_000 + i as i64)
            .unwrap_or_else(|e| panic!("case {}: encrypt_with_params failed: {e}", tc.name));
        let path = dir.path().join(format!("short-salt-{i}.json"));
        kf.path = path.to_string_lossy().into_owned();
        kf.write().expect("write short-salt keyfile");

        let read_back = read_key_file(&path)
            .unwrap_or_else(|e| panic!("case {}: read_key_file failed: {e}", tc.name));
        assert_eq!(read_back.crypto.argon2_params.salt, salt);
        let decrypted = read_back
            .decrypt(&tc.password)
            .unwrap_or_else(|e| panic!("case {}: decrypt failed: {e}", tc.name));
        assert_eq!(decrypted.entropy, ks.entropy);
        assert_eq!(decrypted.base_address, ks.base_address);
        assert!(read_back.decrypt("definitely-wrong-password").is_err());
    }
}
