package main

import (
	"bytes"
	"crypto/aes"
	"crypto/cipher"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"

	"golang.org/x/crypto/argon2"

	"github.com/0x3639/go-zenon-v1/internal/crypto"
	"github.com/0x3639/go-zenon-v1/internal/types"
	"github.com/0x3639/go-zenon-v1/internal/wallet"
)

// walletPathFormat spells the path crypto.DeriveZenonKey walks (constants
// crypto.ZenonBIP44Purpose and crypto.ZenonCoinType).
var walletPathFormat = fmt.Sprintf("m/%d'/%d'/%%d'", crypto.ZenonBIP44Purpose, crypto.ZenonCoinType)

type WalletVectors struct {
	Meta                 VectorMeta              `json:"meta"`
	DerivationFormat     string                  `json:"derivation_format"`
	FirstHardenedIndex   uint32                  `json:"first_hardened_index"`
	MnemWallets          []MnemonicWalletVector  `json:"mnemonic_wallets"`
	CustomPathCases      []CustomPathVector      `json:"custom_path_cases"`
	InvalidPathCases     []InvalidPathCase       `json:"invalid_path_cases"`
	EmptySeedKey         EmptySeedVector         `json:"empty_seed"`
	MockGenesisKeyPairs  []MockKeyPairVector     `json:"mock_genesis_keypairs"`
	KeyFiles             []KeyFileVector         `json:"keyfiles"`
	KeyFileNegativeCases []KeyFileNegativeVector `json:"keyfile_negative_cases"`
	ShortSaltArgon2Cases []ShortSaltArgon2Vector `json:"short_salt_argon2_cases"`
}

type SignatureVector struct {
	Name          string `json:"name"`
	MessageHex    string `json:"message_hex"`
	SignatureHex  string `json:"signature_hex"`
	VerifyValid   bool   `json:"verify_valid"`
	TamperedSigOk bool   `json:"tampered_sig_valid"`
	TamperedMsgOk bool   `json:"tampered_msg_valid"`
	// BadPubKeyLenErr stays null: crypto.VerifyEd25519 answers false for a 31-byte key
	// instead of returning an error. BadPubKeyLenOk records that answer.
	BadPubKeyLenErr *string `json:"bad_pubkey_len_error"`
	BadPubKeyLenOk  bool    `json:"bad_pubkey_len_valid"`
}

type DerivedAccountVector struct {
	Index           uint32            `json:"index"`
	Path            string            `json:"path"`
	PrivateKeyHex   string            `json:"private_key_hex"`
	PrivateSeedHex  string            `json:"private_seed_hex"`
	PublicKeyHex    string            `json:"public_key_hex"`
	Address         string            `json:"address"`
	AddressBytesHex string            `json:"address_bytes_hex"`
	Signatures      []SignatureVector `json:"signatures"`
}

type MnemonicWalletVector struct {
	Name            string                 `json:"name"`
	EntropyHex      string                 `json:"entropy_hex"`
	Mnemonic        string                 `json:"mnemonic"`
	SeedHex         string                 `json:"seed_hex"`
	BaseAddress     string                 `json:"base_address"`
	DerivedAccounts []DerivedAccountVector `json:"derived_accounts"`
}

type CustomPathVector struct {
	Name          string `json:"name"`
	SeedHex       string `json:"seed_hex"`
	Path          string `json:"path"`
	PublicKeyHex  string `json:"public_key_hex"`
	PrivateKeyHex string `json:"private_key_hex"`
	Address       string `json:"address"`
}

type InvalidPathCase struct {
	Name  string `json:"name"`
	Path  string `json:"path"`
	Error string `json:"error"`
}

// EmptySeedVector is the key go-zenon-v1 derives from a seed without bytes.
type EmptySeedVector struct {
	Path          string `json:"path"`
	PublicKeyHex  string `json:"public_key_hex"`
	PrivateKeyHex string `json:"private_key_hex"`
	Address       string `json:"address"`
}

type MockKeyPairVector struct {
	Name          string `json:"name"`
	SeedHex       string `json:"seed_hex"`
	Index         uint32 `json:"index"`
	PublicKeyHex  string `json:"public_key_hex"`
	PrivateKeyHex string `json:"private_key_hex"`
	Address       string `json:"address"`
}

type Argon2Spec struct {
	Algorithm string `json:"algorithm"`
	Time      uint32 `json:"time"`
	MemoryKiB uint32 `json:"memory_kib"`
	Threads   uint8  `json:"threads"`
	KeyLen    uint32 `json:"key_len"`
}

type KeyFileVector struct {
	Name                string     `json:"name"`
	Password            string     `json:"password"`
	SaltHex             string     `json:"salt_hex"`
	DerivedKeyHex       string     `json:"derived_key_hex"`
	NonceHex            string     `json:"nonce_hex"`
	AAD                 string     `json:"aad"`
	Argon2              Argon2Spec `json:"argon2"`
	Timestamp           int64      `json:"timestamp"`
	PlaintextEntropyHex string     `json:"plaintext_entropy_hex"`
	CiphertextHex       string     `json:"ciphertext_hex"`
	KeyFileJSON         string     `json:"keyfile_json"`
	ExpectedBaseAddress string     `json:"expected_base_address"`
	ExpectedMnemonic    string     `json:"expected_mnemonic"`
	ExpectedSeedHex     string     `json:"expected_seed_hex"`
}

type KeyFileNegativeVector struct {
	Name        string `json:"name"`
	Stage       string `json:"stage"` // where the case fails: "read" or "decrypt"
	Password    string `json:"password,omitempty"`
	KeyFileJSON string `json:"keyfile_json"`
	ExpectOK    bool   `json:"expect_ok"`
	Error       string `json:"error,omitempty"`
	BaseAddress string `json:"decrypted_base_address,omitempty"` // of the decrypted key store
}

type ShortSaltArgon2Vector struct {
	Name          string     `json:"name"`
	Password      string     `json:"password"`
	SaltHex       string     `json:"salt_hex"`
	SaltLen       int        `json:"salt_len"`
	Argon2        Argon2Spec `json:"argon2"`
	DerivedKeyHex string     `json:"derived_key_hex"`
}

// sealDeterministicKeyFile is wallet.KeyStore.EncryptAt with a caller-chosen salt and nonce
// (EncryptAt draws both at random). Every result is checked through wallet.KeyFile.Decrypt.
func sealDeterministicKeyFile(entropy []byte, password string, salt []byte, nonce []byte, ts int64, baseAddr types.Address) (derivedKey, ciphertext []byte, jsonStr string) {
	derivedKey = argon2.IDKey([]byte(password), salt, wallet.Argon2Time, wallet.Argon2Memory, wallet.Argon2Threads, wallet.Argon2KeyLen)
	gcm := must(cipher.NewGCM(must(aes.NewCipher(derivedKey))))
	ciphertext = gcm.Seal(nil, nonce, entropy, []byte(wallet.KeyFileAAD))
	kf := wallet.KeyFile{
		BaseAddress: baseAddr,
		Crypto: wallet.CryptoData{
			CipherName:   wallet.KeyFileCipherName,
			KDF:          wallet.KeyFileKDF,
			CipherData:   ciphertext,
			Nonce:        nonce,
			Argon2Params: wallet.Argon2Params{Salt: salt},
		},
		Version:   wallet.KeyFileVersion,
		Timestamp: ts,
	}
	return derivedKey, ciphertext, string(must(json.MarshalIndent(kf, "", "    ")))
}

// keyPairForPath derives the Ed25519 key pair at an explicit SLIP-0010 path.
func keyPairForPath(path string, seed []byte) (*wallet.KeyPair, error) {
	key, err := crypto.DeriveSLIP0010Path(seed, path)
	if err != nil {
		return nil, err
	}
	pub, priv := key.Ed25519KeyPair()
	return &wallet.KeyPair{Public: pub, Private: priv, Address: types.PubKeyToAddress(pub)}, nil
}

func generateWallet() *WalletVectors {
	out := &WalletVectors{
		Meta:               makeMeta("wallet"),
		DerivationFormat:   walletPathFormat,
		FirstHardenedIndex: crypto.SLIP0010HardenedOffset,
	}

	messages := []struct {
		name string
		msg  []byte
	}{
		{"empty", []byte{}},
		{"ascii_zenon", []byte("zenon")},
		{"sha3_digest", types.NewHash([]byte("zenon-account-block-hash")).Bytes()},
	}

	entropies := []struct {
		name       string
		entropyHex string
	}{
		{"zero_128bit_12words", "00000000000000000000000000000000"},
		{"ascending_256bit_24words", "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f"},
		{"7f_256bit_24words", "7f7f7f7f7f7f7f7f7f7f7f7f7f7f7f7f7f7f7f7f7f7f7f7f7f7f7f7f7f7f7f7f"},
	}

	for _, ent := range entropies {
		entropy := mustHex(ent.entropyHex)
		ks := must(wallet.NewKeyStoreFromEntropy(entropy))

		mw := MnemonicWalletVector{
			Name:        ent.name,
			EntropyHex:  ent.entropyHex,
			Mnemonic:    ks.Mnemonic(),
			SeedHex:     toHex(ks.Seed),
			BaseAddress: ks.BaseAddress.String(),
		}

		for idx := uint32(0); idx <= 5; idx++ {
			path := fmt.Sprintf(walletPathFormat, idx)
			kp := must(ks.DeriveForIndexPath(idx))
			if viaPath := must(keyPairForPath(path, ks.Seed)); viaPath.Address != kp.Address {
				panic(fmt.Sprintf("path %s and index %d derive different keys", path, idx))
			}
			// Cross-check FindAddress
			foundKP, foundIdx, err := ks.FindAddress(kp.Address, wallet.MaxSearchIndex)
			if err != nil || foundIdx != idx || foundKP.Address != kp.Address {
				panic(fmt.Sprintf("FindAddress mismatch at index %d", idx))
			}

			acct := DerivedAccountVector{
				Index:           idx,
				Path:            path,
				PrivateKeyHex:   toHex(kp.Private),
				PrivateSeedHex:  toHex(kp.Private.Seed()),
				PublicKeyHex:    toHex(kp.Public),
				Address:         kp.Address.String(),
				AddressBytesHex: toHex(kp.Address.Bytes()),
				Signatures:      make([]SignatureVector, 0),
			}
			// Sign test messages for index 0 and 1 (plus index 5) to keep vector size crisp while thorough
			if idx <= 2 || idx == 5 {
				for _, m := range messages {
					sig := mustSign(kp, m.msg)
					ok := kp.Verify(m.msg, sig)
					if !ok {
						panic("KeyPair.Verify failed on valid sig")
					}
					tamperedSig := append([]byte(nil), sig...)
					tamperedSig[0] ^= 0x01
					tamperedMsg := append(append([]byte(nil), m.msg...), 0x00)
					acct.Signatures = append(acct.Signatures, SignatureVector{
						Name:           m.name,
						MessageHex:     toHex(m.msg),
						SignatureHex:   toHex(sig),
						VerifyValid:    ok,
						TamperedSigOk:  kp.Verify(m.msg, tamperedSig),
						TamperedMsgOk:  kp.Verify(tamperedMsg, sig),
						BadPubKeyLenOk: crypto.VerifyEd25519(kp.Public[:31], m.msg, sig),
					})
				}
			}
			mw.DerivedAccounts = append(mw.DerivedAccounts, acct)
		}
		out.MnemWallets = append(out.MnemWallets, mw)
	}

	// Custom derivation paths
	customSeed := mustHex(out.MnemWallets[1].SeedHex)
	for _, cp := range []struct {
		name string
		path string
	}{
		{"single_level", "m/0'"},
		{"four_level_hardened", "m/44'/73404'/0'/0'"},
		{"high_index", "m/44'/73404'/127'"},
	} {
		kp, err := keyPairForPath(cp.path, customSeed)
		if err != nil {
			panic(err)
		}
		out.CustomPathCases = append(out.CustomPathCases, CustomPathVector{
			Name:          cp.name,
			SeedHex:       toHex(customSeed),
			Path:          cp.path,
			PublicKeyHex:  toHex(kp.Public),
			PrivateKeyHex: toHex(kp.Private),
			Address:       kp.Address.String(),
		})
	}

	// Invalid paths
	for _, ip := range []struct {
		name string
		path string
	}{
		{"empty_path", ""},
		{"unhardened_segment", "m/44'/73404'/0"},
		{"missing_m_prefix", "44'/73404'/0'"},
		{"u32_overflow_segment", "m/44'/73404'/4294967296'"},
		{"trailing_slash", "m/44'/73404'/0'/"},
	} {
		_, err := keyPairForPath(ip.path, customSeed)
		if err == nil {
			panic(fmt.Sprintf("expected error for invalid path %q", ip.path))
		}
		out.InvalidPathCases = append(out.InvalidPathCases, InvalidPathCase{
			Name:  ip.name,
			Path:  ip.path,
			Error: err.Error(),
		})
	}

	// Empty seed: go-zenon-v1 derives a key instead of failing.
	emptySeedPath := fmt.Sprintf(walletPathFormat, 0)
	emptySeedKey := must(keyPairForPath(emptySeedPath, nil))
	if pub, _ := must(crypto.DeriveZenonKey(nil, 0)).Ed25519KeyPair(); !bytes.Equal(pub, emptySeedKey.Public) {
		panic("path and index 0 derive different keys from an empty seed")
	}
	out.EmptySeedKey = EmptySeedVector{
		Path:          emptySeedPath,
		PublicKeyHex:  toHex(emptySeedKey.Public),
		PrivateKeyHex: toHex(emptySeedKey.Private),
		Address:       emptySeedKey.Address.String(),
	}

	// Mock genesis keypairs (verifies exact raw-seed SLIP-0010 derivation used across mock genesis & VM scenarios)
	mockSpecs := []struct {
		name    string
		seedHex string
		index   uint32
		kp      *wallet.KeyPair
	}{
		{"Spork", "01234567890123456789012345678900", 1, Spork},
		{"Pillar1", "01234567890123456789012345678901", 1, Pillar1},
		{"Pillar2", "01234567890123456789012345678901", 2, Pillar2},
		{"Pillar3", "01234567890123456789012345678901", 3, Pillar3},
		{"Pillar4", "01234567890123456789012345678901", 4, Pillar4},
		{"User1", "01234567890123456789012345678902", 1, User1},
		{"User2", "01234567890123456789012345678902", 2, User2},
		{"User3", "01234567890123456789012345678902", 3, User3},
		{"User4", "01234567890123456789012345678902", 4, User4},
		{"User5", "01234567890123456789012345678902", 5, User5},
		{"User6", "01234567890123456789012345678902", 6, User6},
	}
	for _, ms := range mockSpecs {
		out.MockGenesisKeyPairs = append(out.MockGenesisKeyPairs, MockKeyPairVector{
			Name:          ms.name,
			SeedHex:       ms.seedHex,
			Index:         ms.index,
			PublicKeyHex:  toHex(ms.kp.Public),
			PrivateKeyHex: toHex(ms.kp.Private),
			Address:       ms.kp.Address.String(),
		})
	}

	// KeyFile AES-256-GCM / Argon2id vectors, verified end-to-end through REAL wallet.ReadKeyFile & KeyFile.Decrypt!
	tmpDir, err := os.MkdirTemp("", "go-oracle-wallet-*")
	if err != nil {
		panic(err)
	}
	defer os.RemoveAll(tmpDir)

	kfSpecs := []struct {
		name      string
		walletIdx int
		password  string
		saltHex   string
		nonceHex  string
		timestamp int64
	}{
		{
			name:      "keyfile_128bit_standard_password",
			walletIdx: 0,
			password:  "zenon-test-passphrase-123!",
			saltHex:   "00112233445566778899aabbccddeeff",
			nonceHex:  "0102030405060708090a0b0c",
			timestamp: 1700000000,
		},
		{
			name:      "keyfile_256bit_empty_password",
			walletIdx: 1,
			password:  "",
			saltHex:   "ffeeddccbbaa99887766554433221100",
			nonceHex:  "aabbccddeeff001122334455",
			timestamp: 1700000001,
		},
	}

	for i, spec := range kfSpecs {
		mw := out.MnemWallets[spec.walletIdx]
		entropy := mustHex(mw.EntropyHex)
		baseAddr := must(types.ParseAddress(mw.BaseAddress))
		salt := mustHex(spec.saltHex)
		nonce := mustHex(spec.nonceHex)

		derivedKey, ciphertext, kfJSON := sealDeterministicKeyFile(entropy, spec.password, salt, nonce, spec.timestamp, baseAddr)

		// Verify through REAL wallet.ReadKeyFile + KeyFile.Decrypt!
		p := filepath.Join(tmpDir, fmt.Sprintf("kf-%d.json", i))
		if err := os.WriteFile(p, []byte(kfJSON), 0o600); err != nil {
			panic(err)
		}
		kf, err := wallet.ReadKeyFile(p)
		if err != nil {
			panic(fmt.Sprintf("wallet.ReadKeyFile failed on %s: %v", spec.name, err))
		}
		ks, err := kf.Decrypt(spec.password)
		if err != nil {
			panic(fmt.Sprintf("KeyFile.Decrypt failed on %s: %v", spec.name, err))
		}
		if !bytes.Equal(ks.Entropy, entropy) || ks.Mnemonic() != mw.Mnemonic || toHex(ks.Seed) != mw.SeedHex || ks.BaseAddress != baseAddr {
			panic(fmt.Sprintf("KeyFile.Decrypt roundtrip mismatch on %s", spec.name))
		}

		// Also verify real wallet.KeyStore.Encrypt -> Write -> ReadKeyFile -> Decrypt succeeds!
		encKF, err := ks.Encrypt(spec.password)
		if err != nil {
			panic(err)
		}
		encKF.Path = filepath.Join(tmpDir, fmt.Sprintf("kf-live-%d.json", i))
		if err := encKF.Write(encKF.Path); err != nil {
			panic(err)
		}
		readLive, err := wallet.ReadKeyFile(encKF.Path)
		if err != nil {
			panic(err)
		}
		decLive, err := readLive.Decrypt(spec.password)
		if err != nil || !bytes.Equal(decLive.Entropy, entropy) {
			panic("live KeyStore.Encrypt -> Decrypt failed")
		}
		ks.Zeroize()
		decLive.Zeroize()

		out.KeyFiles = append(out.KeyFiles, KeyFileVector{
			Name:          spec.name,
			Password:      spec.password,
			SaltHex:       spec.saltHex,
			DerivedKeyHex: toHex(derivedKey),
			NonceHex:      spec.nonceHex,
			AAD:           wallet.KeyFileAAD,
			Argon2: Argon2Spec{
				Algorithm: "argon2id",
				Time:      wallet.Argon2Time,
				MemoryKiB: wallet.Argon2Memory,
				Threads:   wallet.Argon2Threads,
				KeyLen:    wallet.Argon2KeyLen,
			},
			Timestamp:           spec.timestamp,
			PlaintextEntropyHex: mw.EntropyHex,
			CiphertextHex:       toHex(ciphertext),
			KeyFileJSON:         kfJSON,
			ExpectedBaseAddress: mw.BaseAddress,
			ExpectedMnemonic:    mw.Mnemonic,
			ExpectedSeedHex:     mw.SeedHex,
		})
	}

	// Negative / edge KeyFile cases verified via real wallet.ReadKeyFile & KeyFile.Decrypt
	baseEnt := mustHex(out.MnemWallets[0].EntropyHex)
	baseSalt := mustHex("00112233445566778899aabbccddeeff")
	baseNonce := mustHex("0102030405060708090a0b0c")
	_, _, validJSON := sealDeterministicKeyFile(baseEnt, "correct", baseSalt, baseNonce, 1700000000, must(types.ParseAddress(out.MnemWallets[0].BaseAddress)))
	_, _, zeroAddrJSON := sealDeterministicKeyFile(baseEnt, "correct", baseSalt, baseNonce, 1700000000, types.ZeroAddress)
	_, _, wrongAddrJSON := sealDeterministicKeyFile(baseEnt, "correct", baseSalt, baseNonce, 1700000000, User1.Address)
	// Sealed with these salts, so that only the length check refuses them.
	_, _, salt7JSON := sealDeterministicKeyFile(baseEnt, "correct", baseSalt[:7], baseNonce, 1700000000, must(types.ParseAddress(out.MnemWallets[0].BaseAddress)))
	_, _, salt17JSON := sealDeterministicKeyFile(baseEnt, "correct", append(bytes.Clone(baseSalt), 0x11), baseNonce, 1700000000, must(types.ParseAddress(out.MnemWallets[0].BaseAddress)))

	mutateJSON := func(orig string, fn func(m map[string]interface{})) string {
		var m map[string]interface{}
		if err := json.Unmarshal([]byte(orig), &m); err != nil {
			panic(err)
		}
		fn(m)
		b, err := json.MarshalIndent(m, "", "    ")
		if err != nil {
			panic(err)
		}
		return string(b)
	}

	badVersionJSON := mutateJSON(validJSON, func(m map[string]interface{}) { m["version"] = 2 })
	badCipherJSON := mutateJSON(validJSON, func(m map[string]interface{}) { m["crypto"].(map[string]interface{})["cipherName"] = "aes-128-gcm" })
	badKDFJSON := mutateJSON(validJSON, func(m map[string]interface{}) { m["crypto"].(map[string]interface{})["kdf"] = "scrypt" })
	badNonce11JSON := mutateJSON(validJSON, func(m map[string]interface{}) {
		m["crypto"].(map[string]interface{})["nonce"] = "0x0102030405060708090a0b"
	})
	badNonce13JSON := mutateJSON(validJSON, func(m map[string]interface{}) {
		m["crypto"].(map[string]interface{})["nonce"] = "0x0102030405060708090a0b0c0d"
	})

	negCases := []struct {
		name     string
		password string
		kfJSON   string
		expectOK bool
	}{
		{"wrong_password", "wrong-pass", validJSON, false},
		{"zero_base_address_accepted", "correct", zeroAddrJSON, true},
		{"mismatched_base_address", "correct", wrongAddrJSON, false},
		{"invalid_version", "", badVersionJSON, false},
		{"invalid_cipher", "", badCipherJSON, false},
		{"invalid_kdf", "", badKDFJSON, false},
		{"invalid_nonce_11_bytes", "", badNonce11JSON, false},
		{"invalid_nonce_13_bytes", "", badNonce13JSON, false},
		{"invalid_salt_7_bytes", "correct", salt7JSON, false},
		{"invalid_salt_17_bytes", "correct", salt17JSON, false},
	}

	for i, nc := range negCases {
		p := filepath.Join(tmpDir, fmt.Sprintf("neg-%d.json", i))
		if err := os.WriteFile(p, []byte(nc.kfJSON), 0o600); err != nil {
			panic(err)
		}
		// ReadKeyFile only parses; Decrypt validates the header first.
		stage, baseAddress := "read", ""
		kf, actualErr := wallet.ReadKeyFile(p)
		if actualErr == nil {
			stage = "decrypt"
			var ks *wallet.KeyStore
			ks, actualErr = kf.Decrypt(nc.password)
			if ks != nil {
				baseAddress = ks.BaseAddress.String()
				ks.Zeroize()
			}
		}
		if nc.expectOK && actualErr != nil {
			panic(fmt.Sprintf("case %s expected OK, got %v", nc.name, actualErr))
		}
		if !nc.expectOK && actualErr == nil {
			panic(fmt.Sprintf("case %s expected error, got nil", nc.name))
		}
		errMsg := ""
		if actualErr != nil {
			errMsg = actualErr.Error()
		}
		out.KeyFileNegativeCases = append(out.KeyFileNegativeCases, KeyFileNegativeVector{
			Name:        nc.name,
			Stage:       stage,
			Password:    nc.password,
			KeyFileJSON: nc.kfJSON,
			ExpectOK:    nc.expectOK,
			Error:       errMsg,
			BaseAddress: baseAddress,
		})
	}

	// Short-salt Argon2id keys (golang.org/x/crypto/argon2, the library go-zenon-v1 uses).
	// A keyfile with such a salt is refused before key derivation.
	argonSpec := Argon2Spec{
		Algorithm: "argon2id",
		Time:      wallet.Argon2Time,
		MemoryKiB: wallet.Argon2Memory,
		Threads:   wallet.Argon2Threads,
		KeyLen:    wallet.Argon2KeyLen,
	}
	out.ShortSaltArgon2Cases = []ShortSaltArgon2Vector{}
	shortSaltSpecs := []struct {
		name     string
		password string
		salt     []byte
	}{
		{"salt_0b_secret", "secret", []byte{}},
		{"salt_0b_empty_password", "", []byte{}},
		{"salt_1b_secret", "secret", []byte{0x42}},
		{"salt_4b_passphrase", "zenon-test-passphrase-123!", []byte{0x01, 0x02, 0x03, 0x04}},
		{"salt_7b_secret", "secret", []byte{1, 2, 3, 4, 5, 6, 7}},
	}
	for i, ss := range shortSaltSpecs {
		dk := argon2.IDKey([]byte(ss.password), ss.salt, argonSpec.Time, argonSpec.MemoryKiB, argonSpec.Threads, argonSpec.KeyLen)
		_, _, kfJSON := sealDeterministicKeyFile(baseEnt, ss.password, ss.salt, baseNonce, 1700000010+int64(i), must(types.ParseAddress(out.MnemWallets[0].BaseAddress)))
		p := filepath.Join(tmpDir, fmt.Sprintf("short-salt-%d.json", i))
		if err := os.WriteFile(p, []byte(kfJSON), 0o600); err != nil {
			panic(err)
		}
		kf, err := wallet.ReadKeyFile(p)
		if err != nil {
			panic(fmt.Sprintf("ReadKeyFile failed for short-salt %s: %v", ss.name, err))
		}
		if _, err := kf.Decrypt(ss.password); !errors.Is(err, wallet.ErrInvalidSaltLength) {
			panic(fmt.Sprintf("short-salt keyfile %s: %v", ss.name, err))
		}

		out.ShortSaltArgon2Cases = append(out.ShortSaltArgon2Cases, ShortSaltArgon2Vector{
			Name:          ss.name,
			Password:      ss.password,
			SaltHex:       toHex(ss.salt),
			SaltLen:       len(ss.salt),
			Argon2:        argonSpec,
			DerivedKeyHex: toHex(dk),
		})
	}

	return out
}
