//! 1:1 port of all Go unit tests in `wallet/*_test.go`:
//! - `keystore_test.go`
//! - `keyfile_shape_test.go`
//! - `keyfile_write_test.go`
//! - `manager_test.go`
//! - `path_override_test.go`
//!
//! Includes additional edge-case tests for BIP-39, SLIP-0010, and zeroization.

use std::collections::HashSet;
use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use serde_json::Value;
use zenon_common::crypto::hash_sha256_bytes;
use zenon_common::encoding::hex::{decode_hex, encode_hex};
use zenon_common::fs_lock::ScratchDir;
use zenon_common::types::ZERO_ADDRESS;
use zenon_testkit::{check_prop_with, prop_assert, prop_assert_eq, prop_assert_ne, PropConfig};

use crate::bip39::{
    canonical_mnemonic_to_seed, entropy_to_mnemonic, is_valid_mnemonic, mnemonic_to_entropy,
    mnemonic_to_seed, parse_mnemonic, wordlist, Entropy, Mnemonic, Seed,
};
use crate::crypto::{
    aes_gcm_decrypt, aes_gcm_encrypt_with_nonce, get_entropy_csprng, verify_signature,
    GCM_ADDITION_DATA, GCM_NONCE_SIZE,
};
use crate::derivation::{
    derive_for_path, derive_with_index, format_account_path, is_valid_path, parse_account_path,
    FIRST_HARDENED_INDEX,
};
use crate::errors::WalletError;
use crate::keyfile::{dir_sync_unsupported, key_file_dir, parse_key_file, read_key_file, KeyFile};
use crate::keypair::KeyPair;
use crate::keystore::{
    entropy_from_mnemonic, is_mnemonic_valid, new_entropy, new_mnemonic, seed_from_mnemonic,
    KeyStore,
};
use crate::manager::Manager;
use crate::password::{derive_argon2id_key, PasswordHash};

const TEST_MNEMONIC: &str = "route become dream access impulse price inform obtain engage ski believe awful absent pig thing vibrant possible exotic flee pepper marble rural fire fancy";
const TEST_PASSWORD: &str = "secret";
const MALFORMED_NONCE_LENGTHS: [usize; 4] = [0, 11, 13, 64];

/// Go `aesGCMEncrypt`: seals under a fresh 12-byte CSPRNG nonce, returning `(ciphertext, nonce)`.
fn aes_gcm_encrypt(key: &[u8], in_text: &[u8]) -> Result<(Vec<u8>, Vec<u8>), WalletError> {
    let nonce = get_entropy_csprng(GCM_NONCE_SIZE);
    Ok((aes_gcm_encrypt_with_nonce(key, in_text, &nonce)?, nonce))
}

fn test_key_store() -> KeyStore {
    let entropy = entropy_from_mnemonic(TEST_MNEMONIC).expect("valid test mnemonic");
    KeyStore::from_entropy(entropy).expect("valid test keystore")
}

fn other_key_store() -> KeyStore {
    KeyStore::from_entropy(vec![7u8; 32]).expect("valid other keystore")
}

fn encrypted_key_file(ks: &KeyStore, path: &str) -> KeyFile {
    let mut kf = ks.encrypt(TEST_PASSWORD).expect("encrypt");
    kf.path = path.to_string();
    kf
}

fn scratch_dir() -> ScratchDir {
    ScratchDir::new("zenon_wallet_test").expect("scratch dir")
}

fn require_private_key_file(path: &Path) {
    let meta = fs::symlink_metadata(path).expect("lstat keyfile");
    assert!(
        meta.file_type().is_file(),
        "{} is not a regular file after write",
        path.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perm = meta.permissions().mode() & 0o777;
        assert_eq!(
            perm,
            0o600,
            "{} has mode {perm:#o} after write, want 0600",
            path.display()
        );
    }
    read_key_file(path).expect("read_key_file after write");
}

fn require_only_entry(dir: &Path, name: &str) {
    let entries: Vec<String> = fs::read_dir(dir)
        .expect("read_dir")
        .map(|e| {
            e.expect("dir entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(
        entries,
        vec![name.to_string()],
        "directory {} holds {:?} after write, want only {}",
        dir.display(),
        entries,
        name
    );
}

#[cfg(unix)]
fn is_root_user() -> bool {
    // Probe whether mode 0o500 actually prevents writing in a fresh temp dir (matches Go tests
    // without requiring libc/unsafe).
    let probe_dir = scratch_dir();
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(probe_dir.path(), fs::Permissions::from_mode(0o500));
    let can_write = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(probe_dir.path().join("probe"))
        .is_ok();
    let _ = fs::set_permissions(probe_dir.path(), fs::Permissions::from_mode(0o700));
    can_write
}

// ============================================================================
// Port of wallet/keystore_test.go
// ============================================================================

#[test]
fn test_derive_for_full_path_returns_path() {
    let ks = test_key_store();
    let ipath = "m/44'/73404'/0'";
    let (path, key) = ks.derive_for_full_path(ipath).expect("derive");
    assert_eq!(path, ipath);
    assert_eq!(key.address, ks.base_address);
}

#[test]
fn test_find_address() {
    let ks = test_key_store();
    let (_, kp) = ks.derive_for_index_path(2).expect("derive index 2");
    let (found, index) = ks.find_address(kp.address).expect("find address");
    assert_eq!(index, 2);
    assert_eq!(found.address, kp.address);

    // Address from another keystore is not found within 0..128.
    let other = other_key_store();
    let err = ks.find_address(other.base_address).unwrap_err();
    assert!(matches!(err, WalletError::AddressNotFound));
    assert_eq!(
        err.to_string(),
        "the provided address could not be derived from the key store"
    );
}

#[test]
fn test_zero_wipes_secret_bytes() {
    let mut ks = test_key_store();
    assert!(!ks.entropy.is_empty());
    assert!(!ks.seed.is_empty());
    assert!(!ks.mnemonic.is_empty());
    assert_ne!(ks.base_address, ZERO_ADDRESS);

    ks.zero();

    assert!(ks.entropy.is_empty());
    assert!(ks.seed.is_empty());
    assert!(ks.mnemonic.is_empty());
    assert_eq!(ks.base_address, ZERO_ADDRESS);
}

#[test]
fn test_zeroed_key_store_cannot_derive() {
    let mut ks = test_key_store();
    let base = ks.base_address;
    ks.zero();

    assert!(matches!(
        ks.derive_for_index_path(0),
        Err(WalletError::InvalidSeed)
    ));
    assert!(matches!(
        ks.find_address(base),
        Err(WalletError::InvalidSeed)
    ));
    assert!(matches!(
        derive_for_path("m/44'/73404'/0'", &[]),
        Err(WalletError::InvalidSeed)
    ));
}

// ============================================================================
// Port of wallet/keyfile_shape_test.go
// ============================================================================

#[test]
fn test_aes_gcm_decrypt_malformed_nonce_is_an_error() {
    let key = vec![0x11u8; 32];
    let (cipher_text, nonce) = aes_gcm_encrypt(&key, b"plain").expect("encrypt");
    let out = aes_gcm_decrypt(&key, &cipher_text, &nonce).expect("decrypt");
    assert_eq!(out, b"plain");

    for n in MALFORMED_NONCE_LENGTHS {
        let err = aes_gcm_decrypt(&key, &cipher_text, &vec![0u8; n]).unwrap_err();
        assert!(
            matches!(err, WalletError::KeyFileInvalidNonce),
            "aes_gcm_decrypt with {n}-byte nonce: got {err:?}, want KeyFileInvalidNonce"
        );
    }
}

#[test]
fn test_key_file_decrypt_malformed_nonce_is_an_error() {
    let ks = test_key_store();
    let kf = ks.encrypt(TEST_PASSWORD).expect("encrypt");

    for n in MALFORMED_NONCE_LENGTHS {
        let mut bad = kf.clone();
        bad.crypto.aes_nonce = vec![0u8; n];

        // Nonce length check MUST execute before Argon2id (which costs tens of ms & 64 MiB).
        let start = Instant::now();
        let err = bad.decrypt(TEST_PASSWORD).unwrap_err();
        let elapsed = start.elapsed();

        assert!(
            matches!(err, WalletError::KeyFileInvalidNonce),
            "decrypt with {n}-byte nonce: got {err:?}"
        );
        assert!(
            elapsed.as_millis() < 20,
            "decrypt with {n}-byte nonce took {elapsed:?}; Argon2id ran before nonce check"
        );
    }

    // Normal outcomes remain unchanged.
    assert!(matches!(
        kf.decrypt("not the password"),
        Err(WalletError::WrongPassword)
    ));
    let got = kf.decrypt(TEST_PASSWORD).expect("valid decrypt");
    assert_eq!(got.base_address, ks.base_address);
}

#[test]
fn test_read_key_file_malformed_nonce_is_an_error() {
    let ks = test_key_store();
    let kf = ks.encrypt(TEST_PASSWORD).expect("encrypt");
    let dir = scratch_dir();

    let mut good = kf.clone();
    good.path = dir.path().join("good").to_string_lossy().into_owned();
    good.write().expect("write good");
    read_key_file(&good.path).expect("read good keyfile");

    for n in MALFORMED_NONCE_LENGTHS {
        let mut bad = kf.clone();
        bad.crypto.aes_nonce = vec![0u8; n];
        let data = serde_json::to_vec(&bad).expect("marshal bad");
        let bad_path = dir.path().join("bad");
        fs::write(&bad_path, data).expect("write bad");
        let err = read_key_file(&bad_path).unwrap_err();
        assert!(
            matches!(err, WalletError::KeyFileInvalidNonce),
            "read_key_file with {n}-byte nonce: got {err:?}"
        );
    }

    // A file with no `nonce` field at all decodes to an empty nonce -> KeyFileInvalidNonce.
    let mut raw: Value = serde_json::to_value(&kf).expect("to_value");
    raw["crypto"]
        .as_object_mut()
        .expect("crypto object")
        .remove("nonce");
    let no_nonce_path = dir.path().join("no-nonce");
    fs::write(&no_nonce_path, serde_json::to_vec(&raw).expect("marshal")).expect("write");
    let err = read_key_file(&no_nonce_path).unwrap_err();
    assert!(matches!(err, WalletError::KeyFileInvalidNonce));
}

#[test]
fn test_encrypt_refuses_a_key_store_without_entropy() {
    let mut ks = test_key_store();
    ks.zero();
    assert!(matches!(
        ks.encrypt(TEST_PASSWORD),
        Err(WalletError::KeyStoreNoEntropy)
    ));

    for bad_entropy in [vec![], vec![1, 2, 3], vec![0u8; 15], vec![0u8; 33]] {
        let empty = KeyStore {
            entropy: bad_entropy,
            seed: Vec::new(),
            mnemonic: String::new(),
            base_address: ZERO_ADDRESS,
        };
        assert!(matches!(
            empty.encrypt(TEST_PASSWORD),
            Err(WalletError::KeyStoreNoEntropy)
        ));
    }

    // Smallest (16B / 128-bit) and largest (32B / 256-bit) valid BIP-39 entropies roundtrip.
    for size in [16usize, 32usize] {
        let entropy = vec![0x5au8; size];
        let valid = KeyStore::from_entropy(entropy.clone()).expect("from_entropy");
        let kf = valid.encrypt(TEST_PASSWORD).expect("encrypt");
        let back = kf.decrypt(TEST_PASSWORD).expect("decrypt");
        assert_eq!(back.entropy, entropy);
        assert!(new_mnemonic(&back.entropy).is_ok());
    }
}

// ============================================================================
// Port of wallet/keyfile_write_test.go
// ============================================================================

#[test]
fn test_key_file_write_creates_a_private_file() {
    let dir = scratch_dir();
    let path = dir.path().join("wallet");
    encrypted_key_file(&test_key_store(), &path.to_string_lossy())
        .write()
        .expect("write");
    require_private_key_file(&path);
    require_only_entry(dir.path(), "wallet");
}

#[cfg(unix)]
#[test]
fn test_key_file_write_tightens_an_existing_file() {
    use std::os::unix::fs::PermissionsExt;

    let dir = scratch_dir();
    let path = dir.path().join("wallet");
    fs::write(&path, b"old").expect("write old");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("chmod 0644");

    encrypted_key_file(&test_key_store(), &path.to_string_lossy())
        .write()
        .expect("write");
    require_private_key_file(&path);
    require_only_entry(dir.path(), "wallet");
}

#[cfg(unix)]
#[test]
fn test_key_file_write_replaces_a_symlink() {
    use std::os::unix::fs::symlink;

    let dir = scratch_dir();
    let target_dir = scratch_dir();
    let target = target_dir.path().join("elsewhere");
    fs::write(&target, b"not a key file").expect("write target");

    let path = dir.path().join("wallet");
    symlink(&target, &path).expect("create symlink");

    encrypted_key_file(&test_key_store(), &path.to_string_lossy())
        .write()
        .expect("write");

    let got = fs::read_to_string(&target).expect("read target");
    assert_eq!(got, "not a key file", "write followed the symlink!");
    require_private_key_file(&path);
    require_only_entry(dir.path(), "wallet");
}

#[test]
fn test_key_file_write_long_name() {
    let dir = scratch_dir();
    let name = "w".repeat(250);
    let path = dir.path().join(&name);

    encrypted_key_file(&test_key_store(), &path.to_string_lossy())
        .write()
        .expect("write 250-byte filename");
    require_private_key_file(&path);
    require_only_entry(dir.path(), &name);
}

#[cfg(unix)]
#[test]
fn test_key_file_write_resolves_the_directory_like_the_rename() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    if is_root_user() {
        return;
    }

    let a = scratch_dir();
    let b = scratch_dir();
    fs::create_dir(b.path().join("child")).expect("mkdir child");
    symlink(b.path().join("child"), a.path().join("link")).expect("symlink");
    fs::set_permissions(a.path(), fs::Permissions::from_mode(0o500)).expect("chmod a 0500");

    let path = format!("{}/link/../wallet", a.path().display());
    let write_res = encrypted_key_file(&test_key_store(), &path).write();

    // Restore permissions before asserting so tempdir cleanup always succeeds.
    let _ = fs::set_permissions(a.path(), fs::Permissions::from_mode(0o700));
    write_res.expect("write through symlink/../");

    require_private_key_file(&b.path().join("wallet"));
    for d in [a.path(), b.path()] {
        for entry in fs::read_dir(d).expect("read_dir") {
            let name = entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned();
            assert!(
                !name.starts_with('.'),
                "{} still holds temp file {name}",
                d.display()
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn test_key_file_write_reports_an_unsynced_directory() {
    use std::os::unix::fs::PermissionsExt;

    if is_root_user() {
        return;
    }

    let dir = scratch_dir();
    let path = dir.path().join("wallet");
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o300)).expect("chmod 0300");

    let res = encrypted_key_file(&test_key_store(), &path.to_string_lossy()).write();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).expect("chmod 0700");

    let err = res.expect_err("expected KeyFileNotDurable when dir cannot be opened for sync");
    match &err {
        WalletError::KeyFileNotDurable { source, .. } => {
            assert_eq!(
                source.kind(),
                io::ErrorKind::PermissionDenied,
                "underlying error must be PermissionDenied, got {source:?}"
            );
        }
        other => panic!("expected KeyFileNotDurable, got {other:?}"),
    }
    assert!(
        err.source()
            .and_then(|s| s.downcast_ref::<io::Error>())
            .is_some_and(|e| e.kind() == io::ErrorKind::PermissionDenied),
        "std::error::Error::source must wrap PermissionDenied"
    );

    require_private_key_file(&path);
    require_only_entry(dir.path(), "wallet");
}

#[test]
fn test_dir_sync_unsupported() {
    assert!(dir_sync_unsupported(&io::Error::from(
        io::ErrorKind::InvalidInput
    )));
    assert!(dir_sync_unsupported(&io::Error::from(
        io::ErrorKind::Unsupported
    )));
    assert!(!dir_sync_unsupported(&io::Error::from(
        io::ErrorKind::PermissionDenied
    )));
    assert!(!dir_sync_unsupported(&io::Error::other("EIO")));

    // Verify real OS errno codes on macOS / Linux map cleanly.
    #[cfg(target_os = "macos")]
    {
        assert!(dir_sync_unsupported(&io::Error::from_raw_os_error(22))); // EINVAL
        assert!(dir_sync_unsupported(&io::Error::from_raw_os_error(45))); // ENOTSUP / EOPNOTSUPP
        assert!(dir_sync_unsupported(&io::Error::from_raw_os_error(78))); // ENOSYS
        assert!(!dir_sync_unsupported(&io::Error::from_raw_os_error(5))); // EIO
        assert!(!dir_sync_unsupported(&io::Error::from_raw_os_error(13))); // EACCES
    }
    #[cfg(target_os = "linux")]
    {
        assert!(dir_sync_unsupported(&io::Error::from_raw_os_error(22))); // EINVAL
        assert!(dir_sync_unsupported(&io::Error::from_raw_os_error(95))); // ENOTSUP / EOPNOTSUPP
        assert!(dir_sync_unsupported(&io::Error::from_raw_os_error(38))); // ENOSYS
        assert!(!dir_sync_unsupported(&io::Error::from_raw_os_error(5))); // EIO
        assert!(!dir_sync_unsupported(&io::Error::from_raw_os_error(13))); // EACCES
    }
}

#[test]
fn test_key_file_dir() {
    #[cfg(not(windows))]
    let cases = [
        ("wallet", "."),
        ("dir/wallet", "dir/"),
        ("/abs/dir/wallet", "/abs/dir/"),
        ("A/link/../wallet", "A/link/../"),
    ];
    #[cfg(windows)]
    let cases = [
        ("wallet", "."),
        (r"dir\wallet", r"dir\"),
        (r"C:wallet", r"C:."),
        (r"C:\wallet", r"C:\"),
        (r"C:\dir\wallet", r"C:\dir\"),
        (r"\\server\share\wallet", r"\\server\share\"),
    ];
    for (path, want) in cases {
        assert_eq!(key_file_dir(path), want, "key_file_dir({path:?})");
    }
}

#[test]
fn test_key_file_decrypt_rejects_another_base_address() {
    let ks = test_key_store();
    let mut kf = encrypted_key_file(&ks, "");
    kf.base_address = other_key_store().base_address;

    assert!(matches!(
        kf.decrypt(TEST_PASSWORD),
        Err(WalletError::KeyFileAddressMismatch)
    ));

    // Wrong password is still reported before any address check.
    assert!(matches!(
        kf.decrypt("not the password"),
        Err(WalletError::WrongPassword)
    ));

    // Zero base address is accepted and yields the derived base address.
    kf.base_address = ZERO_ADDRESS;
    let got = kf
        .decrypt(TEST_PASSWORD)
        .expect("zero base address accepted");
    assert_eq!(got.base_address, ks.base_address);
}

// ============================================================================
// Manager (go-zenon-v1 internal/wallet/manager.go)
// ============================================================================

/// Port of `TestManagerLifecycleConcurrencyAndStopZeroize`; sharing between threads is the
/// owner's `RwLock` here.
#[test]
fn test_manager_lifecycle() {
    let dir = scratch_dir();
    let ks = test_key_store();
    let (_, key) = ks.derive_for_index_path(3).expect("index 3");
    let wallet_path = dir.path().join("validator.json");
    let wallet_str = wallet_path.to_str().expect("path");
    encrypted_key_file(&ks, wallet_str).write().expect("write");

    let mut mgr = Manager::new(dir.path().to_str().expect("path"));
    let opened = mgr.open("validator.json", TEST_PASSWORD).expect("open");
    assert_eq!(opened.entropy, ks.entropy);
    for path in ["validator.json", wallet_str, "x/..//validator.json"] {
        assert!(mgr.get(path).is_some(), "{path}");
    }
    assert!(mgr.get("").is_none());
    let (found, path, index) = mgr.find_address(key.address).expect("find");
    assert_eq!((&found, path, index), (&key, wallet_str, 3));
    assert!(matches!(
        mgr.find_address(other_key_store().base_address),
        Err(WalletError::AddressNotFound)
    ));

    assert!(mgr.close(wallet_str));
    assert!(!mgr.close("validator.json"));
    assert!(mgr.get("validator.json").is_none());
    assert!(matches!(
        mgr.find_address(key.address),
        Err(WalletError::AddressNotFound)
    ));

    mgr.open("validator.json", TEST_PASSWORD).expect("reopen");
    mgr.stop();
    mgr.stop();
    assert!(mgr.get("validator.json").is_none());
    let err = mgr.open("validator.json", TEST_PASSWORD).unwrap_err();
    assert_eq!(err.to_string(), "wallet: manager is stopped");
    let err = mgr.open("", TEST_PASSWORD).unwrap_err();
    assert_eq!(err.to_string(), "wallet: empty keyfile path");
}

#[test]
fn test_manager_lists_possible_key_files() {
    let dir = scratch_dir();
    for name in ["b", "a", "not json", ".keyfile-stale.tmp", "backup~"] {
        fs::write(dir.path().join(name), b"{}").expect("write");
    }
    fs::create_dir(dir.path().join("subdir")).expect("mkdir");
    let mut want = vec!["a", "b", "not json"];
    #[cfg(unix)]
    {
        // `os.DirEntry.IsDir` does not follow it.
        std::os::unix::fs::symlink(dir.path(), dir.path().join("link")).expect("symlink");
        want.insert(2, "link");
    }
    let mgr = Manager::new(&format!("{}/./", dir.path().display()));
    assert_eq!(mgr.dir(), dir.path().to_str().expect("path"));
    let want: Vec<PathBuf> = want.iter().map(|name| dir.path().join(name)).collect();
    assert_eq!(mgr.list_key_files().expect("list"), want);

    let missing = dir.path().join("missing");
    let err = Manager::new(missing.to_str().expect("path"))
        .list_key_files()
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        format!("open {}: no such file or directory", missing.display())
    );
}

/// The file at the path is what counts: not the `Path` written inside, nor its name, nor what
/// the path held when it was opened before.
#[test]
fn test_manager_opens_what_the_path_holds() {
    let dir = scratch_dir();
    let sentinel = dir.path().join("sentinel");
    fs::write(&sentinel, b"sentinel").expect("write sentinel");
    let kf = encrypted_key_file(&test_key_store(), "");
    let mut raw = serde_json::to_value(&kf).expect("to_value");
    let mut mgr = Manager::new(dir.path().to_str().expect("path"));

    let real = dir.path().join("real");
    for serialized in [sentinel.to_str().expect("path"), "some/relative/path", ""] {
        raw["Path"] = Value::String(serialized.into());
        fs::write(&real, raw.to_string()).expect("write");
        let read = read_key_file(&real).expect("read");
        assert_eq!(read.path, real.to_str().expect("path"));
        read.write().expect("write back");
        mgr.open("real", TEST_PASSWORD).expect("open");
    }
    raw.as_object_mut().expect("object").remove("Path");
    fs::write(&real, raw.to_string()).expect("write");
    mgr.open("real", TEST_PASSWORD).expect("open without Path");
    assert_eq!(fs::read(&sentinel).expect("read"), b"sentinel");

    encrypted_key_file(&other_key_store(), real.to_str().expect("path"))
        .write()
        .expect("replace");
    let kept = mgr.get("real").expect("still open").base_address;
    assert_eq!(kept, test_key_store().base_address);
    let opened = mgr.open("real", TEST_PASSWORD).expect("open again");
    assert_eq!(opened.base_address, other_key_store().base_address);

    // A failed attempt leaves the open key store alone.
    assert!(matches!(
        mgr.open("real", "wrong"),
        Err(WalletError::WrongPassword)
    ));
    assert!(mgr.get("real").is_some());

    let mut edited = kf;
    edited.base_address = other_key_store().base_address;
    edited.path = dir.path().join("edited").to_string_lossy().into_owned();
    edited.write().expect("write edited");
    assert!(matches!(
        mgr.open("edited", TEST_PASSWORD),
        Err(WalletError::KeyFileAddressMismatch)
    ));
    assert!(mgr.get("edited").is_none());
}

// ============================================================================
// Additional Edge-Case Unit Tests (SLIP-0010, BIP-39, KeyPair)
// ============================================================================

#[test]
fn test_derivation_hardened_wrap_returns_no_public_derivation() {
    let seed = [0x42u8; 32];
    // 0x8000_0000 parses as u32 (so is_valid_path == true), wraps on + FIRST_HARDENED_INDEX to 0,
    // and triggers NoPublicDerivation — matching Go `uint32(i64) + FirstHardenedIndex`.
    assert!(is_valid_path("m/2147483648'"));
    let err = derive_for_path("m/2147483648'", &seed).unwrap_err();
    assert!(matches!(err, WalletError::NoPublicDerivation));
    assert_eq!(err.to_string(), "no public derivation for ed25519");

    // 4294967296 overflows u32 -> InvalidPath.
    assert!(!is_valid_path("m/4294967296'"));
    assert!(!is_valid_path("m/0'\n"));
    assert!(!is_valid_path("m"));
    assert!(!is_valid_path("m/0''"));
    assert!(matches!(
        derive_for_path("m/4294967296'", &seed),
        Err(WalletError::InvalidPath)
    ));
    // Path validation runs before empty-seed check (matching Go DeriveForPath).
    assert!(matches!(
        derive_for_path("invalid", &[]),
        Err(WalletError::InvalidPath)
    ));
    // Largest non-wrapping hardened segment 2^31 - 1 succeeds.
    assert!(derive_for_path("m/2147483647'", &seed).is_ok());
}

#[test]
fn test_zeroize_on_drop() {
    fn assert_zeroize_on_drop<T: zeroize::ZeroizeOnDrop>() {}
    assert_zeroize_on_drop::<KeyPair>();
    assert_zeroize_on_drop::<KeyStore>();
}

#[test]
fn test_bip39_helpers_and_secret_redaction() {
    let e128 = new_entropy(128).expect("128-bit entropy");
    assert_eq!(e128.len(), 16);
    let m128 = new_mnemonic(&e128).expect("12-word mnemonic");
    assert_eq!(m128.split_whitespace().count(), 12);
    assert!(is_mnemonic_valid(&m128));
    assert_eq!(entropy_from_mnemonic(&m128).expect("back"), e128);
    assert_eq!(seed_from_mnemonic(&m128, "").expect("seed").len(), 64);

    let e256 = new_entropy(256).expect("256-bit entropy");
    assert_eq!(e256.len(), 32);
    let m256 = new_mnemonic(&e256).expect("24-word mnemonic");
    assert_eq!(m256.split_whitespace().count(), 24);
    assert!(is_mnemonic_valid(&m256));

    // Invalid entropy sizes and mnemonics are rejected.
    assert!(new_entropy(64).is_err());
    assert!(new_entropy(130).is_err());
    assert!(new_entropy(512).is_err());
    assert!(!is_mnemonic_valid("not a valid mnemonic phrase at all"));

    let ks128 = KeyStore::generate_128().expect("gen 128");
    assert_eq!(ks128.entropy.len(), 16);
    assert_eq!(ks128.seed.len(), 64);
    let ks256 = KeyStore::generate_256().expect("gen 256");
    assert_eq!(ks256.entropy.len(), 32);
    assert_eq!(ks256.seed.len(), 64);

    // Debug output MUST redact secret material.
    let ks_dbg = format!("{ks256:?}");
    assert!(!ks_dbg.contains(&ks256.mnemonic));
    assert!(ks_dbg.contains("[REDACTED]"));

    let kp = ks256.derive_for_index(0).expect("index 0");
    assert_eq!(kp.address, ks256.base_address);
    let kp_dbg = format!("{kp:?}");
    assert!(!kp_dbg.contains(&encode_hex(kp.seed())));
    assert!(kp_dbg.contains("[REDACTED]"));

    // KeyPair::from_private_bytes and Signer parity.
    let kp_rt = KeyPair::from_private_bytes(kp.private_bytes()).expect("from_private_bytes");
    assert_eq!(kp_rt, kp);
    assert!(matches!(
        KeyPair::from_private_bytes(&[0u8; 32]),
        Err(WalletError::BadPrivateKeyLength(32))
    ));
    let (sig, addr, pk) = kp.signer(b"hello zenon").expect("signer");
    assert_eq!(addr, kp.address);
    assert_eq!(pk.as_slice(), kp.public_bytes());
    assert!(kp.verify(b"hello zenon", &sig));
    assert!(!kp.verify(b"tampered", &sig));

    // DeriveWithIndex parity with KeyStore::derive_for_index_path.
    let kp_direct = derive_with_index(3, &ks256.seed).expect("derive_with_index");
    let (_, kp_method) = ks256
        .derive_for_index_path(3)
        .expect("derive_for_index_path");
    assert_eq!(kp_direct, kp_method);
}

// ============================================================================
// Regression Tests for #83 Parity Findings (Short-Salt Argon2id, hexutil.Bytes,
// i64 KeyFile.version, Top-Level JSON null)
// ============================================================================

#[test]
fn test_short_salt_argon2id_fallback_and_missing_salt_keyfile() {
    // Pin the sole pure-Rust RFC 9106 Argon2id implementation on a 16-byte salt against the
    // Go-oracle KAT (`testdata/vectors/wallet.json`: `keyfile_128bit_standard_password`;
    // short-salt Go oracle vectors are asserted in `tests/oracle_parity.rs::oracle_short_salt_argon2_parity`).
    let salt16 = [
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee,
        0xff,
    ];
    let derived = derive_argon2id_key(b"zenon-test-passphrase-123!", &salt16).expect("argon2id");
    assert_eq!(
        encode_hex(&derived),
        "be8c30bb54c54b0e4114a696e88247a99a0791bacfae7707b89a660560752f77"
    );

    // Short-salt KeyFile encrypt -> write -> read -> decrypt roundtrip (0-byte and 4-byte salts).
    let dir = scratch_dir();
    let ks = test_key_store();
    let nonce = [
        0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c,
    ];
    for (idx, salt) in [&[][..], &[0x01, 0x02, 0x03, 0x04][..]]
        .into_iter()
        .enumerate()
    {
        let mut kf = ks
            .encrypt_with_params(TEST_PASSWORD, salt, &nonce, 1_700_000_000)
            .expect("encrypt with short salt");
        let path = dir.path().join(format!("short-salt-{idx}.json"));
        kf.path = path.to_string_lossy().into_owned();
        kf.write().expect("write short-salt keyfile");

        let read_back = read_key_file(&path).expect("read short-salt keyfile");
        assert_eq!(read_back.crypto.argon2_params.salt, salt);
        let decrypted = read_back
            .decrypt(TEST_PASSWORD)
            .expect("decrypt short-salt keyfile");
        assert_eq!(decrypted.entropy, ks.entropy);
        assert_eq!(decrypted.base_address, ks.base_address);
        assert!(matches!(
            read_back.decrypt("wrong-password"),
            Err(WalletError::WrongPassword)
        ));
    }

    // Standard 16-byte-salt KeyFile with salt stripped ("0x", "", or omitted) passes ReadKeyFile
    // and returns WrongPassword on Decrypt (matching Go).
    let valid_kf = ks.encrypt(TEST_PASSWORD).expect("encrypt");
    let valid_val = serde_json::to_value(&valid_kf).expect("to_value");

    // Case A: "salt": "0x"
    let mut v_0x = valid_val.clone();
    v_0x["crypto"]["argon2Params"]["salt"] = Value::String("0x".to_string());
    let kf_0x =
        parse_key_file(&serde_json::to_vec(&v_0x).expect("json"), "salt-0x").expect("read salt 0x");
    assert!(kf_0x.crypto.argon2_params.salt.is_empty());
    assert!(matches!(
        kf_0x.decrypt(TEST_PASSWORD),
        Err(WalletError::WrongPassword)
    ));

    // Case B: "salt": ""
    let mut v_empty = valid_val.clone();
    v_empty["crypto"]["argon2Params"]["salt"] = Value::String(String::new());
    let kf_empty = parse_key_file(&serde_json::to_vec(&v_empty).expect("json"), "salt-empty")
        .expect("read salt empty");
    assert!(kf_empty.crypto.argon2_params.salt.is_empty());
    assert!(matches!(
        kf_empty.decrypt(TEST_PASSWORD),
        Err(WalletError::WrongPassword)
    ));

    // Case C: omitted "salt" ("argon2Params": {})
    let mut v_omitted = valid_val;
    v_omitted["crypto"]["argon2Params"]
        .as_object_mut()
        .expect("argon2Params obj")
        .remove("salt");
    let kf_omitted = parse_key_file(
        &serde_json::to_vec(&v_omitted).expect("json"),
        "salt-omitted",
    )
    .expect("read salt omitted");
    assert!(kf_omitted.crypto.argon2_params.salt.is_empty());
    assert!(matches!(
        kf_omitted.decrypt(TEST_PASSWORD),
        Err(WalletError::WrongPassword)
    ));
}

#[test]
fn test_hex_bytes_empty_string_and_null_match_go_hexutil_bytes() {
    let ks = test_key_store();
    let kf = ks.encrypt(TEST_PASSWORD).expect("encrypt");
    let base = serde_json::to_value(&kf).expect("to_value");

    // Empty string "" is accepted by Go hexutil.Bytes as empty []byte{}:
    // - "nonce": "" -> KeyFileInvalidNonce
    let mut empty_nonce = base.clone();
    empty_nonce["crypto"]["nonce"] = Value::String(String::new());
    let err = parse_key_file(
        &serde_json::to_vec(&empty_nonce).expect("json"),
        "empty-nonce",
    )
    .unwrap_err();
    assert!(matches!(err, WalletError::KeyFileInvalidNonce));

    // - "cipherData": "" -> passes ReadKeyFile, fails Decrypt with WrongPassword
    let mut empty_cipher = base.clone();
    empty_cipher["crypto"]["cipherData"] = Value::String(String::new());
    let kf_empty_cipher = parse_key_file(
        &serde_json::to_vec(&empty_cipher).expect("json"),
        "empty-cipher",
    )
    .expect("empty cipherData passes ReadKeyFile");
    assert!(kf_empty_cipher.crypto.cipher_data.is_empty());
    assert!(matches!(
        kf_empty_cipher.decrypt(TEST_PASSWORD),
        Err(WalletError::WrongPassword)
    ));

    // JSON `null` is REJECTED by Go hexutil.Bytes.UnmarshalJSON on all three byte fields.
    let mut null_nonce = base.clone();
    null_nonce["crypto"]["nonce"] = Value::Null;
    assert!(matches!(
        parse_key_file(
            &serde_json::to_vec(&null_nonce).expect("json"),
            "null-nonce"
        ),
        Err(WalletError::Json(_))
    ));

    let mut null_cipher = base.clone();
    null_cipher["crypto"]["cipherData"] = Value::Null;
    assert!(matches!(
        parse_key_file(
            &serde_json::to_vec(&null_cipher).expect("json"),
            "null-cipher"
        ),
        Err(WalletError::Json(_))
    ));

    let mut null_salt = base.clone();
    null_salt["crypto"]["argon2Params"]["salt"] = Value::Null;
    assert!(matches!(
        parse_key_file(&serde_json::to_vec(&null_salt).expect("json"), "null-salt"),
        Err(WalletError::Json(_))
    ));

    // Non-0x non-empty string is still rejected as a JSON error.
    let mut no_prefix = base;
    no_prefix["crypto"]["nonce"] = Value::String("0102030405060708090a0b0c".to_string());
    assert!(matches!(
        parse_key_file(&serde_json::to_vec(&no_prefix).expect("json"), "no-prefix"),
        Err(WalletError::Json(_))
    ));
}

#[test]
fn test_keyfile_version_i64_and_top_level_null_json() {
    let ks = test_key_store();
    let kf = ks.encrypt(TEST_PASSWORD).expect("encrypt");

    // Go's 64-bit `Version int` decodes 2147483648 (i32::MAX + 1) and returns InvalidVersion.
    let mut large_ver = serde_json::to_value(&kf).expect("to_value");
    large_ver["version"] = Value::from(2_147_483_648_i64);
    let err =
        parse_key_file(&serde_json::to_vec(&large_ver).expect("json"), "large-ver").unwrap_err();
    assert!(
        matches!(err, WalletError::KeyFileInvalidVersion),
        "expected KeyFileInvalidVersion for version=2147483648, got {err:?}"
    );

    // Top-level JSON `null` decodes to default KeyFile{} (version 0) -> KeyFileInvalidVersion.
    let err = parse_key_file(b"null", "null-root").unwrap_err();
    assert!(
        matches!(err, WalletError::KeyFileInvalidVersion),
        "expected KeyFileInvalidVersion for top-level null, got {err:?}"
    );

    let dir = scratch_dir();
    let null_path = dir.path().join("null.json");
    fs::write(&null_path, b"null").expect("write null");
    assert!(matches!(
        read_key_file(&null_path),
        Err(WalletError::KeyFileInvalidVersion)
    ));
}

#[test]
fn test_keyfile_json_case_fold_duplicate_keys_and_html_escaping() {
    let ks = test_key_store();
    let nonce_hex = "0x0102030405060708090a0b0c";
    let salt_hex = "0x00112233445566778899aabbccddeeff";
    let det = ks
        .encrypt_with_params(
            TEST_PASSWORD,
            &decode_hex(&salt_hex[2..]).expect("salt"),
            &decode_hex(&nonce_hex[2..]).expect("nonce"),
            1_700_000_000,
        )
        .expect("encrypt_with_params");
    let cipher_hex = format!("0x{}", encode_hex(&det.crypto.cipher_data));
    let base_addr = ks.base_address.to_string();

    // Case-variant keys (including Go Unicode SimpleFold U+212A Kelvin 'K' -> 'k' and U+017F 'ſ' -> 's'),
    // duplicate keys (last-wins), duplicate nested `crypto` merging, trailing `null` no-op on scalar,
    // and unknown fields ignored.
    let raw_json = format!(
        r#"{{
            "version": 999,
            "VERSION": 1,
            "version": null,
            "BASEADDRESS": "z1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqsggv2f",
            "baseAddress": "{base_addr}",
            "TIME\u017fTAMP": 42,
            "timestamp": 1700000000,
            "unknownTop": [1, 2, 3],
            "crypto": {{
                "CIPHERNAME": "aes-128-gcm",
                "cipherName": "aes-256-gcm",
                "kdf": "scrypt",
                "nonce": "0x00",
                "argon2Params": {{
                    "salt": "0xdeadbeef"
                }}
            }},
            "CRYPTO": {{
                "\u212adf": "argon2.IDKey",
                "CIPHERDATA": "{cipher_hex}",
                "NONCE": "{nonce_hex}",
                "ARGON2PARAM\u017f": {{
                    "\u017falt": "{salt_hex}",
                    "ignoredNested": true
                }}
            }}
        }}"#
    );

    let parsed = parse_key_file(raw_json.as_bytes(), "case-dup.json")
        .expect("case-variant + duplicate-key JSON must parse");
    assert_eq!(parsed.path, "case-dup.json");
    assert_eq!(parsed.version, 1);
    assert_eq!(parsed.base_address, ks.base_address);
    assert_eq!(parsed.timestamp, 1_700_000_000);
    assert_eq!(parsed.crypto.cipher_name, "aes-256-gcm");
    assert_eq!(parsed.crypto.kdf, "argon2.IDKey");
    assert_eq!(parsed.crypto.cipher_data, det.crypto.cipher_data);
    assert_eq!(parsed.crypto.aes_nonce, det.crypto.aes_nonce);
    assert_eq!(
        parsed.crypto.argon2_params.salt,
        det.crypto.argon2_params.salt
    );

    let decrypted = parsed.decrypt(TEST_PASSWORD).expect("decrypt parsed");
    assert_eq!(decrypted.entropy, ks.entropy);

    // Go json.MarshalIndent HTML escaping (<, >, &, U+2028, U+2029) in `to_json_pretty`.
    let mut html_kf = det;
    html_kf.path = "/tmp/a<b>c&d\u{2028}e\u{2029}f".to_string();
    let pretty = html_kf.to_json_pretty().expect("to_json_pretty");
    assert!(
        pretty.contains(r#""Path": "/tmp/a\u003cb\u003ec\u0026d\u2028e\u2029f""#),
        "unexpected HTML escaping in pretty JSON:\n{pretty}"
    );
    // Round-trip via serde_json recovers the exact Path string.
    let raw_roundtrip: KeyFile = serde_json::from_str(&pretty).expect("deserialize pretty");
    assert_eq!(raw_roundtrip.path, html_kf.path);
}

// ============================================================================
// Phase 0b: Hand-Rolled BIP-39 Wordlist Integrity & Shrinking Property Tests
// ============================================================================

#[test]
fn test_bip39_wordlist_canonical_sha256_and_zeroize_types() {
    fn assert_zeroize_on_drop<T: zeroize::ZeroizeOnDrop>() {}
    assert_zeroize_on_drop::<Entropy>();
    assert_zeroize_on_drop::<Mnemonic>();
    assert_zeroize_on_drop::<Seed>();
    assert_zeroize_on_drop::<KeyPair>();
    assert_zeroize_on_drop::<KeyStore>();
    assert_zeroize_on_drop::<PasswordHash>();

    let list = wordlist();
    assert_eq!(list.len(), 2048);
    assert_eq!(list[0], "abandon");
    assert_eq!(list[2047], "zoo");
    assert!(
        list.windows(2).all(|w| w[0] < w[1]),
        "BIP-39 English wordlist must be strictly sorted"
    );
    assert!(
        list.iter()
            .all(|w| !w.is_empty() && w.bytes().all(|b| b.is_ascii_lowercase())),
        "BIP-39 English words must be non-empty lowercase ASCII"
    );

    let sha = encode_hex(&hash_sha256_bytes(include_bytes!("bip39_english.txt")));
    assert_eq!(
        sha,
        "2f5eed53a4727b4bf8880d8f3f199efc90e58503646d9ff8eff3a2ed3b24dbda"
    );

    let ent_bytes = [0x42u8; 16];
    let mnem = entropy_to_mnemonic(&ent_bytes).expect("mnemonic");
    let (_, ent) = parse_mnemonic(mnem.as_str()).expect("parse");
    let seed = canonical_mnemonic_to_seed(&mnem, "");

    let mnem_dbg = format!("{mnem:?}");
    assert!(mnem_dbg.contains("[REDACTED]"));
    assert!(!mnem_dbg.contains(mnem.as_str()));

    let ent_dbg = format!("{ent:?}");
    assert!(ent_dbg.contains("[REDACTED]"));
    assert!(!ent_dbg.contains("42"));

    let seed_dbg = format!("{seed:?}");
    assert!(seed_dbg.contains("[REDACTED]"));
}

#[test]
fn prop_bip39_entropy_mnemonic_roundtrip_and_checksum_rejection() {
    let cfg = PropConfig::from_env().cases(256);
    let list = wordlist();

    check_prop_with(
        "bip39_entropy_mnemonic_roundtrip_and_checksum_rejection",
        cfg,
        |g| {
            let ent_len = *g.one_of(&[16usize, 20, 24, 28, 32]);
            let entropy = g.bytes(ent_len..=ent_len);
            let mnemonic = entropy_to_mnemonic(&entropy)
                .map_err(|e| format!("entropy_to_mnemonic({ent_len}B) failed: {e}"))?;

            let words: Vec<&str> = mnemonic.as_str().split(' ').collect();
            let expected_words = (ent_len / 4) * 3;
            prop_assert_eq!(words.len(), expected_words);
            prop_assert!(is_valid_mnemonic(mnemonic.as_str()));

            let decoded = mnemonic_to_entropy(mnemonic.as_str())
                .map_err(|e| format!("mnemonic_to_entropy failed: {e}"))?;
            prop_assert_eq!(decoded.as_bytes(), entropy.as_slice());

            // Whitespace normalization (leading/trailing/tabs/newlines) recovers canonical phrase.
            let messy = format!("  \t{}\n  ", words.join("  \t "));
            let (canon, messy_ent) = parse_mnemonic(&messy)
                .map_err(|e| format!("messy whitespace parse failed: {e}"))?;
            prop_assert_eq!(canon.as_str(), mnemonic.as_str());
            prop_assert_eq!(messy_ent.as_bytes(), entropy.as_slice());

            // Flipping bit 0 of the last word ALWAYS flips a checksum bit (cs_bits in 4..=8),
            // so the mutated mnemonic MUST be rejected.
            let last_idx = list
                .binary_search(&words[expected_words - 1])
                .expect("last word is in wordlist");
            let mut bad_cs_words = words.clone();
            bad_cs_words[expected_words - 1] = list[last_idx ^ 1];
            let bad_cs = bad_cs_words.join(" ");
            prop_assert!(!is_valid_mnemonic(&bad_cs));
            prop_assert!(matches!(
                mnemonic_to_entropy(&bad_cs),
                Err(WalletError::Bip39(_))
            ));

            // Unknown or uppercase word MUST be rejected.
            let mut bad_word_words = words.clone();
            let pos = g.choose_index(expected_words);
            let upper = bad_word_words[pos].to_ascii_uppercase();
            bad_word_words[pos] = &upper;
            let bad_upper = bad_word_words.join(" ");
            prop_assert!(!is_valid_mnemonic(&bad_upper));
            prop_assert!(matches!(
                mnemonic_to_entropy(&bad_upper),
                Err(WalletError::Bip39(_))
            ));

            // Invalid entropy byte lengths MUST be rejected.
            let mut too_long = entropy.clone();
            too_long.push(0);
            prop_assert!(matches!(
                entropy_to_mnemonic(&too_long),
                Err(WalletError::Bip39(_))
            ));
            let too_short = &entropy[..ent_len - 1];
            prop_assert!(matches!(
                entropy_to_mnemonic(too_short),
                Err(WalletError::Bip39(_))
            ));
            Ok(())
        },
    );
}

#[test]
fn prop_bip39_pbkdf2_seed_determinism_and_passphrase_sensitivity() {
    let cfg = PropConfig::from_env().cases(32);

    check_prop_with("bip39_pbkdf2_seed_determinism", cfg, |g| {
        let ent_len = *g.one_of(&[16usize, 20, 24, 28, 32]);
        let entropy = g.bytes(ent_len..=ent_len);
        let mnemonic = entropy_to_mnemonic(&entropy)
            .map_err(|e| format!("entropy_to_mnemonic failed: {e}"))?;
        let pass_a = g.ascii_string(0..=16);
        let mut pass_b = g.ascii_string(0..=16);
        if pass_b == pass_a {
            pass_b.push('!');
        }

        let seed_a1 = canonical_mnemonic_to_seed(&mnemonic, &pass_a);
        let seed_a2 = mnemonic_to_seed(mnemonic.as_str(), &pass_a)
            .map_err(|e| format!("mnemonic_to_seed failed: {e}"))?;
        prop_assert_eq!(seed_a1.as_bytes(), seed_a2.as_bytes());

        // Extra whitespace normalizes to identical canonical seed.
        let spaced = format!("  {}  ", mnemonic.as_str().replace(' ', "   "));
        let seed_spaced = mnemonic_to_seed(&spaced, &pass_a)
            .map_err(|e| format!("mnemonic_to_seed(spaced) failed: {e}"))?;
        prop_assert_eq!(seed_spaced.as_bytes(), seed_a1.as_bytes());

        // Distinct passphrase produces a distinct 64-byte seed.
        let seed_b = canonical_mnemonic_to_seed(&mnemonic, &pass_b);
        prop_assert_ne!(seed_a1.as_bytes(), seed_b.as_bytes());
        Ok(())
    });
}

#[test]
fn prop_aes256_gcm_roundtrip_wrong_key_tampered_aad_and_ciphertext() {
    let cfg = PropConfig::from_env().cases(256);

    check_prop_with("aes256_gcm_roundtrip_and_tamper_rejection", cfg, |g| {
        let key = g.fixed_bytes::<32>();
        let mut wrong_key = g.fixed_bytes::<32>();
        if wrong_key == key {
            wrong_key[0] ^= 0x01;
        }
        let nonce = g.fixed_bytes::<GCM_NONCE_SIZE>();
        let plaintext = g.bytes(0..=128);

        let ct = aes_gcm_encrypt_with_nonce(&key, &plaintext, &nonce)
            .map_err(|e| format!("encrypt failed: {e}"))?;
        prop_assert_eq!(ct.len(), plaintext.len() + 16);

        // Round-trip under exact key, nonce, and AAD "zenon".
        let pt = aes_gcm_decrypt(&key, &ct, &nonce).map_err(|e| format!("decrypt failed: {e}"))?;
        prop_assert_eq!(pt, plaintext);

        // Wrong key MUST fail authentication.
        prop_assert!(aes_gcm_decrypt(&wrong_key, &ct, &nonce).is_err());

        // Single-bit flip in ciphertext/tag MUST fail authentication.
        let mut bad_ct = ct.clone();
        let flip_idx = g.choose_index(bad_ct.len());
        let flip_bit = 1u8 << g.range_usize(0..=7);
        bad_ct[flip_idx] ^= flip_bit;
        prop_assert!(aes_gcm_decrypt(&key, &bad_ct, &nonce).is_err());

        // Single-bit flip in nonce MUST fail authentication.
        let mut bad_nonce = nonce;
        let nonce_idx = g.choose_index(GCM_NONCE_SIZE);
        bad_nonce[nonce_idx] ^= 1u8 << g.range_usize(0..=7);
        prop_assert!(aes_gcm_decrypt(&key, &ct, &bad_nonce).is_err());

        // Tampered AAD (!= b"zenon") MUST fail authentication in both directions.
        let mut bad_aad = g.bytes(0..=16);
        if bad_aad.as_slice() == GCM_ADDITION_DATA {
            bad_aad.push(b'!');
        }
        let cipher = Aes256Gcm::new_from_slice(&key).expect("32-byte key");
        prop_assert!(cipher
            .decrypt(
                &Nonce::from(nonce),
                Payload {
                    msg: &ct,
                    aad: &bad_aad,
                },
            )
            .is_err());
        let ct_wrong_aad = cipher
            .encrypt(
                &Nonce::from(nonce),
                Payload {
                    msg: &plaintext,
                    aad: &bad_aad,
                },
            )
            .expect("encrypt with wrong aad");
        prop_assert!(aes_gcm_decrypt(&key, &ct_wrong_aad, &nonce).is_err());

        // Non-12-byte nonces MUST return KeyFileInvalidNonce cleanly.
        let mut bad_len = g.range_usize(0..=32);
        if bad_len == GCM_NONCE_SIZE {
            bad_len = GCM_NONCE_SIZE + 1;
        }
        let malformed_nonce = vec![0u8; bad_len];
        prop_assert!(matches!(
            aes_gcm_encrypt_with_nonce(&key, &plaintext, &malformed_nonce),
            Err(WalletError::KeyFileInvalidNonce)
        ));
        prop_assert!(matches!(
            aes_gcm_decrypt(&key, &ct, &malformed_nonce),
            Err(WalletError::KeyFileInvalidNonce)
        ));
        Ok(())
    });
}

#[test]
fn prop_slip0010_derivation_determinism_and_path_parser() {
    let cfg = PropConfig::from_env().cases(256);

    check_prop_with("slip0010_derivation_and_path_parser", cfg, |g| {
        let seed = g.fixed_bytes::<64>();
        let index = g.boundary_u32();
        let message = g.bytes(0..=64);

        let path = format_account_path(index);
        prop_assert_eq!(parse_account_path(&path), Some(index));
        prop_assert!(is_valid_path(&path));

        // Canonical BIP-44 parser rejects leading zeros, non-hardened segments, and suffixes.
        let leading_zero = format!("m/44'/73404'/0{index}'");
        prop_assert_eq!(parse_account_path(&leading_zero), None);
        let unhardened = format!("m/44'/73404'/{index}");
        prop_assert_eq!(parse_account_path(&unhardened), None);
        prop_assert!(!is_valid_path(&unhardened));
        let trailing_nl = format!("{path}\n");
        prop_assert_eq!(parse_account_path(&trailing_nl), None);
        prop_assert!(!is_valid_path(&trailing_nl));

        if index < FIRST_HARDENED_INDEX {
            let kp1 = derive_with_index(index, &seed)
                .map_err(|e| format!("derive_with_index({index}) failed: {e}"))?;
            let kp2 = derive_for_path(&path, &seed)
                .map_err(|e| format!("derive_for_path({path}) failed: {e}"))?;
            prop_assert_eq!(kp1, kp2);

            let sig = kp1.sign(&message);
            prop_assert!(kp1.verify(&message, &sig));
            prop_assert_eq!(
                verify_signature(&kp1.public, &message, &sig)
                    .map_err(|e| format!("verify_signature failed: {e}"))?,
                true
            );
            let mut bad_sig = sig;
            bad_sig[g.choose_index(bad_sig.len())] ^= 1u8 << g.range_usize(0..=7);
            prop_assert!(!kp1.verify(&message, &bad_sig));
        } else {
            prop_assert!(matches!(
                derive_with_index(index, &seed),
                Err(WalletError::NoPublicDerivation)
            ));
        }

        // Arbitrary multi-segment hardened path derivation determinism.
        let segs = g.vec_of(1..=4, |g| g.u32() & (FIRST_HARDENED_INDEX - 1));
        let mut custom_path = String::from("m");
        for seg in &segs {
            custom_path.push_str(&format!("/{seg}'"));
        }
        prop_assert!(is_valid_path(&custom_path));
        let kp_a = derive_for_path(&custom_path, &seed)
            .map_err(|e| format!("derive custom {custom_path} failed: {e}"))?;
        let kp_b = derive_for_path(&custom_path, &seed)
            .map_err(|e| format!("repeat derive custom {custom_path} failed: {e}"))?;
        prop_assert_eq!(kp_a, kp_b);
        Ok(())
    });
}

#[test]
fn prop_argon2id_short_and_standard_salts_t6_rs09() {
    // 1. Pairwise distinctness across every short salt length 0..=7 plus standard 16-byte salt.
    let salt_lens = [0usize, 1, 2, 3, 4, 5, 6, 7, 16];
    let mut seen_keys = HashSet::with_capacity(salt_lens.len());
    for &len in &salt_lens {
        let salt: Vec<u8> = (0..len).map(|i| (i as u8).wrapping_add(1)).collect();
        let key = derive_argon2id_key(b"zenon-salt-len-domain", &salt)
            .unwrap_or_else(|e| panic!("argon2id(salt_len={len}) failed: {e}"));
        assert_ne!(key, [0u8; 32], "derived key must be non-zero for len={len}");
        assert!(
            seen_keys.insert(key),
            "salt_len={len} collided with another salt length"
        );
    }

    // 2. Determinism, password sensitivity, and salt sensitivity across random short & 16B salts.
    let cfg = PropConfig::from_env().cases(4);

    check_prop_with("argon2id_short_and_standard_salts", cfg, |g| {
        let salt_len = *g.one_of(&salt_lens);
        let salt = g.bytes(salt_len..=salt_len);
        let mut other_salt = salt.clone();
        if let Some(first) = other_salt.first_mut() {
            *first ^= 0x01;
        } else {
            other_salt.push(0x01);
        }
        let password = g.ascii_string(0..=24);
        let mut wrong_password = g.ascii_string(0..=24);
        if wrong_password == password {
            wrong_password.push('x');
        }

        let k1 = derive_argon2id_key(password.as_bytes(), &salt)
            .map_err(|e| format!("argon2id(salt_len={salt_len}) failed: {e}"))?;
        let k_repeat = derive_argon2id_key(password.as_bytes(), &salt)
            .map_err(|e| format!("argon2id repeat failed: {e}"))?;
        prop_assert_eq!(k1, k_repeat);
        prop_assert_ne!(k1, [0u8; 32]);

        let k_wrong_pw = derive_argon2id_key(wrong_password.as_bytes(), &salt)
            .map_err(|e| format!("argon2id wrong password failed: {e}"))?;
        prop_assert_ne!(k1, k_wrong_pw);

        let k_other_salt = derive_argon2id_key(password.as_bytes(), &other_salt)
            .map_err(|e| format!("argon2id other salt failed: {e}"))?;
        prop_assert_ne!(k1, k_other_salt);
        Ok(())
    });
}

#[test]
fn prop_keyfile_atomic_write_and_open_pr258() {
    let cfg = PropConfig::from_env().cases(4);

    check_prop_with("keyfile_atomic_write_and_open", cfg, |g| {
        let dir = scratch_dir();
        let ent_len = *g.one_of(&[16usize, 32]);
        let entropy = g.bytes(ent_len..=ent_len);
        let password = g.ascii_string(1..=16);
        let mut wrong_password = g.ascii_string(1..=16);
        if wrong_password == password {
            wrong_password.push('?');
        }
        let suffix = encode_hex(&g.fixed_bytes::<6>());
        let file_name = format!("wallet_{suffix}");
        let real_path = dir.path().join(&file_name);
        let real_str = real_path.to_string_lossy().into_owned();

        let ks = KeyStore::from_entropy(entropy.clone())
            .map_err(|e| format!("KeyStore::from_entropy failed: {e}"))?;
        let mut kf = ks
            .encrypt(&password)
            .map_err(|e| format!("KeyStore::encrypt failed: {e}"))?;
        kf.path = real_str.clone();
        kf.write()
            .map_err(|e| format!("KeyFile::write failed: {e}"))?;

        // Atomic 0600 regular file with zero leftover temp files.
        require_private_key_file(&real_path);
        require_only_entry(dir.path(), &file_name);

        // Overwrite embedded "Path" with a decoy string on disk -> Manager MUST ignore it.
        let mut raw_val: Value =
            serde_json::to_value(&kf).map_err(|e| format!("to_value failed: {e}"))?;
        raw_val["Path"] = Value::String("/decoy/serialized/path".to_string());
        fs::write(
            &real_path,
            serde_json::to_vec(&raw_val).map_err(|e| format!("to_vec failed: {e}"))?,
        )
        .map_err(|e| format!("write decoy failed: {e}"))?;

        // Wrong password fails; right password opens and recovers exact entropy.
        let mut mgr = Manager::new(&dir.path().to_string_lossy());
        prop_assert!(matches!(
            mgr.open(&file_name, &wrong_password),
            Err(WalletError::WrongPassword)
        ));
        let opened = mgr
            .open(&file_name, &password)
            .map_err(|e| format!("open failed: {e}"))?;
        prop_assert_eq!(opened.entropy.as_slice(), entropy.as_slice());
        Ok(())
    });
}
