//! Block/momentum verifier, typestate VM execution contexts, embedded contract dispatch &
//! implementations, plasma accounting, Bend fault-injection hooks, and Supervisor.
//!
//! 1:1 port of Go packages `verifier/`, `vm/vm_context/`, `vm/embedded/`,
//! `vm/embedded/implementation/`, and `vm/`.

#![forbid(unsafe_code)]

pub mod bend_faults;
pub mod embedded;
pub mod error;
pub mod plasma;
pub mod supervisor;
pub mod verifier;
pub mod vm;
pub mod vm_context;

pub use embedded::CalldataCheck;
pub use error::{
    AutoReceiveFailedGenerationMismatchError, AutoReceiveMismatchError, ExecError, ExecResult,
    VmError, VmExecError, VmResult,
};
pub use plasma::{
    available_plasma, available_plasma_v2, canonical_base_plasma,
    canonical_base_plasma_with_params, difficulty_to_plasma, embedded_send_base_plasma,
    fussed_amount_to_plasma, get_base_plasma_for_account_block, get_difficulty_for_plasma,
};
pub use supervisor::{
    new_supervisor, new_supervisor_with_params, ContractExecution, SignFunc, Supervisor,
};
pub use verifier::VerifierError;
pub use vm::{
    check_spork_gated_send_rules, enough_funds, enough_plasma, err_to_status, is_embedded_deposit,
    is_embedded_refund_spork_enforced, MomentumVm, Vm, RESULT_FAIL, RESULT_INVALID, RESULT_SUCCESS,
};
pub use vm_context::{
    AccountExecCtx, BlockVmCtx, EmbeddedVmCtx, GenesisVmCtx, KvStateSnapshot, MomentumVmCtx,
    PlasmaVmCtx, SporkQuery, SporkSource, UserVmCtx,
};
