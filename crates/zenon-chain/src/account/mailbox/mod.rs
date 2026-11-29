//! Per-address incoming send-block mailbox (`chain/account/mailbox/`).

pub mod keys;
#[allow(clippy::module_inception)]
pub mod mailbox;

pub use keys::{
    BLOCK_WHICH_RECEIVES, PENDING_BLOCK_PREFIX, SEQUENCER_HEADER_BY_HEIGHT_PREFIX,
    SEQUENCER_NUM_INSERTED_KEY, UNRECEIVED_BLOCK_PREFIX,
};
pub use mailbox::{new_account_mailbox, Mailbox};
