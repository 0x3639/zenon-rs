package main

import (
	"crypto/ed25519"
	"encoding/base64"

	"github.com/0x3639/go-zenon-v1/internal/common"
	"github.com/0x3639/go-zenon-v1/internal/crypto"
	"github.com/0x3639/go-zenon-v1/internal/genesis"
	"github.com/0x3639/go-zenon-v1/internal/types"
	"github.com/0x3639/go-zenon-v1/internal/wallet"
)

// The mock network fixture. go-zenon-v1 ships no mock genesis, so the inputs that every
// scenario vector was built on (identities, chain id 100, three registered pillars,
// fourteen fusions, one swap entry) are kept here unchanged.
const (
	mockGenesisTimestamp = 1000000000
	// Zexp is one whole coin in base units (10^8) for both ZNN and QSR.
	Zexp = 100000000

	legacyPillarType = 1
)

func mustHash(s string) types.Hash { return must(types.HexToHash(s)) }

// deriveMockKey derives m/44'/73404'/index' from the raw 16-byte seed (no BIP-39 step).
func deriveMockKey(index uint32, seedHex string) *wallet.KeyPair {
	key := must(crypto.DeriveZenonKey(mustHex(seedHex), index))
	pub, priv := key.Ed25519KeyPair()
	return &wallet.KeyPair{Public: pub, Private: priv, Address: types.PubKeyToAddress(pub)}
}

// mustSign returns a 64-byte Ed25519 signature by kp over msg.
func mustSign(kp *wallet.KeyPair, msg []byte) []byte {
	sig := must(kp.Sign(msg))
	return append(make([]byte, 0, ed25519.SignatureSize), sig[:]...)
}

const (
	mockSporkSeed  = "01234567890123456789012345678900"
	mockPillarSeed = "01234567890123456789012345678901"
	mockUserSeed   = "01234567890123456789012345678902"
)

var (
	// Secp* are the secp256k1 keys of the legacy-pillar and swap messages; Secp1KeyIdHex
	// owns the genesis swap entry and the legacy-pillar entry.
	Secp1PrvKey    = mustHex("7e412f0a36c21518519013a0f9b498f6bbd36b4c9861573e0662680d06cd2a40")
	Secp1PubKeyB64 = base64.StdEncoding.EncodeToString(mustHex("047306c325fa7216723bee068c0f2ba1438217c22a0736df41434ac32ba38c04f55c8e3ef9be61377f191016df05ab0fcca8a0b9b505371101c460c59aeede6ab6"))
	Secp1KeyIdHex  = "c955c2b650452d670179068995a51132463e2d13f7519d64ff283af99dd14b43"

	Secp2PrvKey    = mustHex("d7ef0ace1c32429605291c09fe4fb3c3dc7dde472e203b29c0911e199713c66e")
	Secp2PubKeyB64 = base64.StdEncoding.EncodeToString(mustHex("047e21bcfbb9bba1da40e373922d8a14c19d11bd3b58eb0c2700f29655e389e70c9291e32d929b54ae6efc04ad3e3a82c1ebd8222ccc0e29ea1c4c3fb97f80f4fe"))

	Spork   = deriveMockKey(1, mockSporkSeed)
	Pillar1 = deriveMockKey(1, mockPillarSeed)
	Pillar2 = deriveMockKey(2, mockPillarSeed)
	Pillar3 = deriveMockKey(3, mockPillarSeed)
	Pillar4 = deriveMockKey(4, mockPillarSeed)
	Pillar5 = deriveMockKey(5, mockPillarSeed)
	Pillar6 = deriveMockKey(6, mockPillarSeed)
	Pillar7 = deriveMockKey(7, mockPillarSeed)
	Pillar8 = deriveMockKey(8, mockPillarSeed)

	User1  = deriveMockKey(1, mockUserSeed)
	User2  = deriveMockKey(2, mockUserSeed)
	User3  = deriveMockKey(3, mockUserSeed)
	User4  = deriveMockKey(4, mockUserSeed)
	User5  = deriveMockKey(5, mockUserSeed)
	User6  = deriveMockKey(6, mockUserSeed)
	User7  = deriveMockKey(7, mockUserSeed)
	User8  = deriveMockKey(8, mockUserSeed)
	User9  = deriveMockKey(9, mockUserSeed)
	User10 = deriveMockKey(10, mockUserSeed)

	Pillar1Name = "TEST-pillar-1"
	Pillar2Name = "TEST-pillar-cool"
	Pillar3Name = "TEST-pillar-znn"
	Pillar4Name = "TEST-pillar-wewe"
	Pillar5Name = "TEST-pillar-zumba"
	Pillar6Name = "TEST-pillar-6-quasar"
	Pillar7Name = "TEST-pillar-community-7"
	Pillar8Name = "TEST-pillar-eight-eclipse"

	// PillarKeys lists every key that may be elected as producer on the mock network.
	PillarKeys = []*wallet.KeyPair{Pillar1, Pillar2, Pillar3, Pillar4, Pillar5, Pillar6, Pillar7, Pillar8}

	// AllKeyPairs resolves any fixture address back to its signing key.
	AllKeyPairs = []*wallet.KeyPair{
		Pillar1, Pillar2, Pillar3, Pillar4, Pillar5, Pillar6, Pillar7, Pillar8,
		User1, User2, User3, User4, User5, User6, User7, User8, User9, User10,
		Spork,
	}
)

// mockGenesisConfig returns a fresh copy of the mock network's genesis configuration.
func mockGenesisConfig() *genesis.GenesisConfig {
	return &genesis.GenesisConfig{
		ChainIdentifier:     100,
		ExtraData:           "This is the genesis config used for testing",
		GenesisTimestampSec: mockGenesisTimestamp,
		SporkAddress:        &Spork.Address,
		PillarConfig: &genesis.PillarGenesisConfig{
			Pillars: []*genesis.PillarGenesisInfo{
				{

					Name:                         Pillar1Name,
					BlockProducingAddress:        Pillar1.Address,
					StakeAddress:                 Pillar1.Address,
					RewardWithdrawAddress:        Pillar1.Address,
					Amount:                       common.FromUint64(genesis.PillarStakeAmount),
					RegistrationTime:             mockGenesisTimestamp,
					RevokeTime:                   0,
					GiveBlockRewardPercentage:    0,
					GiveDelegateRewardPercentage: 100,
					PillarType:                   legacyPillarType,
				},
				{

					Name:                         Pillar2Name,
					BlockProducingAddress:        Pillar2.Address,
					StakeAddress:                 Pillar2.Address,
					RewardWithdrawAddress:        Pillar2.Address,
					Amount:                       common.FromUint64(genesis.PillarStakeAmount),
					RegistrationTime:             mockGenesisTimestamp,
					RevokeTime:                   0,
					GiveBlockRewardPercentage:    0,
					GiveDelegateRewardPercentage: 100,
					PillarType:                   legacyPillarType,
				},
				{
					Name:                         Pillar3Name,
					BlockProducingAddress:        Pillar3.Address,
					StakeAddress:                 Pillar3.Address,
					RewardWithdrawAddress:        Pillar3.Address,
					Amount:                       common.FromUint64(genesis.PillarStakeAmount),
					RegistrationTime:             mockGenesisTimestamp,
					RevokeTime:                   0,
					GiveBlockRewardPercentage:    0,
					GiveDelegateRewardPercentage: 100,
					PillarType:                   legacyPillarType,
				},
			},
			Delegations: []*genesis.DelegationGenesisInfo{
				{Name: Pillar1Name, Backer: Pillar1.Address},
				{Name: Pillar2Name, Backer: Pillar2.Address},
				{Name: Pillar3Name, Backer: Pillar3.Address},
				{Name: Pillar1Name, Backer: User1.Address},
				{Name: Pillar1Name, Backer: User2.Address},
				{Name: Pillar2Name, Backer: User3.Address},
				{Name: Pillar3Name, Backer: User4.Address},
				{Name: Pillar3Name, Backer: User5.Address},
			},
			LegacyPillars: []*genesis.LegacyPillarGenesisInfo{
				{
					KeyIdHash:   mustHash(Secp1KeyIdHex),
					PillarCount: 3,
				},
			},
		},
		TokenConfig: &genesis.TokenGenesisConfig{
			Tokens: []*genesis.TokenGenesisInfo{
				{

					Owner:         types.PillarContract,
					TokenName:     "Zenon Coin",
					TokenSymbol:   "ZNN",
					TokenDomain:   "zenon.network",
					TotalSupply:   common.FromUint64(19500000000000),
					MaxSupply:     common.FromUint64(4611686018427387903),
					Decimals:      8,
					IsMintable:    true,
					IsBurnable:    true,
					IsUtility:     true,
					TokenStandard: types.ZnnTokenStandard,
				},
				{

					Owner:         types.StakeContract,
					TokenName:     "QuasarCoin",
					TokenSymbol:   "QSR",
					TokenDomain:   "zenon.network",
					TotalSupply:   common.FromUint64(180550000000000),
					MaxSupply:     common.FromUint64(4611686018427387903),
					Decimals:      8,
					IsMintable:    true,
					IsBurnable:    true,
					IsUtility:     true,
					TokenStandard: types.QsrTokenStandard,
				},
			},
		},
		PlasmaConfig: &genesis.PlasmaGenesisConfig{
			Fusions: []*genesis.FusionGenesisInfo{
				{

					Owner:            User1.Address,
					Amount:           common.FromUint64(10000 * Zexp),
					ExpirationHeight: 0,
					Beneficiary:      Pillar1.Address,
				},
				{

					Owner:            User1.Address,
					Amount:           common.FromUint64(10000 * Zexp),
					ExpirationHeight: 0,
					Beneficiary:      Pillar2.Address,
				},
				{

					Owner:            User1.Address,
					Amount:           common.FromUint64(10000 * Zexp),
					ExpirationHeight: 0,
					Beneficiary:      Pillar3.Address,
				},
				{

					Owner:            User1.Address,
					Amount:           common.FromUint64(10000 * Zexp),
					ExpirationHeight: 0,
					Beneficiary:      Pillar4.Address,
				},
				{

					Owner:            User1.Address,
					Amount:           common.FromUint64(10000 * Zexp),
					ExpirationHeight: 0,
					Beneficiary:      Pillar5.Address,
				},
				{

					Owner:            User1.Address,
					Amount:           common.FromUint64(10000 * Zexp),
					ExpirationHeight: 0,
					Beneficiary:      Pillar6.Address,
				},
				{

					Owner:            User1.Address,
					Amount:           common.FromUint64(10000 * Zexp),
					ExpirationHeight: 0,
					Beneficiary:      Pillar7.Address,
				},
				{

					Owner:            User1.Address,
					Amount:           common.FromUint64(10000 * Zexp),
					ExpirationHeight: 0,
					Beneficiary:      Pillar8.Address,
				},
				{

					Owner:            User1.Address,
					Amount:           common.FromUint64(10000 * Zexp),
					ExpirationHeight: 0,
					Beneficiary:      Spork.Address,
				},
				{

					Owner:            User1.Address,
					Amount:           common.FromUint64(10000 * Zexp),
					Id:               mustHash("117613e734b6cb0fd7b7583f5b0e863a3f0c856cd32fa36f1b60b464d068c5a6"),
					ExpirationHeight: 0,
					Beneficiary:      User1.Address,
				},
				{

					Owner:            User2.Address,
					Amount:           common.FromUint64(10000 * Zexp),
					Id:               mustHash("3d3179e499f839b47c60216b57f79e41264d408e2f21aa6f5462f25d5e094924"),
					ExpirationHeight: 0,
					Beneficiary:      User2.Address,
				},
				{

					Owner:            User3.Address,
					Amount:           common.FromUint64(10000 * Zexp),
					ExpirationHeight: 0,
					Beneficiary:      User3.Address,
				},
				{

					Owner:            User4.Address,
					Amount:           common.FromUint64(10000 * Zexp),
					ExpirationHeight: 0,
					Beneficiary:      User4.Address,
				},
				{

					Owner:            User5.Address,
					Amount:           common.FromUint64(10000 * Zexp),
					ExpirationHeight: 0,
					Beneficiary:      User5.Address,
				},
			},
		},
		GenesisBlocks: []*genesis.GenesisBlockConfig{
			{
				Address: types.PillarContract,
				BalanceList: map[types.ZenonTokenStandard]common.Uint256{
					types.ZnnTokenStandard: common.FromUint64(3 * 15000 * Zexp),
				},
			},
			{
				Address: types.PlasmaContract,
				BalanceList: map[types.ZenonTokenStandard]common.Uint256{
					types.QsrTokenStandard: common.FromUint64(14 * 10000 * Zexp),
				},
			},
			{
				Address: Pillar1.Address,
				BalanceList: map[types.ZenonTokenStandard]common.Uint256{
					types.ZnnTokenStandard: common.FromUint64(1000 * Zexp),
				},
			},
			{
				Address: Pillar2.Address,
				BalanceList: map[types.ZenonTokenStandard]common.Uint256{
					types.ZnnTokenStandard: common.FromUint64(1000 * Zexp),
				},
			},
			{
				Address: Pillar3.Address,
				BalanceList: map[types.ZenonTokenStandard]common.Uint256{
					types.ZnnTokenStandard: common.FromUint64(1000 * Zexp),
				},
			},
			{
				Address: Pillar4.Address,
				BalanceList: map[types.ZenonTokenStandard]common.Uint256{
					types.ZnnTokenStandard: common.FromUint64(16000 * Zexp),
					types.QsrTokenStandard: common.FromUint64(200000 * Zexp),
				},
			},
			{
				Address: Pillar5.Address,
				BalanceList: map[types.ZenonTokenStandard]common.Uint256{
					types.ZnnTokenStandard: common.FromUint64(16000 * Zexp),
					types.QsrTokenStandard: common.FromUint64(200000 * Zexp),
				},
			},
			{
				Address: Pillar6.Address,
				BalanceList: map[types.ZenonTokenStandard]common.Uint256{
					types.ZnnTokenStandard: common.FromUint64(16000 * Zexp),
					types.QsrTokenStandard: common.FromUint64(200000 * Zexp),
				},
			},
			{
				Address: Pillar7.Address,
				BalanceList: map[types.ZenonTokenStandard]common.Uint256{
					types.ZnnTokenStandard: common.FromUint64(16000 * Zexp),
					types.QsrTokenStandard: common.FromUint64(200000 * Zexp),
				},
			},
			{
				Address: Pillar8.Address,
				BalanceList: map[types.ZenonTokenStandard]common.Uint256{
					types.ZnnTokenStandard: common.FromUint64(16000 * Zexp),
					types.QsrTokenStandard: common.FromUint64(200000 * Zexp),
				},
			},
			{
				Address: User1.Address,
				BalanceList: map[types.ZenonTokenStandard]common.Uint256{
					types.ZnnTokenStandard: common.FromUint64(12000 * Zexp),
					types.QsrTokenStandard: common.FromUint64(120000 * Zexp),
				},
			},
			{
				Address: User2.Address,
				BalanceList: map[types.ZenonTokenStandard]common.Uint256{
					types.ZnnTokenStandard: common.FromUint64(8000 * Zexp),
					types.QsrTokenStandard: common.FromUint64(80000 * Zexp),
				},
			},
			{
				Address: User3.Address,
				BalanceList: map[types.ZenonTokenStandard]common.Uint256{
					types.ZnnTokenStandard: common.FromUint64(1000 * Zexp),
					types.QsrTokenStandard: common.FromUint64(10000 * Zexp),
				},
			},
			{
				Address: User4.Address,
				BalanceList: map[types.ZenonTokenStandard]common.Uint256{
					types.ZnnTokenStandard: common.FromUint64(500 * Zexp),
					types.QsrTokenStandard: common.FromUint64(500 * Zexp),
				},
			},
			{
				Address: User5.Address,
				BalanceList: map[types.ZenonTokenStandard]common.Uint256{
					types.ZnnTokenStandard: common.FromUint64(500 * Zexp),
					types.QsrTokenStandard: common.FromUint64(5000 * Zexp),
				},
			},
			{
				Address: Spork.Address,
				BalanceList: map[types.ZenonTokenStandard]common.Uint256{
					types.ZnnTokenStandard: common.FromUint64(45000 * Zexp),
					types.QsrTokenStandard: common.FromUint64(450000 * Zexp),
				},
			},
		},
		SwapConfig: &genesis.SwapGenesisConfig{
			Entries: []*genesis.SwapGenesisEntry{
				{
					KeyIdHash: mustHash(Secp1KeyIdHex),
					Znn:       common.FromUint64(15000 * Zexp),
					Qsr:       common.FromUint64(150000 * Zexp),
				},
			},
		},
	}
}
