//! Sentinel error values returned by the VM, supervisor, and embedded contracts.
//!
//! 1:1 port of Go `vm/constants/errors.go`. Every error message matches Go character-for-character.

/// Sentinel VM and embedded-contract errors matching Go `vm/constants/errors.go`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum VmError {
    #[error("supervisor - VM panic")]
    VmRunPanic,
    #[error("auto-received block has different changes-hash")]
    AutoReceiveChangesHashMismatch,
    #[error("auto-received block has different hash")]
    AutoReceiveHashMismatch,

    #[error("nothing to withdraw")]
    NothingToWithdraw,
    #[error("not enough deposited Qsr")]
    NotEnoughDepositedQsr,
    #[error("invalid token or amount")]
    InvalidTokenOrAmount,
    #[error("not a contract address")]
    NotContractAddress,
    #[error("contract doesn't exist")]
    ContractDoesntExist,
    #[error("method not found in the abi")]
    ContractMethodNotFound,
    #[error("data non existent")]
    DataNonExistent,
    #[error("invalid unpack method data")]
    UnpackError,
    #[error("insufficient balance for transfer")]
    InsufficientBalance,
    #[error("address cannot call this method")]
    PermissionDenied,
    #[error("invalid arguments")]
    InvalidArguments,
    #[error("invalid b64 decode")]
    InvalidB64Decode,
    #[error("forbidden parameter")]
    ForbiddenParam,
    #[error("not enough slots left")]
    NotEnoughSlots,

    #[error("entry is not expired")]
    ReclaimNotDue,
    #[error("invalid expiration time")]
    InvalidExpirationTime,
    #[error("expired")]
    Expired,

    #[error("last update was too recent")]
    UpdateTooRecent,
    #[error("epoch update was too recent")]
    EpochUpdateTooRecent,

    #[error("accelerator period ended")]
    AcceleratorEnded,
    #[error("invalid accelerator funds")]
    AcceleratorInvalidFunds,
    #[error("invalid description")]
    InvalidDescription,

    #[error("invalid name")]
    InvalidName,
    #[error("name or producing address not unique")]
    NotUnique,
    #[error("pillar is not active")]
    NotActive,

    #[error("there is another token with the same id")]
    IdNotUnique,
    #[error("invalid token name/symbol/domain/decimals")]
    TokenInvalidText,
    #[error("invalid token total/max supply")]
    TokenInvalidAmount,

    #[error("staking period still active")]
    RevokeNotDue,
    #[error("stake entry is already revoked")]
    StakeAlreadyRevoked,
    #[error("invalid staking period")]
    InvalidStakingPeriod,

    #[error("plasma limit for account-block reached")]
    BlockPlasmaLimitReached,
    #[error("not enough plasma on account")]
    NotEnoughPlasma,
    #[error("not enough TotalPlasma provided for account-block (PoW + Fused)")]
    NotEnoughTotalPlasma,

    #[error("invalid swap code")]
    InvalidSwapCode,
    #[error("invalid secp256k1 signature")]
    InvalidSignature,

    #[error("sentinel is already revoked")]
    AlreadyRevoked,
    #[error("sentinel is already registered")]
    AlreadyRegistered,

    #[error("spork is already activated")]
    AlreadyActivated,

    #[error("invalid hash type")]
    InvalidHashType,
    #[error("invalid hash digest")]
    InvalidHashDigest,
    #[error("invalid preimage")]
    InvalidPreimage,

    #[error("invalid point type")]
    InvalidPointType,
    #[error("invalid point lock")]
    InvalidPointLock,
    #[error("invalid signature")]
    InvalidPointSignature,
    #[error("invalid scalar")]
    InvalidPointScalar,
    #[error("invalid destination")]
    InvalidDestination,

    #[error("reclaim signature required")]
    ReclaimSignatureRequired,
    #[error("no reclaim lock")]
    NoReclaimLock,

    #[error("unknown network")]
    UnknownNetwork,
    #[error("invalid destination address")]
    InvalidToAddress,
    #[error("bridge info is not initialized")]
    BridgeNotInitialized,
    #[error("orchestrator info is not initialized")]
    OrchestratorNotInitialized,
    #[error("token not bridgeable")]
    TokenNotBridgeable,
    #[error("sender is not a guardian")]
    NotGuardian,
    #[error("token not redeemable")]
    TokenNotRedeemable,
    #[error("bridge is halted")]
    BridgeHalted,
    #[error("invalid redeem period")]
    InvalidRedeemPeriod,
    #[error("invalid request")]
    InvalidRedeemRequest,
    #[error("invalid transaction hash")]
    InvalidTransactionHash,
    #[error("invalid network name")]
    InvalidNetworkName,
    #[error("invalid contract address")]
    InvalidContractAddress,
    #[error("invalid token standard or token address")]
    InvalidToken,
    #[error("token not found")]
    TokenNotFound,
    #[error("invalid ed25519 signature")]
    InvalidEddsaSignature,
    #[error("invalid eddsa public key")]
    InvalidEddsaPubKey,
    #[error("invalid secp256k1 signature")]
    InvalidEcdsaSignature,
    #[error("invalid decompressed secp256k1 public key length")]
    InvalidDecompressedEcdsaPubKeyLength,
    #[error("invalid compressed secp256k1 public key length")]
    InvalidCompressedEcdsaPubKeyLength,
    #[error("invalid compressed secp256k1 public key")]
    InvalidCompressedEcdsaPubKey,
    #[error("changing the tss public key is not allowed")]
    NotAllowedToChangeTss,
    #[error("metadata does not respect the JSON format")]
    InvalidJsonContent,
    #[error("invalid min amount")]
    InvalidMinAmount,
    #[error("time challenge not due")]
    TimeChallengeNotDue,
    #[error("bridge not in emergency")]
    NotEmergency,
    #[error("invalid guardians")]
    InvalidGuardians,
    #[error("security not initialized")]
    SecurityNotInitialized,
    #[error("bridge not halted")]
    BridgeNotHalted,

    #[error("invalid percentages")]
    InvalidPercentages,
    #[error("invalid liquidity stake rewards")]
    InvalidRewards,

    #[error("account-block data has trailing bytes past ABI-encoded arguments")]
    AbDataTrailingBytes,
}

pub const ERR_VM_RUN_PANIC: VmError = VmError::VmRunPanic;
pub const ERR_AUTO_RECEIVE_CHANGES_HASH_MISMATCH: VmError = VmError::AutoReceiveChangesHashMismatch;
pub const ERR_AUTO_RECEIVE_HASH_MISMATCH: VmError = VmError::AutoReceiveHashMismatch;
pub const ERR_NOTHING_TO_WITHDRAW: VmError = VmError::NothingToWithdraw;
pub const ERR_NOT_ENOUGH_DEPOSITED_QSR: VmError = VmError::NotEnoughDepositedQsr;
pub const ERR_INVALID_TOKEN_OR_AMOUNT: VmError = VmError::InvalidTokenOrAmount;
pub const ERR_NOT_CONTRACT_ADDRESS: VmError = VmError::NotContractAddress;
pub const ERR_CONTRACT_DOESNT_EXIST: VmError = VmError::ContractDoesntExist;
pub const ERR_CONTRACT_METHOD_NOT_FOUND: VmError = VmError::ContractMethodNotFound;
pub const ERR_DATA_NON_EXISTENT: VmError = VmError::DataNonExistent;
pub const ERR_UNPACK_ERROR: VmError = VmError::UnpackError;
pub const ERR_INSUFFICIENT_BALANCE: VmError = VmError::InsufficientBalance;
pub const ERR_PERMISSION_DENIED: VmError = VmError::PermissionDenied;
pub const ERR_INVALID_ARGUMENTS: VmError = VmError::InvalidArguments;
pub const ERR_INVALID_B64_DECODE: VmError = VmError::InvalidB64Decode;
pub const ERR_FORBIDDEN_PARAM: VmError = VmError::ForbiddenParam;
pub const ERR_NOT_ENOUGH_SLOTS: VmError = VmError::NotEnoughSlots;
pub const RECLAIM_NOT_DUE: VmError = VmError::ReclaimNotDue;
pub const ERR_INVALID_EXPIRATION_TIME: VmError = VmError::InvalidExpirationTime;
pub const ERR_EXPIRED: VmError = VmError::Expired;
pub const ERR_UPDATE_TOO_RECENT: VmError = VmError::UpdateTooRecent;
pub const ERR_EPOCH_UPDATE_TOO_RECENT: VmError = VmError::EpochUpdateTooRecent;
pub const ERR_ACCELERATOR_ENDED: VmError = VmError::AcceleratorEnded;
pub const ERR_ACCELERATOR_INVALID_FUNDS: VmError = VmError::AcceleratorInvalidFunds;
pub const ERR_INVALID_DESCRIPTION: VmError = VmError::InvalidDescription;
pub const ERR_INVALID_NAME: VmError = VmError::InvalidName;
pub const ERR_NOT_UNIQUE: VmError = VmError::NotUnique;
pub const ERR_NOT_ACTIVE: VmError = VmError::NotActive;
pub const ERR_ID_NOT_UNIQUE: VmError = VmError::IdNotUnique;
pub const ERR_TOKEN_INVALID_TEXT: VmError = VmError::TokenInvalidText;
pub const ERR_TOKEN_INVALID_AMOUNT: VmError = VmError::TokenInvalidAmount;
pub const REVOKE_NOT_DUE: VmError = VmError::RevokeNotDue;
pub const ERR_STAKE_ALREADY_REVOKED: VmError = VmError::StakeAlreadyRevoked;
pub const ERR_INVALID_STAKING_PERIOD: VmError = VmError::InvalidStakingPeriod;
pub const ERR_BLOCK_PLASMA_LIMIT_REACHED: VmError = VmError::BlockPlasmaLimitReached;
pub const ERR_NOT_ENOUGH_PLASMA: VmError = VmError::NotEnoughPlasma;
pub const ERR_NOT_ENOUGH_TOTAL_PLASMA: VmError = VmError::NotEnoughTotalPlasma;
pub const ERR_INVALID_SWAP_CODE: VmError = VmError::InvalidSwapCode;
pub const ERR_INVALID_SIGNATURE: VmError = VmError::InvalidSignature;
pub const ERR_ALREADY_REVOKED: VmError = VmError::AlreadyRevoked;
pub const ERR_ALREADY_REGISTERED: VmError = VmError::AlreadyRegistered;
pub const ERR_ALREADY_ACTIVATED: VmError = VmError::AlreadyActivated;
pub const ERR_INVALID_HASH_TYPE: VmError = VmError::InvalidHashType;
pub const ERR_INVALID_HASH_DIGEST: VmError = VmError::InvalidHashDigest;
pub const ERR_INVALID_PREIMAGE: VmError = VmError::InvalidPreimage;
pub const ERR_INVALID_POINT_TYPE: VmError = VmError::InvalidPointType;
pub const ERR_INVALID_POINT_LOCK: VmError = VmError::InvalidPointLock;
pub const ERR_INVALID_POINT_SIGNATURE: VmError = VmError::InvalidPointSignature;
pub const ERR_INVALID_POINT_SCALAR: VmError = VmError::InvalidPointScalar;
pub const ERR_INVALID_DESTINATION: VmError = VmError::InvalidDestination;
pub const ERR_RECLAIM_SIGNATURE_REQUIRED: VmError = VmError::ReclaimSignatureRequired;
pub const ERR_NO_RECLAIM_LOCK: VmError = VmError::NoReclaimLock;
pub const ERR_UNKNOWN_NETWORK: VmError = VmError::UnknownNetwork;
pub const ERR_INVALID_TO_ADDRESS: VmError = VmError::InvalidToAddress;
pub const ERR_BRIDGE_NOT_INITIALIZED: VmError = VmError::BridgeNotInitialized;
pub const ERR_ORCHESTRATOR_NOT_INITIALIZED: VmError = VmError::OrchestratorNotInitialized;
pub const ERR_TOKEN_NOT_BRIDGEABLE: VmError = VmError::TokenNotBridgeable;
pub const ERR_NOT_GUARDIAN: VmError = VmError::NotGuardian;
pub const ERR_TOKEN_NOT_REDEEMABLE: VmError = VmError::TokenNotRedeemable;
pub const ERR_BRIDGE_HALTED: VmError = VmError::BridgeHalted;
pub const ERR_INVALID_REDEEM_PERIOD: VmError = VmError::InvalidRedeemPeriod;
pub const ERR_INVALID_REDEEM_REQUEST: VmError = VmError::InvalidRedeemRequest;
pub const ERR_INVALID_TRANSACTION_HASH: VmError = VmError::InvalidTransactionHash;
pub const ERR_INVALID_NETWORK_NAME: VmError = VmError::InvalidNetworkName;
pub const ERR_INVALID_CONTRACT_ADDRESS: VmError = VmError::InvalidContractAddress;
pub const ERR_INVALID_TOKEN: VmError = VmError::InvalidToken;
pub const ERR_TOKEN_NOT_FOUND: VmError = VmError::TokenNotFound;
pub const ERR_INVALID_EDDSA_SIGNATURE: VmError = VmError::InvalidEddsaSignature;
pub const ERR_INVALID_EDDSA_PUB_KEY: VmError = VmError::InvalidEddsaPubKey;
pub const ERR_INVALID_ECDSA_SIGNATURE: VmError = VmError::InvalidEcdsaSignature;
pub const ERR_INVALID_DECOMPRESSED_ECDSA_PUB_KEY_LENGTH: VmError =
    VmError::InvalidDecompressedEcdsaPubKeyLength;
pub const ERR_INVALID_COMPRESSED_ECDSA_PUB_KEY_LENGTH: VmError =
    VmError::InvalidCompressedEcdsaPubKeyLength;
pub const ERR_INVALID_COMPRESSED_ECDSA_PUB_KEY: VmError = VmError::InvalidCompressedEcdsaPubKey;
pub const ERR_NOT_ALLOWED_TO_CHANGE_TSS: VmError = VmError::NotAllowedToChangeTss;
pub const ERR_INVALID_JSON_CONTENT: VmError = VmError::InvalidJsonContent;
pub const ERR_INVALID_MIN_AMOUNT: VmError = VmError::InvalidMinAmount;
pub const ERR_TIME_CHALLENGE_NOT_DUE: VmError = VmError::TimeChallengeNotDue;
pub const ERR_NOT_EMERGENCY: VmError = VmError::NotEmergency;
pub const ERR_INVALID_GUARDIANS: VmError = VmError::InvalidGuardians;
pub const ERR_SECURITY_NOT_INITIALIZED: VmError = VmError::SecurityNotInitialized;
pub const ERR_BRIDGE_NOT_HALTED: VmError = VmError::BridgeNotHalted;
pub const ERR_INVALID_PERCENTAGES: VmError = VmError::InvalidPercentages;
pub const ERR_INVALID_REWARDS: VmError = VmError::InvalidRewards;
pub const ERR_AB_DATA_TRAILING_BYTES: VmError = VmError::AbDataTrailingBytes;
