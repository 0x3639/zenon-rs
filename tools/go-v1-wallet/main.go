// Command gen-wallet-v1 writes the wallet vectors consumed by
// crates/zenon-wallet/tests/go_v1_parity.rs. It imports go-zenon-v1 internal
// packages, so run.sh copies it into an exported go-zenon-v1 tree to run it.
package main

import (
	"crypto/aes"
	"crypto/cipher"
	_ "embed"
	"encoding/hex"
	"encoding/json"
	"os"
	"path/filepath"
	"regexp"
	"strings"

	"golang.org/x/crypto/argon2"

	"github.com/0x3639/go-zenon-v1/internal/crypto"
	"github.com/0x3639/go-zenon-v1/internal/types"
	"github.com/0x3639/go-zenon-v1/internal/wallet"
)

const (
	mnemonic = "abstract affair idle position alien fluid board ordinary exist afraid chapter wood wood guide sun walnut crew perfect place firm poverty model side million"
	password = "devnet"
)

var (
	salt  = []byte("0123456789abcdef")
	nonce = []byte{0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11}
)

// The vectors of the original go-zenon. go-zenon-v1 refuses the same bad keyfiles, with other texts.
//
//go:embed wallet.json
var goZenonVectors []byte

type keyFileCase struct {
	Name     string          `json:"name"`
	Password string          `json:"password"`
	KeyFile  json.RawMessage `json:"keyfile"`
	// Address of index 0, or Error, from ReadKeyFile followed by Decrypt.
	BaseAddress string `json:"base_address"`
	Error       string `json:"error"`
}

type indexCase struct {
	Index   uint32 `json:"index"`
	Address string `json:"address"`
	Error   string `json:"error"`
}

type cleanCase struct {
	Path  string `json:"path"`
	Clean string `json:"clean"`
}

type writeCase struct {
	// Path below an empty directory; %DIR% in Written stands for that directory.
	Path    string `json:"path"`
	Written string `json:"written"`
}

type pathCase struct {
	Path string `json:"path"`
	Seed string `json:"seed"`
	// Private and public key, or Error.
	Private string `json:"private"`
	Public  string `json:"public"`
	Error   string `json:"error"`
}

type mnemonicCase struct {
	Mnemonic string `json:"mnemonic"`
	Entropy  string `json:"entropy"`
	Error    string `json:"error"`
}

type entropyCase struct {
	Entropy  string `json:"entropy"`
	Mnemonic string `json:"mnemonic"`
	Error    string `json:"error"`
}

type verifyCase struct {
	Public    string `json:"public"`
	Signature string `json:"signature"`
	Valid     bool   `json:"valid"`
}

type writeErrorCase struct {
	Path  string `json:"path"`
	Error string `json:"error"`
}

var tempName = regexp.MustCompile(`\.keyfile-\d+\.tmp`)

func must(err error) {
	if err != nil {
		panic(err)
	}
}

func text(err error) string {
	if err == nil {
		return ""
	}
	return err.Error()
}

func seal(entropy []byte) wallet.HexBytes {
	block, err := aes.NewCipher(argon2.IDKey([]byte(password), salt, 1, 65536, 4, 32))
	must(err)
	gcm, err := cipher.NewGCM(block)
	must(err)
	return gcm.Seal(nil, nonce, entropy, []byte("zenon"))
}

func main() {
	dir, err := os.MkdirTemp("", "wallet")
	must(err)
	defer os.RemoveAll(dir)

	ks, err := wallet.NewKeyStoreFromMnemonic(mnemonic)
	must(err)
	valid := wallet.KeyFile{
		BaseAddress: ks.BaseAddress,
		Crypto: wallet.CryptoData{
			CipherName: "aes-256-gcm", KDF: "argon2.IDKey", CipherData: seal(ks.Entropy), Nonce: nonce,
			Argon2Params: wallet.Argon2Params{Salt: salt},
		},
		Version: 1, Timestamp: 1700000000,
	}

	var keyFiles []keyFileCase
	addJSON := func(name, password string, raw []byte) {
		path := filepath.Join(dir, "keyfile")
		must(os.WriteFile(path, raw, 0o600))
		c := keyFileCase{Name: name, Password: password, KeyFile: raw}
		loaded, err := wallet.ReadKeyFile(path)
		must(err)
		got, err := loaded.Decrypt(password)
		if c.Error = text(err); err == nil {
			c.BaseAddress = got.BaseAddress.String()
		}
		keyFiles = append(keyFiles, c)
	}
	add := func(name, password string, kf wallet.KeyFile) {
		raw, err := json.Marshal(&kf)
		must(err)
		addJSON(name, password, raw)
	}
	add("valid", password, valid)
	add("wrong password", "wrong", valid)
	add("empty password", "", valid)

	changes := []struct {
		name  string
		apply func(*wallet.KeyFile)
	}{
		{"version 0", func(kf *wallet.KeyFile) { kf.Version = 0 }},
		{"cipher", func(kf *wallet.KeyFile) { kf.Crypto.CipherName = "aes-128-ctr" }},
		{"kdf", func(kf *wallet.KeyFile) { kf.Crypto.KDF = "scrypt" }},
		{"nonce 11", func(kf *wallet.KeyFile) { kf.Crypto.Nonce = nonce[:11] }},
		{"salt 8", func(kf *wallet.KeyFile) { kf.Crypto.Argon2Params.Salt = salt[:8] }},
		{"cipherData 15", func(kf *wallet.KeyFile) { kf.Crypto.CipherData = kf.Crypto.CipherData[:15] }},
		{"baseAddress", func(kf *wallet.KeyFile) { kf.BaseAddress = types.PillarContract }},
	}
	// Every pair shows which of two problems is reported.
	for i, a := range changes {
		kf := valid
		a.apply(&kf)
		add(a.name, password, kf)
		add(a.name+", wrong password", "wrong", kf)
		for _, b := range changes[i+1:] {
			both := kf
			b.apply(&both)
			add(a.name+", "+b.name, password, both)
		}
	}

	for _, version := range []int{-1, 2} {
		kf := valid
		kf.Version = version
		add("another version", password, kf)
	}
	for _, name := range []string{"", "AES-256-GCM"} {
		kf := valid
		kf.Crypto.CipherName = name
		add("another cipher name", password, kf)
		kf = valid
		kf.Crypto.KDF = name
		add("another kdf name", password, kf)
	}
	for _, n := range []int{0, 1, 13, 16} {
		kf := valid
		kf.Crypto.Nonce = make([]byte, n)
		add("nonce length", password, kf)
	}
	for _, n := range []int{0, 7, 15, 17, 32} {
		kf := valid
		kf.Crypto.Argon2Params.Salt = []byte(strings.Repeat("s", n))
		add("salt length", password, kf)
	}
	for _, n := range []int{0, 1, 16, 47} {
		kf := valid
		kf.Crypto.CipherData = kf.Crypto.CipherData[:n]
		add("cipherData length", password, kf)
	}
	zero := valid
	zero.BaseAddress = types.ZeroAddress
	add("no baseAddress", password, zero)
	for _, n := range []int{0, 12, 15, 16, 17, 20, 24, 28, 31, 33, 36} {
		kf := zero
		kf.Crypto.CipherData = seal(ks.Entropy[:min(n, 32)])
		if n > 32 {
			kf.Crypto.CipherData = seal(append(append([]byte{}, ks.Entropy...), make([]byte, n-32)...))
		}
		add("entropy length", password, kf)
	}

	var goZenon struct {
		Cases []struct {
			Name     string `json:"name"`
			Password string `json:"password"`
			KeyFile  string `json:"keyfile_json"`
		} `json:"keyfile_negative_cases"`
	}
	must(json.Unmarshal(goZenonVectors, &goZenon))
	for _, c := range goZenon.Cases {
		addJSON("go-zenon "+c.Name, c.Password, []byte(c.KeyFile))
	}

	var indexes []indexCase
	for _, i := range []uint32{0, 1, 127, 1<<31 - 1, 1 << 31, 1<<32 - 1} {
		c := indexCase{Index: i}
		kp, err := ks.DeriveForIndexPath(i)
		if c.Error = text(err); err == nil {
			c.Address = kp.Address.String()
		}
		indexes = append(indexes, c)
	}

	var paths []pathCase
	for _, seed := range [][]byte{nil, ks.Seed} {
		for _, p := range []string{
			"", "m", "m/", "M/0'", "x", "/0'", "0'", " m/0'", "m/44'/73404'/0'", "m/44h/73404H/1'", "m/0'/", "m//0'",
			"m/'", "m/h", "m/0", "m/0/1'", "m/x", "m/x'", "m/0''", "m/0h'", "m/01'", "m/+1'", "m/-1'", "m/1_0'", "m/0x1'",
			"m/ 0'", "m/0' ", "m/0'\n", "m/\u0663'", "m/0\u2019", "m/2147483647'", "m/2147483648'", "m/4294967295'",
			"m/4294967296'", "m/99999999999999999999'", "m/99999999999999999999", "m/0'/1/x'", "m/0'/x'/1",
		} {
			c := pathCase{Path: p, Seed: hex.EncodeToString(seed)}
			key, err := crypto.DeriveSLIP0010Path(seed, p)
			if c.Error = text(err); err == nil {
				pub, priv := key.Ed25519KeyPair()
				c.Private, c.Public = hex.EncodeToString(priv), hex.EncodeToString(pub)
			}
			paths = append(paths, c)
		}
	}

	var entropies []entropyCase
	var mnemonics []mnemonicCase
	addMnemonic := func(words string) {
		c := mnemonicCase{Mnemonic: words}
		entropy, err := crypto.MnemonicToEntropy(words)
		c.Error, c.Entropy = text(err), hex.EncodeToString(entropy)
		mnemonics = append(mnemonics, c)
	}
	for _, n := range []int{0, 1, 15, 16, 17, 18, 20, 24, 28, 32, 33, 36} {
		entropy := append(append([]byte{}, ks.Entropy...), 1, 2, 3, 4)[:n]
		words, err := crypto.EntropyToMnemonic(entropy)
		entropies = append(entropies, entropyCase{hex.EncodeToString(entropy), words, text(err)})
		if err == nil {
			addMnemonic(words)
		}
	}
	eleven := strings.Repeat("abandon ", 11)
	for _, words := range []string{
		"", " ", "abandon", eleven, eleven + "about", eleven + "abandon", eleven + "About", eleven + "nonsense", eleven + "abou",
		eleven + "about about", eleven + "nonsense about", eleven + "about abandon abandon", strings.Repeat("abandon ", 24),
		strings.Repeat("abandon ", 23) + "art", strings.Repeat("abandon ", 27), strings.Repeat("nonsense ", 27),
		"nonsense " + strings.Repeat("abandon ", 11), "\t" + strings.ReplaceAll(eleven, " ", "\n\v\f\r") + "about\n",
		strings.ReplaceAll(eleven, " ", "\u00a0\u0085\u1680\u2003\u2028\u2029\u202f\u205f\u3000") + "about",
		eleven + "\u200babout", eleven + "\ufeffabout", strings.ReplaceAll(eleven, " ", ",") + "about",
	} {
		addMnemonic(words)
	}

	var verifies []verifyCase
	message := []byte("zenon")
	kp0, err := ks.DeriveForIndexPath(0)
	must(err)
	signature, err := kp0.Sign(message)
	must(err)
	for _, lengths := range [][2]int{{32, 64}, {31, 64}, {0, 64}, {33, 64}, {32, 63}, {32, 0}, {32, 65}, {31, 63}, {0, 0}} {
		pub, sig := append(append([]byte{}, kp0.Public...), 0)[:lengths[0]], append(signature[:], 0)[:lengths[1]]
		verifies = append(verifies, verifyCase{hex.EncodeToString(pub), hex.EncodeToString(sig), crypto.VerifyEd25519(pub, message, sig)})
	}
	_, privateLengthErr := crypto.SignEd25519(kp0.Private[:32], message)

	var cleans []cleanCase
	for _, p := range []string{
		"", ".", "./", "..", "../..", "/", "//", "/..", "/../a", "a", "a/", "a//b", "./a", "a/.", "a/..", "a/../..",
		"a/../../b", "../a/../b", "/a/b/../../..", "/a/./b//c/", "a/b/../c", "~/a", "a/...", "/.a/..b", "é/../b",
	} {
		cleans = append(cleans, cleanCase{p, filepath.Clean(p)})
	}

	var writes []writeCase
	for i, p := range []string{"a", "sub/dir/b", "sub//c", "missing/../d", "./e/../f"} {
		root := filepath.Join(dir, "w", hex.EncodeToString([]byte{byte(i)}))
		must(os.MkdirAll(root, 0o700))
		kf := valid
		must(kf.Write(root + "/" + p))
		var files []string
		must(filepath.WalkDir(root, func(path string, d os.DirEntry, err error) error {
			if err == nil && !d.IsDir() {
				files = append(files, path)
			}
			return err
		}))
		if len(files) != 1 {
			panic(files)
		}
		raw, err := os.ReadFile(files[0])
		must(err)
		writes = append(writes, writeCase{p, strings.ReplaceAll(string(raw), root, "%DIR%")})
	}

	// go_v1_parity.rs prepares the same directory.
	root := filepath.Join(dir, "e")
	must(os.MkdirAll(filepath.Join(root, "dir"), 0o700))
	must(os.WriteFile(filepath.Join(root, "file"), nil, 0o600))
	must(os.Mkdir(filepath.Join(root, "read-only"), 0o500))
	var writeErrors []writeErrorCase
	for _, p := range []string{
		"dir", "dir/", "dir/../dir/.", "file/x", "file/x/y", "read-only/x", "read-only/x/y", strings.Repeat("n", 256),
	} {
		kf := valid
		err := kf.Write(root + "/" + p)
		message := tempName.ReplaceAllString(strings.ReplaceAll(err.Error(), root, "%DIR%"), ".keyfile-%N%.tmp")
		writeErrors = append(writeErrors, writeErrorCase{p, message})
	}

	locked := wallet.KeyStore{}
	_, deriveErr := locked.DeriveForIndexPath(0)
	_, encryptErr := locked.Encrypt(password)
	_, _, findErr := ks.FindAddress(types.PillarContract, 0)

	enc := json.NewEncoder(os.Stdout)
	enc.SetIndent("", " ")
	must(enc.Encode(map[string]any{
		"commit":               os.Getenv("GO_ZENON_V1_COMMIT"),
		"mnemonic":             mnemonic,
		"keyfiles":             keyFiles,
		"indexes":              indexes,
		"clean_paths":          cleans,
		"writes":               writes,
		"write_errors":         writeErrors,
		"locked_derive_error":  text(deriveErr),
		"locked_encrypt_error": text(encryptErr),
		"find_address_error":   text(findErr),
		"paths":                paths,
		"entropies":            entropies,
		"mnemonics":            mnemonics,
		"verifies":             verifies,
		"private_length_error": text(privateLengthErr),
	}))
}
