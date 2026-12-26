//! What go-zenon-v1's wallet refuses, and with which text (`testdata/vectors/wallet.json`).

use std::fs;
use std::path::PathBuf;

use serde::Deserialize;
use zenon_common::encoding::hex::decode_hex;
use zenon_common::fs_lock::ScratchDir;
use zenon_wallet::{derive_for_path, read_key_file, verify_signature};

#[derive(Deserialize)]
struct Vectors {
    mnemonic_wallets: Vec<MnemonicWallet>,
    invalid_path_cases: Vec<InvalidPath>,
    empty_seed_error: String,
    keyfile_negative_cases: Vec<KeyFileCase>,
}

#[derive(Deserialize)]
struct MnemonicWallet {
    seed_hex: String,
    derived_accounts: Vec<DerivedAccount>,
}

#[derive(Deserialize)]
struct DerivedAccount {
    public_key_hex: String,
    signatures: Vec<Signature>,
}

#[derive(Deserialize)]
struct Signature {
    message_hex: String,
    signature_hex: String,
    bad_pubkey_len_valid: bool,
    bad_pubkey_len_error: Option<String>,
}

#[derive(Deserialize)]
struct InvalidPath {
    name: String,
    path: String,
    error: String,
}

#[derive(Deserialize)]
struct KeyFileCase {
    name: String,
    stage: String,
    #[serde(default)]
    password: String,
    keyfile_json: String,
    expect_ok: bool,
    #[serde(default)]
    error: String,
}

fn load_vectors() -> Vectors {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/vectors/wallet.json");
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

/// Reading a keyfile only parses it; the header is checked when it is decrypted.
#[test]
fn keyfiles_are_refused_with_the_errors_of_go_zenon_v1() {
    let cases = load_vectors().keyfile_negative_cases;
    assert_eq!(cases.len(), 8);
    let dir = ScratchDir::new("zenon_wallet_errors").unwrap();

    let mut got = Vec::new();
    let mut want = Vec::new();
    for case in &cases {
        let path = dir.path().join(&case.name);
        fs::write(&path, &case.keyfile_json).unwrap();
        got.push(match read_key_file(&path) {
            Err(err) => (case.name.as_str(), "read", err.to_string()),
            Ok(key_file) => {
                let error = key_file.decrypt(&case.password).err();
                let text = error.map(|e| e.to_string()).unwrap_or_default();
                (case.name.as_str(), "decrypt", text)
            }
        });
        assert_eq!(case.expect_ok, case.error.is_empty(), "{}", case.name);
        want.push((case.name.as_str(), case.stage.as_str(), case.error.clone()));
    }
    assert_eq!(got, want);
}

#[test]
fn invalid_paths_have_the_errors_of_go_zenon_v1() {
    let vectors = load_vectors();
    assert_eq!(vectors.invalid_path_cases.len(), 5);
    let seed = decode_hex(&vectors.mnemonic_wallets[0].seed_hex).unwrap();

    let mut got = Vec::new();
    let mut want = Vec::new();
    for case in &vectors.invalid_path_cases {
        let error = derive_for_path(&case.path, &seed).err();
        let text = error.map(|e| e.to_string()).unwrap_or_default();
        got.push((case.name.as_str(), text));
        want.push((case.name.as_str(), case.error.clone()));
    }
    assert_eq!(got, want);
}

#[test]
fn an_empty_seed_derives_a_key() {
    assert_eq!(load_vectors().empty_seed_error, "");
    if let Err(err) = derive_for_path("m/44'/73404'/0'", &[]) {
        panic!("go-zenon-v1 derives a key, here: {err}");
    }
}

#[test]
fn a_public_key_of_another_length_makes_a_signature_invalid() {
    let vectors = load_vectors();
    let account = &vectors.mnemonic_wallets[0].derived_accounts[0];
    let signature = &account.signatures[0];
    assert!(!signature.bad_pubkey_len_valid && signature.bad_pubkey_len_error.is_none());

    let public_key = decode_hex(&account.public_key_hex).unwrap();
    let valid = verify_signature(
        &public_key[..31],
        &decode_hex(&signature.message_hex).unwrap(),
        &decode_hex(&signature.signature_hex).unwrap(),
    );
    match valid {
        Ok(valid) => assert!(!valid),
        Err(err) => panic!("go-zenon-v1 answers false, here: {err}"),
    }
}
