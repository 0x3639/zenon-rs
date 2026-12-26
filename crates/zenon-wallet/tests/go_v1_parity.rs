//! Compares keyfiles and key derivation with what the real go-zenon-v1 answers
//! (`tools/go-v1-wallet/run.sh`).

use std::fs;

use serde::Deserialize;
use zenon_common::fs_lock::ScratchDir;
use zenon_common::go_fs::go_filepath_clean;
use zenon_common::types::Address;
use zenon_wallet::{parse_key_file, read_key_file, KeyStore};

#[derive(Deserialize)]
struct Fixture {
    mnemonic: String,
    keyfiles: Vec<KeyFileCase>,
    indexes: Vec<IndexCase>,
    locked_derive_error: String,
    locked_encrypt_error: String,
    find_address_error: String,
    writes: Vec<WriteCase>,
}

#[derive(Deserialize)]
struct KeyFileCase {
    name: String,
    password: String,
    keyfile: serde_json::Value,
    base_address: String,
    error: String,
}

#[derive(Deserialize)]
struct WriteCase {
    path: String,
    written: String,
}

#[derive(Deserialize)]
struct IndexCase {
    index: u32,
    address: String,
    error: String,
}

fn fixture() -> Fixture {
    serde_json::from_str(include_str!("fixtures/go_v1_wallet.json")).expect("fixture")
}

#[test]
fn keyfiles_open_like_go_v1() {
    let dir = ScratchDir::new("zenon-wallet-go-v1").expect("tempdir");
    let path = dir.path().join("keyfile");
    let mut differ = Vec::new();
    let cases = fixture().keyfiles;
    assert_eq!(cases.len(), 77);
    for case in cases {
        fs::write(&path, case.keyfile.to_string()).expect("write");
        // Reading only parses; go-zenon-v1 looks at the values when it decrypts.
        let got = match read_key_file(&path) {
            Ok(kf) => match kf.decrypt(&case.password) {
                Ok(ks) => ks.base_address.to_string(),
                Err(err) => err.to_string(),
            },
            Err(err) => format!("read: {err}"),
        };
        let want = if case.error.is_empty() {
            case.base_address
        } else {
            case.error
        };
        if got != want {
            differ.push(format!("{}: want {want:?}, got {got:?}", case.name));
        }
    }
    assert!(differ.is_empty(), "{}", differ.join("\n"));
}

#[test]
fn key_stores_derive_like_go_v1() {
    let fixture = fixture();
    let mut ks = KeyStore::from_mnemonic(&fixture.mnemonic).expect("keystore");
    for case in fixture.indexes {
        let got = match ks.derive_for_index_path(case.index) {
            Ok((_, kp)) => (kp.address.to_string(), String::new()),
            Err(err) => (String::new(), err.to_string()),
        };
        assert_eq!(got, (case.address, case.error), "index {}", case.index);
    }
    let err = ks.find_address(Address([1; 20])).unwrap_err();
    assert_eq!(err.to_string(), fixture.find_address_error);

    ks.zero();
    let err = ks.derive_for_index_path(0).unwrap_err();
    assert_eq!(err.to_string(), fixture.locked_derive_error);
    let err = ks.find_address(Address([1; 20])).unwrap_err();
    assert_eq!(err.to_string(), fixture.locked_derive_error);
    let err = ks.encrypt("devnet").unwrap_err();
    assert_eq!(err.to_string(), fixture.locked_encrypt_error);
}

#[test]
fn keyfiles_are_written_like_go_v1() {
    let fixture = fixture();
    let dir = ScratchDir::new("zenon-wallet-go-v1").expect("tempdir");
    let root = dir.path().to_string_lossy();
    let json = fixture.keyfiles[0].keyfile.to_string();
    let mut kf = parse_key_file(json.as_bytes(), "elsewhere").expect("parse");
    assert_eq!(fixture.writes.len(), 5);
    for case in fixture.writes {
        let path = format!("{root}/{}", case.path);
        kf.write(&path).expect("write");
        assert_eq!(kf.path, go_filepath_clean(&path));
        assert_eq!(
            fs::read_to_string(&kf.path).expect("read"),
            case.written.replace("%DIR%", &root),
            "{}",
            case.path
        );
    }
    let last = kf.path.clone();
    fs::remove_file(&last).expect("remove");
    kf.write("").expect("write to its own path");
    assert!(fs::exists(last).expect("stat"));
    kf.path.clear();
    assert_eq!(
        kf.write("").unwrap_err().to_string(),
        "wallet: empty keyfile path"
    );
}
