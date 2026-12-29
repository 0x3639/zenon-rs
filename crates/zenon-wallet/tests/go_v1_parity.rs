//! Compares keyfiles and key derivation with what the real go-zenon-v1 answers
//! (`tools/go-v1-wallet/run.sh`).

use std::fs;

use serde::Deserialize;
use zenon_common::encoding::hex::{decode_hex, encode_hex};
use zenon_common::fs_lock::ScratchDir;
use zenon_common::go_fs::go_filepath_clean;
use zenon_common::types::Address;
use zenon_wallet::{
    derive_for_path, entropy_from_mnemonic, is_valid_path, new_mnemonic, parse_key_file,
    read_key_file, verify_signature, KeyPair, KeyStore, WalletError,
};

#[derive(Deserialize)]
struct Fixture {
    mnemonic: String,
    keyfiles: Vec<KeyFileCase>,
    indexes: Vec<IndexCase>,
    locked_derive_error: String,
    locked_encrypt_error: String,
    find_address_error: String,
    paths: Vec<PathCase>,
    entropies: Vec<EntropyCase>,
    mnemonics: Vec<MnemonicCase>,
    verifies: Vec<VerifyCase>,
    private_length_error: String,
    writes: Vec<WriteCase>,
    #[cfg(unix)]
    write_errors: Vec<WriteErrorCase>,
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

#[cfg(unix)]
#[derive(Deserialize)]
struct WriteErrorCase {
    path: String,
    error: String,
}

#[derive(Deserialize)]
struct IndexCase {
    index: u32,
    address: String,
    error: String,
}

#[derive(Deserialize)]
struct PathCase {
    path: String,
    seed: String,
    private: String,
    public: String,
    error: String,
}

#[derive(Deserialize)]
struct EntropyCase {
    entropy: String,
    mnemonic: String,
    error: String,
}

#[derive(Deserialize)]
struct MnemonicCase {
    mnemonic: String,
    entropy: String,
    error: String,
}

#[derive(Deserialize)]
struct VerifyCase {
    public: String,
    signature: String,
    valid: bool,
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
    assert_eq!(cases.len(), 79);
    for case in cases {
        fs::write(&path, case.keyfile.to_string()).expect("write");
        // Reading only parses; go-zenon-v1 looks at the values when it decrypts.
        let got = match read_key_file(path.to_str().unwrap()) {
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

/// The value, or the text of the error.
fn answer<T>(result: Result<T, WalletError>, show: impl Fn(T) -> String) -> (String, String) {
    match result {
        Ok(value) => (show(value), String::new()),
        Err(err) => (String::new(), err.to_string()),
    }
}

#[test]
fn paths_derive_like_go_v1() {
    let cases = fixture().paths;
    assert_eq!(cases.len(), 76);
    let mut differ = Vec::new();
    for case in cases {
        let seed = decode_hex(&case.seed).expect("seed");
        let got = answer(derive_for_path(&case.path, &seed), |kp| {
            encode_hex(kp.private_bytes()) + &encode_hex(&kp.public)
        });
        let valid = is_valid_path(&case.path);
        if got != (case.private + &case.public, case.error.clone())
            || valid != case.error.is_empty()
        {
            differ.push(format!("{:?}: {:?}, got {got:?}", case.path, case.error));
        }
    }
    assert!(differ.is_empty(), "{}", differ.join("\n"));
}

#[test]
fn mnemonics_are_read_and_written_like_go_v1() {
    let fixture = fixture();
    assert_eq!((fixture.entropies.len(), fixture.mnemonics.len()), (12, 27));
    for case in fixture.entropies {
        let entropy = decode_hex(&case.entropy).expect("entropy");
        let got = answer(new_mnemonic(&entropy), |words| words);
        assert_eq!(got, (case.mnemonic, case.error), "{}", case.entropy);
    }
    for case in fixture.mnemonics {
        let got = answer(entropy_from_mnemonic(&case.mnemonic), |e| encode_hex(&e));
        assert_eq!(got, (case.entropy, case.error), "{:?}", case.mnemonic);
    }
}

#[test]
fn keys_and_signatures_of_another_length_are_refused_like_in_go_v1() {
    let fixture = fixture();
    assert_eq!(fixture.verifies.len(), 9);
    for case in fixture.verifies {
        let public = decode_hex(&case.public).expect("key");
        let signature = decode_hex(&case.signature).expect("signature");
        let valid = verify_signature(&public, b"zenon", &signature).expect("an answer");
        assert_eq!(valid, case.valid, "{} {}", public.len(), signature.len());
    }
    let err = KeyPair::from_private_bytes(&[0; 32]).unwrap_err();
    assert_eq!(err.to_string(), fixture.private_length_error);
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
        // Go wrote these on Unix; elsewhere only the separators differ.
        let written: serde_json::Value = serde_json::from_str(&case.written).expect("json");
        let written_path = written["Path"].as_str().expect("path").to_owned();
        let clean = go_filepath_clean(&written_path.replace("%DIR%", &root));
        assert_eq!(kf.path, clean);
        let quoted = |path| serde_json::Value::String(path).to_string();
        assert_eq!(
            fs::read_to_string(&kf.path).expect("read"),
            case.written.replace(&quoted(written_path), &quoted(clean)),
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

/// The error names the step and the files as Go does, and no temporary file is left behind.
#[cfg(unix)]
#[test]
fn failed_keyfile_writes_report_what_go_v1_reports() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = fixture();
    let dir = ScratchDir::new("zenon-wallet-go-v1").expect("tempdir");
    let root = dir.path().to_string_lossy();
    // As prepared by `tools/go-v1-wallet/main.go`.
    fs::create_dir(dir.path().join("dir")).expect("mkdir");
    fs::write(dir.path().join("file"), "").expect("write");
    let read_only = dir.path().join("read-only");
    fs::create_dir(&read_only).expect("mkdir");
    fs::set_permissions(&read_only, fs::Permissions::from_mode(0o500)).expect("chmod");
    // Permissions do not stop the superuser.
    let superuser = fs::create_dir(read_only.join("probe")).is_ok();

    let json = fixture.keyfiles[0].keyfile.to_string();
    assert_eq!(fixture.write_errors.len(), 8);
    for case in fixture.write_errors {
        if superuser && case.path.starts_with("read-only") {
            continue;
        }
        let mut kf = parse_key_file(json.as_bytes(), "before").expect("parse");
        let err = kf.write(&format!("{root}/{}", case.path)).unwrap_err();
        let mut text = err.to_string().replace(&*root, "%DIR%");
        if let Some((start, rest)) = text.split_once(".keyfile-") {
            let (number, end) = rest.split_once(".tmp").expect("temporary name");
            number.parse::<u32>().expect("a number like Go's");
            text = format!("{start}.keyfile-%N%.tmp{end}");
        }
        assert_eq!(text, case.error, "{}", case.path);
        assert_eq!(kf.path, "before");
    }
    let mut left: Vec<_> = fs::read_dir(dir.path())
        .expect("list")
        .map(|entry| entry.expect("entry").file_name())
        .collect();
    left.sort();
    assert_eq!(left, ["dir", "file", "read-only"]);
}
