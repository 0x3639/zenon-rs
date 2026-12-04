//! Sentinel error values returned by the VM, supervisor, and embedded contracts.
//!
//! 1:1 port of Go `vm/constants/errors.go`. Every error message matches Go character-for-character.

use std::fmt;

macro_rules! vm_errors {
    ($(($variant:ident, $const_name:ident, $msg:literal)),+ $(,)?) => {
        /// Sentinel VM and embedded-contract errors matching Go `vm/constants/errors.go`.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum VmError {
            $( $variant, )+
        }

        impl fmt::Display for VmError {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                match self {
                    $( Self::$variant => f.write_str($msg), )+
                }
            }
        }

        impl std::error::Error for VmError {}

        $( pub const $const_name: VmError = VmError::$variant; )+
    };
}

vm_errors! {
    (VmRunPanic, ERR_VM_RUN_PANIC, "supervisor - VM panic"),
    (AutoReceiveChangesHashMismatch, ERR_AUTO_RECEIVE_CHANGES_HASH_MISMATCH, "auto-received block has different changes-hash"),
    (AutoReceiveHashMismatch, ERR_AUTO_RECEIVE_HASH_MISMATCH, "auto-received block has different hash"),
    (NothingToWithdraw, ERR_NOTHING_TO_WITHDRAW, "nothing to withdraw"),
    (NotEnoughDepositedQsr, ERR_NOT_ENOUGH_DEPOSITED_QSR, "not enough deposited Qsr"),
    (InvalidTokenOrAmount, ERR_INVALID_TOKEN_OR_AMOUNT, "invalid token or amount"),
    (NotContractAddress, ERR_NOT_CONTRACT_ADDRESS, "not a contract address"),
    (ContractDoesntExist, ERR_CONTRACT_DOESNT_EXIST, "contract doesn't exist"),
    (ContractMethodNotFound, ERR_CONTRACT_METHOD_NOT_FOUND, "method not found in the abi"),
    (DataNonExistent, ERR_DATA_NON_EXISTENT, "data non existent"),
    (UnpackError, ERR_UNPACK_ERROR, "invalid unpack method data"),
    (InsufficientBalance, ERR_INSUFFICIENT_BALANCE, "insufficient balance for transfer"),
    (PermissionDenied, ERR_PERMISSION_DENIED, "address cannot call this method"),
    (InvalidArguments, ERR_INVALID_ARGUMENTS, "invalid arguments"),
    (InvalidB64Decode, ERR_INVALID_B64_DECODE, "invalid b64 decode"),
    (ForbiddenParam, ERR_FORBIDDEN_PARAM, "forbidden parameter"),
    (NotEnoughSlots, ERR_NOT_ENOUGH_SLOTS, "not enough slots left"),
    (ReclaimNotDue, RECLAIM_NOT_DUE, "entry is not expired"),
    (InvalidExpirationTime, ERR_INVALID_EXPIRATION_TIME, "invalid expiration time"),
    (Expired, ERR_EXPIRED, "expired"),
    (UpdateTooRecent, ERR_UPDATE_TOO_RECENT, "last update was too recent"),
    (EpochUpdateTooRecent, ERR_EPOCH_UPDATE_TOO_RECENT, "epoch update was too recent"),
    (AcceleratorEnded, ERR_ACCELERATOR_ENDED, "accelerator period ended"),
    (AcceleratorInvalidFunds, ERR_ACCELERATOR_INVALID_FUNDS, "invalid accelerator funds"),
    (InvalidDescription, ERR_INVALID_DESCRIPTION, "invalid description"),
    (InvalidName, ERR_INVALID_NAME, "invalid name"),
    (NotUnique, ERR_NOT_UNIQUE, "name or producing address not unique"),
    (NotActive, ERR_NOT_ACTIVE, "pillar is not active"),
    (IdNotUnique, ERR_ID_NOT_UNIQUE, "there is another token with the same id"),
    (TokenInvalidText, ERR_TOKEN_INVALID_TEXT, "invalid token name/symbol/domain/decimals"),
    (TokenInvalidAmount, ERR_TOKEN_INVALID_AMOUNT, "invalid token total/max supply"),
    (RevokeNotDue, REVOKE_NOT_DUE, "staking period still active"),
    (StakeAlreadyRevoked, ERR_STAKE_ALREADY_REVOKED, "stake entry is already revoked"),
    (InvalidStakingPeriod, ERR_INVALID_STAKING_PERIOD, "invalid staking period"),
    (BlockPlasmaLimitReached, ERR_BLOCK_PLASMA_LIMIT_REACHED, "plasma limit for account-block reached"),
    (NotEnoughPlasma, ERR_NOT_ENOUGH_PLASMA, "not enough plasma on account"),
    (NotEnoughTotalPlasma, ERR_NOT_ENOUGH_TOTAL_PLASMA, "not enough TotalPlasma provided for account-block (PoW + Fused)"),
    (InvalidSwapCode, ERR_INVALID_SWAP_CODE, "invalid swap code"),
    (InvalidSignature, ERR_INVALID_SIGNATURE, "invalid secp256k1 signature"),
    (AlreadyRevoked, ERR_ALREADY_REVOKED, "sentinel is already revoked"),
    (AlreadyRegistered, ERR_ALREADY_REGISTERED, "sentinel is already registered"),
    (AlreadyActivated, ERR_ALREADY_ACTIVATED, "spork is already activated"),
    (InvalidHashType, ERR_INVALID_HASH_TYPE, "invalid hash type"),
    (InvalidHashDigest, ERR_INVALID_HASH_DIGEST, "invalid hash digest"),
    (InvalidPreimage, ERR_INVALID_PREIMAGE, "invalid preimage"),
    (InvalidPointType, ERR_INVALID_POINT_TYPE, "invalid point type"),
    (InvalidPointLock, ERR_INVALID_POINT_LOCK, "invalid point lock"),
    (InvalidPointSignature, ERR_INVALID_POINT_SIGNATURE, "invalid signature"),
    (InvalidPointScalar, ERR_INVALID_POINT_SCALAR, "invalid scalar"),
    (InvalidDestination, ERR_INVALID_DESTINATION, "invalid destination"),
    (ReclaimSignatureRequired, ERR_RECLAIM_SIGNATURE_REQUIRED, "reclaim signature required"),
    (NoReclaimLock, ERR_NO_RECLAIM_LOCK, "no reclaim lock"),
    (UnknownNetwork, ERR_UNKNOWN_NETWORK, "unknown network"),
    (InvalidToAddress, ERR_INVALID_TO_ADDRESS, "invalid destination address"),
    (BridgeNotInitialized, ERR_BRIDGE_NOT_INITIALIZED, "bridge info is not initialized"),
    (OrchestratorNotInitialized, ERR_ORCHESTRATOR_NOT_INITIALIZED, "orchestrator info is not initialized"),
    (TokenNotBridgeable, ERR_TOKEN_NOT_BRIDGEABLE, "token not bridgeable"),
    (NotGuardian, ERR_NOT_GUARDIAN, "sender is not a guardian"),
    (TokenNotRedeemable, ERR_TOKEN_NOT_REDEEMABLE, "token not redeemable"),
    (BridgeHalted, ERR_BRIDGE_HALTED, "bridge is halted"),
    (InvalidRedeemPeriod, ERR_INVALID_REDEEM_PERIOD, "invalid redeem period"),
    (InvalidRedeemRequest, ERR_INVALID_REDEEM_REQUEST, "invalid request"),
    (InvalidTransactionHash, ERR_INVALID_TRANSACTION_HASH, "invalid transaction hash"),
    (InvalidNetworkName, ERR_INVALID_NETWORK_NAME, "invalid network name"),
    (InvalidContractAddress, ERR_INVALID_CONTRACT_ADDRESS, "invalid contract address"),
    (InvalidToken, ERR_INVALID_TOKEN, "invalid token standard or token address"),
    (TokenNotFound, ERR_TOKEN_NOT_FOUND, "token not found"),
    (InvalidEddsaSignature, ERR_INVALID_EDDSA_SIGNATURE, "invalid ed25519 signature"),
    (InvalidEddsaPubKey, ERR_INVALID_EDDSA_PUB_KEY, "invalid eddsa public key"),
    (InvalidEcdsaSignature, ERR_INVALID_ECDSA_SIGNATURE, "invalid secp256k1 signature"),
    (InvalidDecompressedEcdsaPubKeyLength, ERR_INVALID_DECOMPRESSED_ECDSA_PUB_KEY_LENGTH, "invalid decompressed secp256k1 public key length"),
    (InvalidCompressedEcdsaPubKeyLength, ERR_INVALID_COMPRESSED_ECDSA_PUB_KEY_LENGTH, "invalid compressed secp256k1 public key length"),
    (InvalidCompressedEcdsaPubKey, ERR_INVALID_COMPRESSED_ECDSA_PUB_KEY, "invalid compressed secp256k1 public key"),
    (NotAllowedToChangeTss, ERR_NOT_ALLOWED_TO_CHANGE_TSS, "changing the tss public key is not allowed"),
    (InvalidJsonContent, ERR_INVALID_JSON_CONTENT, "metadata does not respect the JSON format"),
    (InvalidMinAmount, ERR_INVALID_MIN_AMOUNT, "invalid min amount"),
    (TimeChallengeNotDue, ERR_TIME_CHALLENGE_NOT_DUE, "time challenge not due"),
    (NotEmergency, ERR_NOT_EMERGENCY, "bridge not in emergency"),
    (InvalidGuardians, ERR_INVALID_GUARDIANS, "invalid guardians"),
    (SecurityNotInitialized, ERR_SECURITY_NOT_INITIALIZED, "security not initialized"),
    (BridgeNotHalted, ERR_BRIDGE_NOT_HALTED, "bridge not halted"),
    (InvalidPercentages, ERR_INVALID_PERCENTAGES, "invalid percentages"),
    (InvalidRewards, ERR_INVALID_REWARDS, "invalid liquidity stake rewards"),
    (AbDataTrailingBytes, ERR_AB_DATA_TRAILING_BYTES, "account-block data has trailing bytes past ABI-encoded arguments"),
}
