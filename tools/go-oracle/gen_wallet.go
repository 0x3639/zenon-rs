package main

import (
	"bytes"
	"crypto/aes"
	"crypto/cipher"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"

	"github.com/ethereum/go-ethereum/common/hexutil"
	"github.com/tyler-smith/go-bip39"
	"golang.org/x/crypto/argon2"

	g "github.com/zenon-network/go-zenon/chain/genesis/mock"
	"github.com/zenon-network/go-zenon/common/crypto"
	"github.com/zenon-network/go-zenon/common/types"
	"github.com/zenon-network/go-zenon/wallet"
)

type WalletVectors struct {
	Meta                 VectorMeta                  `json:"meta"`
	DerivationFormat     string                      `json:"derivation_format"`
	FirstHardenedIndex   uint32                      `json:"first_hardened_index"`
	MnemWallets          []MnemonicWalletVector      `json:"mnemonic_wallets"`
	CustomPathCases      []CustomPathVector          `json:"custom_path_cases"`
	InvalidPathCases     []InvalidPathCase           `json:"invalid_path_cases"`
	EmptySeedError       string                      `json:"empty_seed_error"`
	MockGenesisKeyPairs  []MockKeyPairVector         `json:"mock_genesis_keypairs"`
	KeyFiles             []KeyFileVector             `json:"keyfiles"`
	KeyFileNegativeCases []KeyFileNegativeVector     `json:"keyfile_negative_cases"`
	ShortSaltArgon2Cases []ShortSaltArgon2Vector     `json:"short_salt_argon2_cases"`
}

type SignatureVector struct {
	Name            string  `json:"name"`
	MessageHex      string  `json:"message_hex"`
	SignatureHex    string  `json:"signature_hex"`
	VerifyValid     bool    `json:"verify_valid"`
	TamperedSigOk   bool    `json:"tampered_sig_valid"`
	TamperedMsgOk   bool    `json:"tampered_msg_valid"`
	BadPubKeyLenErr *string `json:"bad_pubkey_len_error"`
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

type MockKeyPairVector struct {
	Name          string `json:"name"`
	SeedHex       string `json:"seed_hex"`
	Index         uint32 `json:"index"`
	PublicKeyHex  string `json:"public_key_hex"`
	PrivateKeyHex string `json:"private_key_hex"`
	Address       string `json:"address"`
}

type Argon2Spec struct {
	Algorithm  string `json:"algorithm"`
	Time       uint32 `json:"time"`
	MemoryKiB  uint32 `json:"memory_kib"`
	Threads    uint8  `json:"threads"`
	KeyLen     uint32 `json:"key_len"`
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
	Stage       string `json:"stage"` // "read" or "decrypt"
	Password    string `json:"password,omitempty"`
	KeyFileJSON string `json:"keyfile_json"`
	ExpectOK    bool   `json:"expect_ok"`
	Error       string `json:"error,omitempty"`
}

type ShortSaltArgon2Vector struct {
	Name          string     `json:"name"`
	Password      string     `json:"password"`
	SaltHex       string     `json:"salt_hex"`
	SaltLen       int        `json:"salt_len"`
	Argon2        Argon2Spec `json:"argon2"`
	DerivedKeyHex string     `json:"derived_key_hex"`
}

// deterministicKeyFileJSON matches wallet.KeyFile's exact on-disk JSON schema
// (from wallet/keyfile.go & wallet/crypto.go & wallet/password.go) so it can be
// verified directly through wallet.ReadKeyFile + KeyFile.Decrypt.
type deterministicKeyFile struct {
	Path        string                  `json:"Path"`
	BaseAddress types.Address           `json:"baseAddress"`
	Crypto      deterministicCryptoPart `json:"crypto"`
	Version     int                     `json:"version"`
	Timestamp   int64                   `json:"timestamp"`
}

type deterministicCryptoPart struct {
	CipherName   string                 `json:"cipherName"`
	KDF          string                 `json:"kdf"`
	CipherData   hexutil.Bytes          `json:"cipherData"`
	AesNonce     hexutil.Bytes          `json:"nonce"`
	Argon2Params deterministicArgonPart `json:"argon2Params"`
}

type deterministicArgonPart struct {
	Salt hexutil.Bytes `json:"salt"`
}

func sealDeterministicKeyFile(entropy []byte, password string, salt []byte, nonce []byte, ts int64, baseAddr types.Address) (derivedKey, ciphertext []byte, jsonStr string) {
	derivedKey = argon2.IDKey([]byte(password), salt, 1, 64*1024, 4, 32)
	block, err := aes.NewCipher(derivedKey)
	if err != nil {
		panic(err)
	}
	gcm, err := cipher.NewGCM(block)
	if err != nil {
		panic(err)
	}
	ciphertext = gcm.Seal(nil, nonce, entropy, []byte("zenon"))
	kf := deterministicKeyFile{
		Path:        "",
		BaseAddress: baseAddr,
		Crypto: deterministicCryptoPart{
			CipherName: "aes-256-gcm",
			KDF:        "argon2.IDKey",
			CipherData: hexutil.Bytes(ciphertext),
			AesNonce:   hexutil.Bytes(nonce),
			Argon2Params: deterministicArgonPart{
				Salt: hexutil.Bytes(salt),
			},
		},
		Version:   1,
		Timestamp: ts,
	}
	b, err := json.MarshalIndent(kf, "", "    ")
	if err != nil {
		panic(err)
	}
	return derivedKey, ciphertext, string(b)
}

func generateWallet() *WalletVectors {
	out := &WalletVectors{
		Meta:               makeMeta("wallet"),
		DerivationFormat:   wallet.ZenonAccountPathFormat,
		FirstHardenedIndex: wallet.FirstHardenedIndex,
	}

	messages := []struct {
		name string
		msg  []byte
	}{
		{"empty", []byte{}},
		{"ascii_zenon", []byte("zenon")},
		{"sha3_digest", crypto.Hash([]byte("zenon-account-block-hash"))},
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
		mnemonic, err := bip39.NewMnemonic(entropy)
		if err != nil {
			panic(err)
		}
		seed := bip39.NewSeed(mnemonic, "")
		ks := &wallet.KeyStore{
			Entropy:  entropy,
			Seed:     seed,
			Mnemonic: mnemonic,
		}
		_, kp0, err := ks.DeriveForIndexPath(0)
		if err != nil {
			panic(err)
		}
		ks.BaseAddress = kp0.Address

		mw := MnemonicWalletVector{
			Name:        ent.name,
			EntropyHex:  ent.entropyHex,
			Mnemonic:    mnemonic,
			SeedHex:     toHex(seed),
			BaseAddress: ks.BaseAddress.String(),
		}

		for idx := uint32(0); idx <= 5; idx++ {
			path, kp, err := ks.DeriveForIndexPath(idx)
			if err != nil {
				panic(err)
			}
			// Cross-check FindAddress
			foundKP, foundIdx, err := ks.FindAddress(kp.Address)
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
					sig := kp.Sign(m.msg)
					ok, err := wallet.VerifySignature(kp.Public, m.msg, sig)
					if err != nil || !ok {
						panic("VerifySignature failed on valid sig")
					}
					tamperedSig := append([]byte(nil), sig...)
					tamperedSig[0] ^= 0x01
					tSigOk, _ := wallet.VerifySignature(kp.Public, m.msg, tamperedSig)

					tamperedMsg := append(append([]byte(nil), m.msg...), 0x00)
					tMsgOk, _ := wallet.VerifySignature(kp.Public, tamperedMsg, sig)

					_, badPubErr := wallet.VerifySignature(kp.Public[:31], m.msg, sig)
					acct.Signatures = append(acct.Signatures, SignatureVector{
						Name:            m.name,
						MessageHex:      toHex(m.msg),
						SignatureHex:    toHex(sig),
						VerifyValid:     ok,
						TamperedSigOk:   tSigOk,
						TamperedMsgOk:   tMsgOk,
						BadPubKeyLenErr: errStr(badPubErr),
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
		kp, err := wallet.DeriveForPath(cp.path, customSeed)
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
		_, err := wallet.DeriveForPath(ip.path, customSeed)
		if err == nil {
			panic(fmt.Sprintf("expected error for invalid path %q", ip.path))
		}
		out.InvalidPathCases = append(out.InvalidPathCases, InvalidPathCase{
			Name:  ip.name,
			Path:  ip.path,
			Error: err.Error(),
		})
	}

	// Empty seed error
	_, emptySeedErr := wallet.DeriveWithIndex(0, nil)
	if emptySeedErr == nil {
		panic("expected ErrInvalidSeed")
	}
	out.EmptySeedError = emptySeedErr.Error()

	// Mock genesis keypairs (verifies exact raw-seed SLIP-0010 derivation used across mock genesis & VM scenarios)
	mockSpecs := []struct {
		name    string
		seedHex string
		index   uint32
		kp      *wallet.KeyPair
	}{
		{"Spork", "01234567890123456789012345678900", 1, g.Spork},
		{"Pillar1", "01234567890123456789012345678901", 1, g.Pillar1},
		{"Pillar2", "01234567890123456789012345678901", 2, g.Pillar2},
		{"Pillar3", "01234567890123456789012345678901", 3, g.Pillar3},
		{"Pillar4", "01234567890123456789012345678901", 4, g.Pillar4},
		{"User1", "01234567890123456789012345678902", 1, g.User1},
		{"User2", "01234567890123456789012345678902", 2, g.User2},
		{"User3", "01234567890123456789012345678902", 3, g.User3},
		{"User4", "01234567890123456789012345678902", 4, g.User4},
		{"User5", "01234567890123456789012345678902", 5, g.User5},
		{"User6", "01234567890123456789012345678902", 6, g.User6},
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
		name       string
		walletIdx  int
		password   string
		saltHex    string
		nonceHex   string
		timestamp  int64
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
		baseAddr := types.ParseAddressPanic(mw.BaseAddress)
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
		if !bytes.Equal(ks.Entropy, entropy) || ks.Mnemonic != mw.Mnemonic || toHex(ks.Seed) != mw.SeedHex || ks.BaseAddress != baseAddr {
			panic(fmt.Sprintf("KeyFile.Decrypt roundtrip mismatch on %s", spec.name))
		}

		// Also verify real wallet.KeyStore.Encrypt -> Write -> ReadKeyFile -> Decrypt succeeds!
		encKF, err := ks.Encrypt(spec.password)
		if err != nil {
			panic(err)
		}
		encKF.Path = filepath.Join(tmpDir, fmt.Sprintf("kf-live-%d.json", i))
		if err := encKF.Write(); err != nil {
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
		ks.Zero()
		decLive.Zero()

		out.KeyFiles = append(out.KeyFiles, KeyFileVector{
			Name:          spec.name,
			Password:      spec.password,
			SaltHex:       spec.saltHex,
			DerivedKeyHex: toHex(derivedKey),
			NonceHex:      spec.nonceHex,
			AAD:           "zenon",
			Argon2: Argon2Spec{
				Algorithm: "argon2id",
				Time:      1,
				MemoryKiB: 64 * 1024,
				Threads:   4,
				KeyLen:    32,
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
	_, _, validJSON := sealDeterministicKeyFile(baseEnt, "correct", baseSalt, baseNonce, 1700000000, types.ParseAddressPanic(out.MnemWallets[0].BaseAddress))
	_, _, zeroAddrJSON := sealDeterministicKeyFile(baseEnt, "correct", baseSalt, baseNonce, 1700000000, types.ZeroAddress)
	_, _, wrongAddrJSON := sealDeterministicKeyFile(baseEnt, "correct", baseSalt, baseNonce, 1700000000, g.User1.Address)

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
	badNonce11JSON := mutateJSON(validJSON, func(m map[string]interface{}) { m["crypto"].(map[string]interface{})["nonce"] = "0x0102030405060708090a0b" })
	badNonce13JSON := mutateJSON(validJSON, func(m map[string]interface{}) { m["crypto"].(map[string]interface{})["nonce"] = "0x0102030405060708090a0b0c0d" })

	negCases := []struct {
		name     string
		stage    string
		password string
		kfJSON   string
		expectOK bool
	}{
		{"wrong_password", "decrypt", "wrong-pass", validJSON, false},
		{"zero_base_address_accepted", "decrypt", "correct", zeroAddrJSON, true},
		{"mismatched_base_address", "decrypt", "correct", wrongAddrJSON, false},
		{"invalid_version", "read", "", badVersionJSON, false},
		{"invalid_cipher", "read", "", badCipherJSON, false},
		{"invalid_kdf", "read", "", badKDFJSON, false},
		{"invalid_nonce_11_bytes", "read", "", badNonce11JSON, false},
		{"invalid_nonce_13_bytes", "read", "", badNonce13JSON, false},
	}

	for i, nc := range negCases {
		p := filepath.Join(tmpDir, fmt.Sprintf("neg-%d.json", i))
		if err := os.WriteFile(p, []byte(nc.kfJSON), 0o600); err != nil {
			panic(err)
		}
		var actualErr error
		if nc.stage == "read" {
			_, actualErr = wallet.ReadKeyFile(p)
		} else {
			kf, err := wallet.ReadKeyFile(p)
			if err != nil {
				panic(fmt.Sprintf("expected ReadKeyFile to pass for %s: %v", nc.name, err))
			}
			ks, err := kf.Decrypt(nc.password)
			actualErr = err
			if ks != nil {
				ks.Zero()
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
			Stage:       nc.stage,
			Password:    nc.password,
			KeyFileJSON: nc.kfJSON,
			ExpectOK:    nc.expectOK,
			Error:       errMsg,
		})
	}

	// Short-salt (< 8 bytes) Argon2id vectors via Go golang.org/x/crypto/argon2.IDKey (L7)
	// (Also verified end-to-end through wallet.ReadKeyFile + KeyFile.Decrypt.)
	argonSpec := Argon2Spec{
		Algorithm: "argon2id",
		Time:      1,
		MemoryKiB: 64 * 1024,
		Threads:   4,
		KeyLen:    32,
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
		// Verify Go wallet.ReadKeyFile + KeyFile.Decrypt accepts short salt end-to-end
		_, _, kfJSON := sealDeterministicKeyFile(baseEnt, ss.password, ss.salt, baseNonce, 1700000010+int64(i), types.ParseAddressPanic(out.MnemWallets[0].BaseAddress))
		p := filepath.Join(tmpDir, fmt.Sprintf("short-salt-%d.json", i))
		if err := os.WriteFile(p, []byte(kfJSON), 0o600); err != nil {
			panic(err)
		}
		kf, err := wallet.ReadKeyFile(p)
		if err != nil {
			panic(fmt.Sprintf("ReadKeyFile failed for short-salt %s: %v", ss.name, err))
		}
		ks, err := kf.Decrypt(ss.password)
		if err != nil || !bytes.Equal(ks.Entropy, baseEnt) {
			panic(fmt.Sprintf("Decrypt failed for short-salt %s: %v", ss.name, err))
		}
		ks.Zero()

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
